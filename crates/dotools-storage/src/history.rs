use crate::plugins::{parse_ts, ser_err, storage_err};
use chrono::Utc;
use dotools_protocol::{
    DomainError, DomainResult, ErrorCode, HistoryEntry, ItemId, ItemKind, ItemTarget, PinnedItem,
};
use rusqlite::{Connection, params};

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

pub fn list_recent_history(conn: &Connection, limit: usize) -> DomainResult<Vec<HistoryEntry>> {
    let mut stmt = conn
        .prepare(
            "SELECT item_id, kind, title, subtitle, target_json, use_count, last_used_at, stale
             FROM history_entries ORDER BY last_used_at DESC LIMIT ?1",
        )
        .map_err(storage_err)?;
    let rows = stmt
        .query_map(params![limit as i64], |r| {
            let kind_s: String = r.get(1)?;
            let target_s: String = r.get(4)?;
            let last_s: String = r.get(6)?;
            Ok(HistoryEntry {
                item_id: ItemId(r.get(0)?),
                kind: serde_json::from_str(&kind_s).unwrap_or(ItemKind::Application),
                title: r.get(2)?,
                subtitle: r.get(3)?,
                target: serde_json::from_str(&target_s).unwrap_or(ItemTarget::Builtin {
                    command_id: "unknown".into(),
                }),
                use_count: r.get::<_, i64>(5)? as u64,
                last_used_at: parse_ts(&last_s),
                stale: r.get::<_, i64>(7)? != 0,
            })
        })
        .map_err(storage_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
}

pub fn remove_history_entry(conn: &Connection, item_id: &str) -> DomainResult<bool> {
    let changed = conn
        .execute(
            "DELETE FROM history_entries WHERE item_id = ?1",
            params![item_id],
        )
        .map_err(storage_err)?;
    Ok(changed > 0)
}

pub fn clear_history(conn: &Connection) -> DomainResult<usize> {
    let changed = conn
        .execute("DELETE FROM history_entries", [])
        .map_err(storage_err)?;
    Ok(changed)
}

pub fn mark_history_stale(conn: &Connection, item_id: &str, stale: bool) -> DomainResult<()> {
    conn.execute(
        "UPDATE history_entries SET stale = ?1 WHERE item_id = ?2",
        params![if stale { 1 } else { 0 }, item_id],
    )
    .map_err(storage_err)?;
    Ok(())
}

pub fn pin_item(
    conn: &Connection,
    item_id: &ItemId,
    kind: ItemKind,
    title: &str,
    subtitle: Option<&str>,
    target: &ItemTarget,
) -> DomainResult<PinnedItem> {
    let now = Utc::now();
    let kind_s = serde_json::to_string(&kind).map_err(ser_err)?;
    let target_s = serde_json::to_string(target).map_err(ser_err)?;
    let next_order: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(sort_order), 0) + 1 FROM pinned_items",
            [],
            |r| r.get(0),
        )
        .map_err(storage_err)?;
    conn.execute(
        "INSERT INTO pinned_items (item_id, kind, title, subtitle, target_json, sort_order, pinned_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(item_id) DO UPDATE SET
            title = excluded.title,
            subtitle = excluded.subtitle,
            target_json = excluded.target_json",
        params![
            item_id.0,
            kind_s,
            title,
            subtitle,
            target_s,
            next_order,
            now.to_rfc3339()
        ],
    )
    .map_err(storage_err)?;
    Ok(PinnedItem {
        item_id: item_id.clone(),
        kind,
        title: title.to_string(),
        subtitle: subtitle.map(str::to_string),
        target: target.clone(),
        sort_order: next_order,
        pinned_at: now,
    })
}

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

pub fn list_pinned_items(conn: &Connection) -> DomainResult<Vec<PinnedItem>> {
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
                kind: serde_json::from_str(&kind_s).unwrap_or(ItemKind::Application),
                title: r.get(2)?,
                subtitle: r.get(3)?,
                target: serde_json::from_str(&target_s).unwrap_or(ItemTarget::Builtin {
                    command_id: "unknown".into(),
                }),
                sort_order: r.get(5)?,
                pinned_at: parse_ts(&pinned_s),
            })
        })
        .map_err(storage_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
}
