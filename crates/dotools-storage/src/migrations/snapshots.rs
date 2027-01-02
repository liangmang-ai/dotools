//! Recognize only private VACUUM INTO snapshots of this profile. Never recurse
//! into user directories, follow links or delete a file by extension alone.
use super::{Connection, DataPaths, DomainResult, LATEST_DB_VERSION};
use rusqlite::OpenFlags;
use std::{fs, path::Path};

fn snapshot_version(name: &str) -> Option<i64> {
    let (version, suffix) = name
        .strip_prefix("data_v")?
        .strip_suffix(".db.bak")?
        .split_once('_')?;
    let number = version.parse::<i64>().ok()?;
    if !(1..=LATEST_DB_VERSION).contains(&number) || version != number.to_string() {
        return None;
    }
    let current = uuid::Uuid::parse_str(suffix).is_ok_and(|id| {
        id.get_version() == Some(uuid::Version::Random)
            && id.get_variant() == uuid::Variant::RFC4122
            && id.to_string() == suffix
    });
    let legacy = suffix.len() == 16
        && chrono::NaiveDateTime::parse_from_str(suffix, "%Y%m%dT%H%M%SZ").is_ok();
    (current || legacy).then_some(number)
}

fn matches_profile(file: &Path, version: i64, created: &str) -> bool {
    // Refuse similarly named manual files, non-DoTools databases, and
    // snapshots with a different original schema timestamp.
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let Ok(db) = Connection::open_with_flags(file, flags) else {
        return false;
    };
    db.query_row(
        "SELECT (SELECT count(*) FROM sqlite_schema WHERE type='table'
                    AND name IN ('schema_migrations', 'clipboard_items', 'reminders')) = 3
             AND (SELECT max(version) FROM schema_migrations) = ?1
             AND (SELECT applied_at FROM schema_migrations WHERE version=1) = ?2",
        rusqlite::params![version, created],
        |row| row.get(0),
    )
    .unwrap_or(false)
}

pub(crate) fn cleanup(conn: &Connection, paths: &DataPaths) -> DomainResult<()> {
    paths.check_backups_dir()?;
    // Resolve OS aliases such as /var -> /private/var on macOS before using
    // SQLite's NOFOLLOW. The backup directory itself must be a direct child.
    let root = paths
        .root
        .canonicalize()
        .map_err(|e| crate::storage_io_error("resolve data directory", e))?;
    let entries = fs::read_dir(root.join("backups"))
        .map_err(|e| crate::storage_io_error("list migration snapshots", e))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| crate::storage_io_error("read migration snapshot entry", e))?;
        let Some(version) = entry.file_name().to_str().and_then(snapshot_version) else {
            continue;
        };
        let metadata = entry
            .metadata()
            .map_err(|e| crate::storage_io_error("inspect migration snapshot", e))?;
        if !metadata.is_file() || crate::paths::is_link(&metadata) {
            continue;
        }
        let created: String = conn
            .query_row(
                "SELECT applied_at FROM schema_migrations WHERE version=1",
                [],
                |row| row.get(0),
            )
            .map_err(|e| super::migration_error("check migration snapshot origin", e))?;
        if matches_profile(&entry.path(), version, &created) {
            paths.check_backups_dir()?;
            fs::remove_file(entry.path())
                .map_err(|e| crate::storage_io_error("remove migration snapshot", e))?;
        }
    }
    Ok(())
}
