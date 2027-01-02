//! Recognize only private VACUUM INTO snapshots of this profile. Never recurse
//! into user directories, follow links or delete a file by extension alone.
use super::{Connection, DataPaths, DomainResult, LATEST_DB_VERSION};
use rusqlite::OpenFlags;
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
};

fn snapshot_version(name: &str, allow_legacy: bool) -> Option<i64> {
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
    (current || (allow_legacy && legacy)).then_some(number)
}

pub(super) fn profile_created(conn: &Connection) -> DomainResult<String> {
    conn.query_row(
        "SELECT applied_at FROM schema_migrations WHERE version=1",
        [],
        |row| row.get(0),
    )
    .map_err(|e| super::migration_error("check migration snapshot origin", e))
}

const SIDECARS: [&str; 4] = ["", "-journal", "-wal", "-shm"];

fn owner_record(name: &str, created: &str) -> String {
    dotools_protocol::sha256_hex(
        format!("DoTools migration snapshot v1\n{name}\n{created}").as_bytes(),
    )
}

// The marker is durable before SQLite writes any profile bytes. It remains
// locked during VACUUM so a simultaneous cleanup skips the active backup.
pub(super) fn reserve(paths: &DataPaths, name: &str, created: &str) -> DomainResult<fs::File> {
    paths.check_backups_dir()?;
    let marker = paths.backups_dir.join(format!("{name}.owner"));
    let mut owner = fs::File::create_new(marker)
        .map_err(|e| crate::storage_io_error("reserve snapshot marker", e))?;
    owner
        .lock()
        .map_err(|e| crate::storage_io_error("lock snapshot marker", e))?;
    // Do not claim a preexisting file or its SQLite sidecars.
    for suffix in SIDECARS {
        let path = paths.backups_dir.join(format!("{name}{suffix}"));
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(crate::storage_io_error("inspect snapshot destination", e)),
            Ok(_) => return Err(crate::corrupt_record("snapshot destination already exists")),
        }
    }
    fs::File::create_new(paths.backups_dir.join(name))
        .map_err(|e| crate::storage_io_error("reserve migration snapshot", e))?;
    owner
        .write_all(owner_record(name, created).as_bytes())
        .and_then(|_| owner.sync_all())
        .map_err(|e| crate::storage_io_error("persist snapshot marker", e))?;
    #[cfg(unix)]
    fs::File::open(&paths.backups_dir)
        .and_then(|dir| dir.sync_all())
        .map_err(|e| crate::storage_io_error("persist snapshot directory", e))?;
    Ok(owner)
}

fn remove_partial(paths: &DataPaths, name: &str, _owner: fs::File) -> DomainResult<()> {
    // Remove the marker last so a failure (or a second crash) can be retried.
    for suffix in SIDECARS.into_iter().chain([".owner"]) {
        paths.check_backups_dir()?;
        let path = paths.backups_dir.join(format!("{name}{suffix}"));
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(crate::storage_io_error("inspect incomplete snapshot", e)),
            Ok(meta) if !meta.is_file() || crate::paths::is_link(&meta) => continue,
            Ok(_) => fs::remove_file(path)
                .map_err(|e| crate::storage_io_error("remove incomplete snapshot", e))?,
        }
    }
    Ok(())
}

fn retire_interrupted(conn: &Connection, paths: &DataPaths, name: &str) -> DomainResult<()> {
    let Some(base) = name.strip_suffix(".partial") else {
        return Ok(());
    };
    // Legacy timestamp backups never used this protocol.
    if snapshot_version(base, false).is_none() {
        return Ok(());
    }
    let expected = owner_record(name, &profile_created(conn)?);
    let marker = paths.backups_dir.join(format!("{name}.owner"));
    let metadata = fs::symlink_metadata(&marker)
        .map_err(|e| crate::storage_io_error("inspect snapshot marker", e))?;
    if crate::paths::is_link(&metadata)
        || !metadata.is_file()
        || metadata.len() != expected.len() as u64
    {
        return Ok(());
    }
    let mut owner =
        fs::File::open(marker).map_err(|e| crate::storage_io_error("open snapshot marker", e))?;
    match owner.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(()),
        Err(fs::TryLockError::Error(e)) => {
            return Err(crate::storage_io_error("lock snapshot marker", e));
        }
    }
    let mut record = vec![0; expected.len()];
    owner
        .read_exact(&mut record)
        .map_err(|e| crate::storage_io_error("read snapshot marker", e))?;
    if record == expected.as_bytes() {
        remove_partial(paths, name, owner)?;
    }
    Ok(())
}

pub(super) fn create(conn: &Connection, paths: &DataPaths, applied: usize) -> DomainResult<()> {
    let base = format!("data_v{applied}_{}.db.bak", uuid::Uuid::new_v4());
    let name = format!("{base}.partial");
    let partial = paths.backups_dir.join(&name);
    let destination = partial
        .to_str()
        .ok_or_else(|| crate::corrupt_record("invalid backup path"))?;
    let owner = reserve(paths, &name, &profile_created(conn)?)?;
    // VACUUM INTO includes committed WAL frames. Atomically publish only
    // complete output without replacing any existing file at the final name.
    let result = conn
        .execute("VACUUM INTO ?1", [destination])
        .map_err(|error| super::migration_error("back up database before migration", error))
        .and_then(|_| {
            paths.check_backups_dir()?;
            let meta = fs::symlink_metadata(&partial)
                .map_err(|e| crate::storage_io_error("inspect migration snapshot", e))?;
            if !meta.is_file() || crate::paths::is_link(&meta) {
                return Err(crate::corrupt_record("unsafe migration snapshot"));
            }
            let backup = paths.backups_dir.join(base);
            // Reserve this exact name before replacing our own empty file.
            // This also works on filesystems without hard-link support.
            fs::File::create_new(&backup)
                .map_err(|e| crate::storage_io_error("reserve completed snapshot", e))?;
            fs::rename(&partial, backup)
                .map_err(|e| crate::storage_io_error("publish migration snapshot", e))
        });
    remove_partial(paths, &name, owner)?;
    result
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
        let filename = entry.file_name();
        let Some(name) = filename.to_str() else {
            continue;
        };
        if let Some(partial) = name.strip_suffix(".owner") {
            retire_interrupted(conn, paths, partial)?;
            continue;
        }
        let Some(version) = snapshot_version(name, true) else {
            continue;
        };
        let metadata = entry
            .metadata()
            .map_err(|e| crate::storage_io_error("inspect migration snapshot", e))?;
        if !metadata.is_file() || crate::paths::is_link(&metadata) {
            continue;
        }
        let created = profile_created(conn)?;
        if matches_profile(&entry.path(), version, &created) {
            paths.check_backups_dir()?;
            fs::remove_file(entry.path())
                .map_err(|e| crate::storage_io_error("remove migration snapshot", e))?;
        }
    }
    Ok(())
}
