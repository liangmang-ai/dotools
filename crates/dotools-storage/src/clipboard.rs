use crate::paths::DataPaths;
use crate::plugins::{decode_sql_err, parse_ts_strict, ser_err, storage_err};
use chrono::{Duration, Utc};
use dotools_protocol::{
    ClipboardEntry, ClipboardKind, ClipboardPolicy, ClipboardStats, DomainError, DomainResult,
    ErrorCode, sha256_hex,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::fs;
use std::path::Path;
use uuid::Uuid;

const MAX_RETENTION_DAYS: u32 = 3650;

/// Checks available disk space on the filesystem hosting `path` using `libc::statvfs`.
#[cfg(unix)]
fn available_disk_bytes(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs has integer fields and accepts an all-zero representation.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: Both the NUL-terminated path and writable stat structure live through the call.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc == 0 {
        let bavail = u64::from(stat.f_bavail);
        let frsize = stat.f_frsize as u64;
        Some(bavail.saturating_mul(frsize))
    } else {
        None
    }
}

#[cfg(target_os = "windows")]
fn available_disk_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            available_to_caller: *mut u64,
            total_bytes: *mut u64,
            total_free: *mut u64,
        ) -> i32;
    }

    let mut directory: Vec<u16> = path.as_os_str().encode_wide().collect();
    if directory.is_empty() || directory.contains(&0) {
        return None;
    }
    // UNC shares require a trailing separator. Use the caller's quota-adjusted space.
    if !directory.ends_with(&[b'\\' as u16]) && !directory.ends_with(&[b'/' as u16]) {
        directory.push(b'\\' as u16);
    }
    directory.push(0);
    let mut available = 0;
    let ok =
        // SAFETY: The directory is NUL-terminated. available is writable and other outputs are optional.
        unsafe { GetDiskFreeSpaceExW(directory.as_ptr(), &mut available, null_mut(), null_mut()) };
    (ok != 0).then_some(available)
}

#[cfg(not(any(unix, target_os = "windows")))]
fn available_disk_bytes(_path: &Path) -> Option<u64> {
    None
}

fn is_safe_image_rel_path(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && !rel.starts_with('\\')
        && !rel.contains("..")
        && !rel.contains('\0')
        && !rel.contains(':')
}

fn delete_pending_images(paths: &DataPaths, rel_paths: Vec<String>) {
    for rel in rel_paths {
        if is_safe_image_rel_path(&rel) {
            let _ = fs::remove_file(paths.clipboard_images_dir.join(rel));
        }
    }
}

/// Records a text clipboard entry with deduplication, disk-space protection,
/// post-commit image deletion, and quota enforcement.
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
        && policy.excludes_app(app)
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

    // Enforce minimum free disk space
    if let Some(avail) = available_disk_bytes(&paths.root)
        && avail < policy.min_free_disk_bytes
    {
        return Err(DomainError::new(
            ErrorCode::QuotaExceeded,
            format!(
                "available disk space ({avail} bytes) is below minimum free threshold ({} bytes)",
                policy.min_free_disk_bytes
            ),
        ));
    }

    let hash = sha256_hex(text.as_bytes());
    let now = Utc::now();
    let now_str = now.to_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;

    let (_, mut images_to_delete) = evict_expired_tx(&tx, policy)?;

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
        let entry = get_clipboard_entry(&tx, &id)?
            .ok_or_else(|| crate::corrupt_record("clipboard entry missing during update"))?;
        tx.commit().map_err(storage_err)?;
        delete_pending_images(paths, images_to_delete);
        return Ok(Some(entry));
    }

    let (_, mut quota_imgs) = enforce_size_quota_tx(&tx, policy, size_bytes)?;
    images_to_delete.append(&mut quota_imgs);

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

    let entry = get_clipboard_entry(&tx, &id)?
        .ok_or_else(|| crate::corrupt_record("clipboard entry missing before commit"))?;
    tx.commit().map_err(storage_err)?;
    // Delete image files strictly after SQLite transaction commits so failed commits never orphan records.
    delete_pending_images(paths, images_to_delete);
    Ok(Some(entry))
}

/// Periodic retention sweep callable on startup or policy change.
pub fn prune_expired_clipboard(
    conn: &mut Connection,
    paths: &DataPaths,
    policy: &ClipboardPolicy,
) -> DomainResult<usize> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    let (expired, mut imgs) = evict_expired_tx(&tx, policy)?;
    let (over_quota, excess) = enforce_size_quota_tx(&tx, policy, 0)?;
    imgs.extend(excess);
    tx.commit().map_err(storage_err)?;
    delete_pending_images(paths, imgs);
    Ok(expired + over_quota)
}

fn evict_expired_tx(
    conn: &Connection,
    policy: &ClipboardPolicy,
) -> DomainResult<(usize, Vec<String>)> {
    let Some(days) = policy.retention_days else {
        return Ok((0, Vec::new()));
    };
    let clamped_days = days.min(MAX_RETENTION_DAYS) as i64;
    let cutoff = (Utc::now() - Duration::days(clamped_days)).to_rfc3339();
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
    let mut imgs = Vec::new();
    let mut removed = 0usize;
    for (id, img) in expired {
        removed += conn
            .execute("DELETE FROM clipboard_items WHERE id = ?1", params![id])
            .map_err(storage_err)?;
        if let Some(rel) = img {
            imgs.push(rel);
        }
    }
    Ok((removed, imgs))
}

fn enforce_size_quota_tx(
    conn: &Connection,
    policy: &ClipboardPolicy,
    incoming_bytes: u64,
) -> DomainResult<(usize, Vec<String>)> {
    let (total_bytes, pinned_bytes): (i64, i64) = conn
        .query_row(
            "SELECT COALESCE(SUM(size_bytes), 0), COALESCE(SUM(CASE WHEN pinned = 1 THEN size_bytes ELSE 0 END), 0)
             FROM clipboard_items",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(storage_err)?;

    // A reduced quota can be smaller than pinned content. A sweep still
    // removes all eligible entries while incoming content remains blocked.
    let limit = policy.max_storage_bytes.max(pinned_bytes as u64);
    if (pinned_bytes as u64).saturating_add(incoming_bytes) > limit {
        return Err(DomainError::new(
            ErrorCode::QuotaExceeded,
            "pinned clipboard items have reached configured storage quota; unpin or increase quota",
        ));
    }

    let mut current_total = total_bytes as u64;
    if current_total.saturating_add(incoming_bytes) <= limit {
        return Ok((0, Vec::new()));
    }

    let mut stmt = conn
        .prepare(
            "SELECT id, size_bytes, image_rel_path FROM clipboard_items
             WHERE pinned = 0 ORDER BY last_used_at ASC, rowid ASC",
        )
        .map_err(storage_err)?;
    let candidates: Vec<(String, u64, Option<String>)> = stmt
        .query_map([], |r| {
            Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?))
        })
        .map_err(storage_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage_err)?;

    let mut removed = 0;
    let mut imgs = Vec::new();
    for (id, sz, img) in candidates {
        if current_total.saturating_add(incoming_bytes) <= limit {
            break;
        }
        removed += conn
            .execute("DELETE FROM clipboard_items WHERE id = ?1", params![id])
            .map_err(storage_err)?;
        if let Some(rel) = img {
            imgs.push(rel);
        }
        current_total = current_total.saturating_sub(sz);
    }

    if current_total.saturating_add(incoming_bytes) > limit {
        return Err(DomainError::new(
            ErrorCode::QuotaExceeded,
            "clipboard storage quota exceeded",
        ));
    }
    Ok((removed, imgs))
}

/// Filters matching records before limiting results to bound memory use.
pub fn list_clipboard(
    conn: &Connection,
    query: Option<&str>,
    limit: usize,
) -> DomainResult<Vec<ClipboardEntry>> {
    clipboard_rows(conn, query, 0, limit)
}

/// A short list preview cannot accidentally be used as a full ClipboardEntry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardPreview {
    /// Stable ID used to load the full clipboard entry.
    pub id: String,
    /// Short display text for the clipboard list.
    pub preview: Option<String>,
    /// Character offsets of the first hit in the bounded snippet, if filtered.
    pub hit: Option<std::ops::Range<usize>>,
    /// Whether the user has pinned this entry.
    pub pinned: bool,
}

/// Local clipboard controls use the same snapshot as the displayed entries.
#[derive(Default)]
pub struct ClipboardWindow {
    /// Bounded display snippets only.
    pub items: Vec<ClipboardPreview>,
    /// Number of entries matching the current filter.
    pub total: usize,
    /// Clear applies across all pages and filters.
    pub has_unpinned: bool,
    /// Zero-based rank of a newly pinned entry, if it still matches.
    pub pinned_position: Option<usize>,
}

/// SQLite counts characters for instr/substr. Keep only IDs, hit positions and
/// sort keys in the ranked set, then read at most 128 characters per visible row.
pub(crate) fn clipboard_page(
    conn: &Connection,
    query: Option<&str>,
    offset: usize,
    limit: usize,
    pin: Option<&str>,
) -> DomainResult<ClipboardWindow> {
    let query = query.map(str::trim).filter(|s| !s.is_empty());
    let query_len = query.map(|q| q.chars().take(128).count());
    let mut stmt = conn
        .prepare(
            "WITH hits AS MATERIALIZED (
                SELECT id, pinned, last_used_at,
                    CASE WHEN ?1 IS NULL THEN 1 ELSE instr(lower(text_content), lower(?1)) END AS hit
                FROM clipboard_items
            ), matches AS MATERIALIZED (
                SELECT id, pinned, hit,
                    row_number() OVER (ORDER BY pinned DESC, last_used_at DESC, id ASC) - 1 AS pos
                FROM hits WHERE hit > 0
            ), page AS (
                SELECT * FROM matches ORDER BY pos LIMIT ?2 OFFSET ?3
            )
            SELECT summary.total, page.id, page.pinned,
                substr(item.text_content, max(1, page.hit - 12), 128), min(12, page.hit - 1),
                EXISTS(SELECT 1 FROM hits WHERE NOT pinned),
                (SELECT pos FROM matches WHERE id = ?4 AND pinned)
            FROM (SELECT count(*) AS total FROM matches) summary
            LEFT JOIN page ON true
            LEFT JOIN clipboard_items AS item ON item.id = page.id
            ORDER BY page.pos",
        )
        .map_err(storage_err)?;
    let mut rows = stmt
        .query(params![
            query,
            limit.min(200) as i64,
            i64::try_from(offset).unwrap_or(i64::MAX),
            pin
        ])
        .map_err(storage_err)?;
    let mut result = ClipboardWindow::default();
    while let Some(row) = rows.next().map_err(storage_err)? {
        result.total = row.get::<_, i64>(0).map_err(storage_err)? as usize;
        result.has_unpinned = row.get(5).map_err(storage_err)?;
        result.pinned_position = row
            .get::<_, Option<i64>>(6)
            .map_err(storage_err)?
            .map(|i| i as usize);
        if let Some(id) = row.get::<_, Option<String>>(1).map_err(storage_err)? {
            let offset = row.get::<_, i64>(4).map_err(storage_err)? as usize;
            result.items.push(ClipboardPreview {
                id,
                pinned: row.get(2).map_err(storage_err)?,
                preview: row.get(3).map_err(storage_err)?,
                hit: query_len.map(|n| offset..(offset + n).min(128)),
            });
        }
    }
    Ok(result)
}

fn clipboard_rows(
    conn: &Connection,
    query: Option<&str>,
    offset: usize,
    limit: usize,
) -> DomainResult<Vec<ClipboardEntry>> {
    const MAX_CLIPBOARD_LIST_LIMIT: usize = 200;
    let query = query.map(str::trim).filter(|s| !s.is_empty());
    let mut stmt = conn
        .prepare(
            "SELECT id, kind, content_hash, text_content, image_rel_path,
                size_bytes, source_app, pinned, created_at, last_used_at
         FROM clipboard_items
         WHERE ?1 IS NULL OR instr(lower(text_content), lower(?1)) > 0
         ORDER BY pinned DESC, last_used_at DESC, id ASC LIMIT ?2 OFFSET ?3",
        )
        .map_err(storage_err)?;
    let rows = stmt
        .query_map(
            params![
                query,
                limit.min(MAX_CLIPBOARD_LIST_LIMIT) as i64,
                i64::try_from(offset).unwrap_or(i64::MAX)
            ],
            row_to_clipboard,
        )
        .map_err(storage_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
}

/// Changes whether an entry is pinned against ordinary cleanup.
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

/// Remove exactly one item, including pinned ones, then release its cached image.
pub fn delete_clipboard_entry(
    conn: &mut Connection,
    paths: &DataPaths,
    id: &str,
) -> DomainResult<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    let image: Option<String> = tx
        .query_row(
            "SELECT image_rel_path FROM clipboard_items WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()
        .map_err(storage_err)?
        .ok_or_else(|| DomainError::new(ErrorCode::NotFound, "clipboard entry no longer exists"))?;
    tx.execute("DELETE FROM clipboard_items WHERE id = ?1", params![id])
        .map_err(storage_err)?;
    tx.commit().map_err(storage_err)?;
    crate::checkpoint_after_delete(conn);
    if let Some(image) = image {
        delete_pending_images(paths, vec![image]);
    }
    Ok(())
}

/// Transactional clipboard clear with post-commit safe image deletion.
pub fn clear_clipboard(
    conn: &mut Connection,
    paths: &DataPaths,
    include_pinned: bool,
) -> DomainResult<usize> {
    // Refuse to report a successful clear if an identified private snapshot
    // cannot be removed. Do this before committing any change to the live DB.
    crate::migrations::snapshots::cleanup(conn, paths)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    let (select_sql, delete_sql) = if include_pinned {
        (
            "SELECT image_rel_path FROM clipboard_items WHERE image_rel_path IS NOT NULL",
            "DELETE FROM clipboard_items",
        )
    } else {
        (
            "SELECT image_rel_path FROM clipboard_items WHERE pinned = 0 AND image_rel_path IS NOT NULL",
            "DELETE FROM clipboard_items WHERE pinned = 0",
        )
    };
    let imgs: Vec<String> = {
        let mut stmt = tx.prepare(select_sql).map_err(storage_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(storage_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)?
    };
    let count = tx.execute(delete_sql, []).map_err(storage_err)?;
    tx.commit().map_err(storage_err)?;
    crate::checkpoint_after_delete(conn);
    delete_pending_images(paths, imgs);
    Ok(count)
}

/// Reports clipboard usage and whether pinned entries exhaust the quota.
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

pub(crate) fn get_clipboard_entry(
    conn: &Connection,
    id: &str,
) -> DomainResult<Option<ClipboardEntry>> {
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
        kind: serde_json::from_str::<ClipboardKind>(&kind_s).map_err(|e| decode_sql_err(1, e))?,
        content_hash: r.get(2)?,
        text_content: r.get(3)?,
        image_rel_path: r.get(4)?,
        size_bytes: r.get::<_, i64>(5)? as u64,
        source_app: r.get(6)?,
        pinned: r.get::<_, i64>(7)? != 0,
        created_at: parse_ts_strict(&created_s).map_err(|e| decode_sql_err(8, e))?,
        last_used_at: parse_ts_strict(&last_s).map_err(|e| decode_sql_err(9, e))?,
    })
}
