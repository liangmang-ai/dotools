use crate::plugins::{decode_sql_err, parse_ts_strict, ser_err, storage_err};
use chrono::Utc;
use dotools_protocol::{
    DomainError, DomainResult, ErrorCode, HistoryEntry, ItemId, ItemKind, ItemTarget, PinnedItem,
};
use rusqlite::{Connection, TransactionBehavior, params};

/// Records an explicitly successful launch initiated through DoTools (PRD §7.2).
/// Searches without activation and failed launches must NEVER call this.
pub fn record_history_launch(
    conn: &Connection,
    item_id: &ItemId,
    kind: ItemKind,
    title: &str,
    subtitle: Option<&str>,
    target: &ItemTarget,
) -> DomainResult<()> {
    let now_str = Utc::now().to_rfc3339();
    let kind_s = serde_json::to_string(&kind).map_err(ser_err)?;
    let target_s = serde_json::to_string(target).map_err(ser_err)?;
    conn.execute(
        "INSERT INTO history_entries (item_id, kind, title, subtitle, target_json, use_count, last_used_at, stale)
         VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, 0)
         ON CONFLICT(item_id) DO UPDATE SET
            kind = excluded.kind,
            title = excluded.title,
            subtitle = excluded.subtitle,
            target_json = excluded.target_json,
            use_count = history_entries.use_count + 1,
            last_used_at = excluded.last_used_at,
            stale = 0",
        params![item_id.0, kind_s, title, subtitle, target_s, now_str],
    )
    .map_err(storage_err)?;
    Ok(())
}

/// Returns up to `limit` entries ordered by most recent successful launch.
pub fn list_recent_history(conn: &Connection, limit: usize) -> DomainResult<Vec<HistoryEntry>> {
    recent_for_display(conn, limit, None)
}

pub(crate) fn recent_for_display(
    conn: &Connection,
    limit: usize,
    skipped: Option<&std::sync::atomic::AtomicBool>,
) -> DomainResult<Vec<HistoryEntry>> {
    let mut stmt = conn
        .prepare(
            "SELECT item_id, kind, title, subtitle, target_json, use_count, last_used_at, stale
             FROM history_entries ORDER BY last_used_at DESC",
        )
        .map_err(storage_err)?;
    let rows = stmt
        .query_map([], |r| {
            let kind_s: String = r.get(1)?;
            let target_s: String = r.get(4)?;
            let last_s: String = r.get(6)?;
            Ok(HistoryEntry {
                item_id: ItemId(r.get(0)?),
                kind: serde_json::from_str(&kind_s).map_err(|e| decode_sql_err(1, e))?,
                title: r.get(2)?,
                subtitle: r.get(3)?,
                target: serde_json::from_str(&target_s).map_err(|e| decode_sql_err(4, e))?,
                use_count: r.get::<_, i64>(5)? as u64,
                last_used_at: parse_ts_strict(&last_s).map_err(|e| decode_sql_err(6, e))?,
                stale: r.get::<_, i64>(7)? != 0,
            })
        })
        .map_err(storage_err)?;
    crate::storage_error::display_rows(rows, "history_entries", skipped)
        .take(limit)
        .collect()
}

/// Removes one history entry and reports whether it existed. Pins are independent.
pub fn remove_history_entry(conn: &Connection, item_id: &str) -> DomainResult<bool> {
    let changed = conn
        .execute(
            "DELETE FROM history_entries WHERE item_id = ?1",
            params![item_id],
        )
        .map_err(storage_err)?;
    Ok(changed > 0)
}

/// Deletes launch history and returns the number removed, preserving pins.
pub fn clear_history(conn: &Connection) -> DomainResult<usize> {
    let changed = conn
        .execute("DELETE FROM history_entries", [])
        .map_err(storage_err)?;
    Ok(changed)
}

/// Marks whether a previously launched target is no longer available.
pub fn mark_history_stale(conn: &Connection, item_id: &str, stale: bool) -> DomainResult<()> {
    conn.execute(
        "UPDATE history_entries SET stale = ?1 WHERE item_id = ?2",
        params![if stale { 1 } else { 0 }, item_id],
    )
    .map_err(storage_err)?;
    Ok(())
}

/// Pins an item atomically and returns the exact persisted `sort_order` and `pinned_at`.
pub fn pin_item(
    conn: &mut Connection,
    item_id: &ItemId,
    kind: ItemKind,
    title: &str,
    subtitle: Option<&str>,
    target: &ItemTarget,
) -> DomainResult<PinnedItem> {
    let now_str = Utc::now().to_rfc3339();
    let kind_s = serde_json::to_string(&kind).map_err(ser_err)?;
    let target_s = serde_json::to_string(target).map_err(ser_err)?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    let next_order: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(sort_order), 0) + 1 FROM pinned_items",
            [],
            |r| r.get(0),
        )
        .map_err(storage_err)?;

    let pinned: PinnedItem = tx
        .query_row(
            "INSERT INTO pinned_items (item_id, kind, title, subtitle, target_json, sort_order, pinned_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(item_id) DO UPDATE SET
                kind = excluded.kind,
                title = excluded.title,
                subtitle = excluded.subtitle,
                target_json = excluded.target_json
             RETURNING item_id, kind, title, subtitle, target_json, sort_order, pinned_at",
            params![item_id.0, kind_s, title, subtitle, target_s, next_order, now_str],
            |r| {
                let ks: String = r.get(1)?;
                let ts: String = r.get(4)?;
                let ps: String = r.get(6)?;
                Ok(PinnedItem {
                    item_id: ItemId(r.get(0)?),
                    kind: serde_json::from_str(&ks).map_err(|e| decode_sql_err(1, e))?,
                    title: r.get(2)?,
                    subtitle: r.get(3)?,
                    target: serde_json::from_str(&ts).map_err(|e| decode_sql_err(4, e))?,
                    sort_order: r.get(5)?,
                    pinned_at: parse_ts_strict(&ps).map_err(|e| decode_sql_err(6, e))?,
                })
            },
        )
        .map_err(storage_err)?;
    tx.commit().map_err(storage_err)?;
    Ok(pinned)
}

/// Removes a pin without touching the item's launch history.
pub fn unpin_item(conn: &Connection, item_id: &str) -> DomainResult<()> {
    let changed = conn
        .execute(
            "DELETE FROM pinned_items WHERE item_id = ?1",
            params![item_id],
        )
        .map_err(storage_err)?;
    if changed == 0 {
        return Err(DomainError::new(
            ErrorCode::NotFound,
            format!("pinned item `{item_id}` not found"),
        ));
    }
    Ok(())
}

/// Lists pinned targets in their stored display order.
pub fn list_pinned_items(conn: &Connection) -> DomainResult<Vec<PinnedItem>> {
    pins_for_display(conn, None)
}

pub(crate) fn pins_for_display(
    conn: &Connection,
    skipped: Option<&std::sync::atomic::AtomicBool>,
) -> DomainResult<Vec<PinnedItem>> {
    let mut stmt = conn
        .prepare(
            "SELECT item_id, kind, title, subtitle, target_json, sort_order, pinned_at
             FROM pinned_items ORDER BY sort_order ASC",
        )
        .map_err(storage_err)?;
    let rows = stmt
        .query_map([], |r| {
            let kind_s: String = r.get(1)?;
            let target_s: String = r.get(4)?;
            let pinned_s: String = r.get(6)?;
            Ok(PinnedItem {
                item_id: ItemId(r.get(0)?),
                kind: serde_json::from_str(&kind_s).map_err(|e| decode_sql_err(1, e))?,
                title: r.get(2)?,
                subtitle: r.get(3)?,
                target: serde_json::from_str(&target_s).map_err(|e| decode_sql_err(4, e))?,
                sort_order: r.get(5)?,
                pinned_at: parse_ts_strict(&pinned_s).map_err(|e| decode_sql_err(6, e))?,
            })
        })
        .map_err(storage_err)?;
    crate::storage_error::display_rows(rows, "pinned_items", skipped).collect()
}
