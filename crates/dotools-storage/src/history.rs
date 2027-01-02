use crate::plugins::{decode_sql_err, parse_ts_strict, ser_err, storage_err};
use chrono::Utc;
use dotools_protocol::{DomainResult, HistoryEntry, ItemId, ItemKind, ItemTarget};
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

/// Forget a single recent item after the caller has verified that its target is missing.
pub fn remove_history_entry(conn: &Connection, item_id: &str) -> DomainResult<bool> {
    let changed = conn
        .execute(
            "DELETE FROM history_entries WHERE item_id = ?1",
            params![item_id],
        )
        .map_err(storage_err)?;
    Ok(changed > 0)
}

/// Deletes launch history and returns the number removed.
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
