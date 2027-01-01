use crate::paths::DataPaths;
use crate::plugins::{parse_ts, ser_err, storage_err};
use chrono::{Duration, Utc};
use dotools_protocol::{
    ClipboardEntry, ClipboardKind, ClipboardPolicy, ClipboardStats, DomainError, DomainResult,
    ErrorCode, sha256_hex,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::fs;
use uuid::Uuid;

/// Records a text clipboard entry with deduplication and quota enforcement (PRD §7.3).
/// Pinned items count toward quota and are NEVER automatically deleted; if pinned items fill
/// the quota, returns `ErrorCode::QuotaExceeded` so the UI pauses recording and warns the user.
pub fn record_text_clipboard(
    conn: &mut Connection,
    paths: &DataPaths,
    policy: &ClipboardPolicy,
    text: &str,
    source_app: Option<String>,
) -> DomainResult<Option<ClipboardEntry>> {
    if !policy.enabled || policy.paused || text.is_empty() {
        return Ok(None);
    }
    if let Some(app) = &source_app
        && policy
            .excluded_apps
            .iter()
            .any(|ex| ex.eq_ignore_ascii_case(app))
    {
        return Ok(None);
    }
    let size_bytes = text.len() as u64;
    if size_bytes > policy.max_single_item_bytes {
        return Err(DomainError::new(
            ErrorCode::QuotaExceeded,
            format!(
                "clipboard item size {size_bytes} exceeds single-item limit {}",
                policy.max_single_item_bytes
            ),
        ));
    }

    let hash = sha256_hex(text.as_bytes());
    let now = Utc::now();
    let now_str = now.to_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;

    // Deduplicate existing entry by moving it to top
    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM clipboard_items WHERE content_hash = ?1",
            params![hash],
            |r| r.get(0),
        )
        .optional()
        .map_err(storage_err)?;

    if let Some(id) = existing {
        tx.execute(
            "UPDATE clipboard_items SET last_used_at = ?1, source_app = COALESCE(?2, source_app) WHERE id = ?3",
            params![now_str, source_app, id],
        )
        .map_err(storage_err)?;
        let entry = get_clipboard_entry(&tx, &id)?.expect("existing clipboard entry");
        tx.commit().map_err(storage_err)?;
        return Ok(Some(entry));
    }

    // Evict expired/oldest unpinned items before inserting
    enforce_quota_tx(&tx, paths, policy, size_bytes)?;

    let id = Uuid::new_v4().to_string();
    let kind_s = serde_json::to_string(&ClipboardKind::Text).map_err(ser_err)?;
    tx.execute(
        "INSERT INTO clipboard_items (
            id, kind, content_hash, text_content, image_rel_path,
            size_bytes, source_app, pinned, created_at, last_used_at
         ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, 0, ?7, ?7)",
        params![
            id,
            kind_s,
            hash,
            text,
            size_bytes as i64,
            source_app,
            now_str
        ],
    )
    .map_err(storage_err)?;

    let entry = get_clipboard_entry(&tx, &id)?.expect("inserted clipboard entry");
    tx.commit().map_err(storage_err)?;
    Ok(Some(entry))
}

fn enforce_quota_tx(
    conn: &Connection,
    paths: &DataPaths,
    policy: &ClipboardPolicy,
    incoming_bytes: u64,
) -> DomainResult<()> {
    // 1. Age-based eviction (never deletes pinned items)
    if let Some(days) = policy.retention_days {
        let cutoff = (Utc::now() - Duration::days(days as i64)).to_rfc3339();
        let mut stmt = conn
            .prepare(
                "SELECT id, image_rel_path FROM clipboard_items WHERE pinned = 0 AND last_used_at < ?1",
            )
            .map_err(storage_err)?;
        let expired: Vec<(String, Option<String>)> = stmt
            .query_map(params![cutoff], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(storage_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_err)?;
        for (id, img) in expired {
            conn.execute("DELETE FROM clipboard_items WHERE id = ?1", params![id])
                .map_err(storage_err)?;
            if let Some(rel) = img {
                let _ = fs::remove_file(paths.clipboard_images_dir.join(rel));
            }
        }
    }

    // 2. Size quota eviction (pinned items count toward quota and are never auto-deleted)
    let (total_bytes, pinned_bytes): (i64, i64) = conn
        .query_row(
            "SELECT COALESCE(SUM(size_bytes), 0), COALESCE(SUM(CASE WHEN pinned = 1 THEN size_bytes ELSE 0 END), 0)
             FROM clipboard_items",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(storage_err)?;

    if (pinned_bytes as u64).saturating_add(incoming_bytes) > policy.max_storage_bytes {
        return Err(DomainError::new(
            ErrorCode::QuotaExceeded,
            "pinned clipboard items have reached configured storage quota; unpin or increase quota",
        ));
    }

    let mut current_total = total_bytes as u64;
    if current_total.saturating_add(incoming_bytes) <= policy.max_storage_bytes {
        return Ok(());
    }

    let mut stmt = conn
        .prepare(
            "SELECT id, size_bytes, image_rel_path FROM clipboard_items
             WHERE pinned = 0 ORDER BY last_used_at ASC",
        )
        .map_err(storage_err)?;
    let candidates: Vec<(String, u64, Option<String>)> = stmt
        .query_map([], |r| {
            Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?))
        })
        .map_err(storage_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage_err)?;

    for (id, sz, img) in candidates {
        if current_total.saturating_add(incoming_bytes) <= policy.max_storage_bytes {
            break;
        }
        conn.execute("DELETE FROM clipboard_items WHERE id = ?1", params![id])
            .map_err(storage_err)?;
        if let Some(rel) = img {
            let _ = fs::remove_file(paths.clipboard_images_dir.join(rel));
        }
        current_total = current_total.saturating_sub(sz);
    }

    if current_total.saturating_add(incoming_bytes) > policy.max_storage_bytes {
        return Err(DomainError::new(
            ErrorCode::QuotaExceeded,
            "clipboard storage quota exceeded",
        ));
    }
    Ok(())
}

pub fn list_clipboard(
    conn: &Connection,
    query: Option<&str>,
    limit: usize,
) -> DomainResult<Vec<ClipboardEntry>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, kind, content_hash, text_content, image_rel_path,
                    size_bytes, source_app, pinned, created_at, last_used_at
             FROM clipboard_items ORDER BY pinned DESC, last_used_at DESC LIMIT ?1",
        )
        .map_err(storage_err)?;
    let rows = stmt
        .query_map(params![limit as i64], row_to_clipboard)
        .map_err(storage_err)?;
    let q_lower = query.map(|q| q.to_ascii_lowercase());
    let mut out = Vec::new();
    for r in rows {
        let entry = r.map_err(storage_err)?;
        if let Some(q) = &q_lower
            && !q.is_empty()
        {
            let matched = entry
                .text_content
                .as_deref()
                .is_some_and(|t| t.to_ascii_lowercase().contains(q));
            if !matched {
                continue;
            }
        }
        out.push(entry);
    }
    Ok(out)
}

pub fn set_clipboard_pinned(conn: &Connection, id: &str, pinned: bool) -> DomainResult<()> {
    let changed = conn
        .execute(
            "UPDATE clipboard_items SET pinned = ?1 WHERE id = ?2",
            params![if pinned { 1 } else { 0 }, id],
        )
        .map_err(storage_err)?;
    if changed == 0 {
        return Err(DomainError::new(
            ErrorCode::NotFound,
            format!("clipboard entry `{id}` not found"),
        ));
    }
    Ok(())
}

pub fn clear_clipboard(
    conn: &Connection,
    paths: &DataPaths,
    include_pinned: bool,
) -> DomainResult<usize> {
    let sql = if include_pinned {
        "SELECT id, image_rel_path FROM clipboard_items"
    } else {
        "SELECT id, image_rel_path FROM clipboard_items WHERE pinned = 0"
    };
    let mut stmt = conn.prepare(sql).map_err(storage_err)?;
    let rows: Vec<(String, Option<String>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(storage_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage_err)?;
    let count = rows.len();
    for (id, img) in rows {
        conn.execute("DELETE FROM clipboard_items WHERE id = ?1", params![id])
            .map_err(storage_err)?;
        if let Some(rel) = img {
            let _ = fs::remove_file(paths.clipboard_images_dir.join(rel));
        }
    }
    Ok(count)
}

pub fn clipboard_stats(
    conn: &Connection,
    policy: &ClipboardPolicy,
) -> DomainResult<ClipboardStats> {
    let (total_entries, pinned_entries, total_bytes, pinned_bytes): (i64, i64, i64, i64) = conn
        .query_row(
            "SELECT COUNT(*),
                    COALESCE(SUM(CASE WHEN pinned = 1 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(size_bytes), 0),
                    COALESCE(SUM(CASE WHEN pinned = 1 THEN size_bytes ELSE 0 END), 0)
             FROM clipboard_items",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(storage_err)?;
    Ok(ClipboardStats {
        total_entries: total_entries as u64,
        pinned_entries: pinned_entries as u64,
        total_bytes: total_bytes as u64,
        pinned_bytes: pinned_bytes as u64,
        quota_paused: (pinned_bytes as u64) >= policy.max_storage_bytes,
    })
}

fn get_clipboard_entry(conn: &Connection, id: &str) -> DomainResult<Option<ClipboardEntry>> {
    conn.query_row(
        "SELECT id, kind, content_hash, text_content, image_rel_path,
                size_bytes, source_app, pinned, created_at, last_used_at
         FROM clipboard_items WHERE id = ?1",
        params![id],
        row_to_clipboard,
    )
    .optional()
    .map_err(storage_err)
}

fn row_to_clipboard(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClipboardEntry> {
    let kind_s: String = r.get(1)?;
    let created_s: String = r.get(8)?;
    let last_s: String = r.get(9)?;
    Ok(ClipboardEntry {
        id: r.get(0)?,
        kind: serde_json::from_str(&kind_s).unwrap_or(ClipboardKind::Text),
        content_hash: r.get(2)?,
        text_content: r.get(3)?,
        image_rel_path: r.get(4)?,
        size_bytes: r.get::<_, i64>(5)? as u64,
        source_app: r.get(6)?,
        pinned: r.get::<_, i64>(7)? != 0,
        created_at: parse_ts(&created_s),
        last_used_at: parse_ts(&last_s),
    })
}
