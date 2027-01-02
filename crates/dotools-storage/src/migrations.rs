use crate::paths::DataPaths;
use chrono::Utc;
use dotools_protocol::{DomainError, DomainResult, ErrorCode};
use rusqlite::Connection;

pub(crate) mod snapshots;

// Append only. Release versions start at 1 and cannot have gaps.
const MIGRATIONS: &[(i64, &str)] = &[
    (1, MIGRATION_V1),
    (2, MIGRATION_V2),
    (3, MIGRATION_V3),
    (4, MIGRATION_V4),
    (5, MIGRATION_V5),
    (6, MIGRATION_V6),
    (7, MIGRATION_V7),
    (8, MIGRATION_V8),
    (9, MIGRATION_V9),
    (10, MIGRATION_V10),
];
/// Most recent schema version understood by this build.
pub const LATEST_DB_VERSION: i64 = MIGRATIONS.len() as i64;

// Preserve damaged records and their revisions outside normal listings. Their
// IDs remain reserved so a different author cannot inherit old snapshots.
const MIGRATION_V10: &str = "ALTER TABLE plugins ADD COLUMN discarded INTEGER NOT NULL DEFAULT 0;";

// Bound the exception to an exact deletion, even on profiles over the new quota.
const MIGRATION_V9: &str = "ALTER TABLE plugin_revisions ADD COLUMN restore_ceiling INTEGER;";

// The author of the manifest, owner of the ID and actor who activated the
// revision can be different. Only the current status is known for old data.
const MIGRATION_V8: &str = r#"
ALTER TABLE plugin_revisions ADD COLUMN revision_status TEXT;
ALTER TABLE plugin_revisions ADD COLUMN modified_by_ai INTEGER;
UPDATE plugin_revisions SET revision_status = (
 SELECT status FROM plugins WHERE id=plugin_id AND active_revision=revision
);
"#;

// An old plugin's creator may differ from the author of its active manifest.
// Leave legacy revision sources unknown and require an explicit read grant.
const MIGRATION_V5: &str = r#"
ALTER TABLE plugin_revisions ADD COLUMN source_client_id TEXT;
"#;

// Daily retries coexist with the next regular occurrence. Keep the counter
// durable and independent of the delivery status and any user-visible text.
const MIGRATION_V7: &str = r#"
ALTER TABLE reminder_occurrences ADD COLUMN daily_retry INTEGER NOT NULL DEFAULT 0;
CREATE INDEX idx_daily_retries ON reminder_occurrences(reminder_id, definition_revision)
    WHERE daily_retry > 0;
"#;

// Schema v2 shipped with the corrected default. Preserve explicit follow-mode
// choices made since that upgrade, including on databases already at v4.
// The scheduler revalidates the pending wall clock before the first claim.
const MIGRATION_V6: &str = r#"
UPDATE reminders
SET schedule_json = json_set(schedule_json, '$.follow_current_timezone', json('false'))
WHERE julianday(updated_at) <= (SELECT julianday(applied_at) FROM schema_migrations WHERE version=2)
  AND CASE WHEN json_valid(schedule_json) THEN
      json_extract(schedule_json, '$.kind') = 'daily'
      AND json_type(schedule_json, '$.follow_current_timezone') = 'true'
      AND (trim(json_extract(schedule_json, '$.timezone')) LIKE '%/%'
           OR upper(trim(json_extract(schedule_json, '$.timezone'))) = 'UTC')
  END;
"#;

// A legacy record has no verified connection time or recoverable display label.
// Never create a pairing during migration. Only the local user may select this ID.
const MIGRATION_V4: &str = r#"
ALTER TABLE mcp_clients ADD COLUMN display_label TEXT;
ALTER TABLE mcp_clients ADD COLUMN last_seen_at TEXT;
"#;

// Keep the original RFC3339 timestamp for sub-millisecond precision. Earlier
// versions always wrote UTC with 0, 3, 6 or 9 fractional digits. Parse seconds
// separately because SQLite rounds fractions near the end of a second.
const MIGRATION_V3: &str = r#"
ALTER TABLE reminder_occurrences ADD COLUMN scheduled_for_ms INTEGER;
UPDATE reminder_occurrences
SET scheduled_for_ms = unixepoch(substr(scheduled_for, 1, 19)) * 1000 +
    CASE WHEN substr(scheduled_for, 20, 1) = '.'
         THEN CAST(substr(scheduled_for, 21, 3) AS INTEGER)
         ELSE 0 END
WHERE scheduled_for GLOB '????-??-??T??:??:??*';
DROP INDEX IF EXISTS idx_occurrences_scheduled;
CREATE INDEX idx_occurrences_scheduled ON reminder_occurrences(status, scheduled_for_ms);
"#;

const MIGRATION_V2: &str = r#"
CREATE TABLE IF NOT EXISTS host_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
"#;

const MIGRATION_V1: &str = include_str!("migrations/001_initial.sql");

/// Configures SQLite pragmas for a host connection before migrations run.
pub fn configure_connection(conn: &Connection) -> DomainResult<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA secure_delete = ON;
         PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;",
    )
    .map_err(|e| migration_error("initialize PRAGMA", e))
}

/// Apply the pending migrations in a single transaction. SQLite rolls back both
/// the DDL and the version records on failure, including on an interrupted upgrade.
pub fn run_migrations(conn: &mut Connection, paths: &DataPaths) -> DomainResult<()> {
    migrate(conn, paths, MIGRATIONS)
}

fn migration_error(context: &str, error: rusqlite::Error) -> DomainError {
    crate::storage_error::sqlite(context, error)
}

fn migrate(conn: &mut Connection, paths: &DataPaths, plan: &[(i64, &str)]) -> DomainResult<()> {
    for (index, (version, sql)) in plan.iter().enumerate() {
        if *version != index as i64 + 1 || sql.trim().is_empty() {
            return Err(DomainError::new(
                ErrorCode::StorageError,
                "invalid migration plan",
            ));
        }
    }
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations')",
        [], |r| r.get(0)
    ).map_err(|e| migration_error("probe migration history", e))?;
    let applied = if exists {
        let (count, min, max): (i64, i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(MIN(version), 0), COALESCE(MAX(version), 0) FROM schema_migrations",
            [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).map_err(|e| migration_error("read migration history", e))?;
        if max > plan.len() as i64 {
            return Err(DomainError::new(
                ErrorCode::ProtocolMismatch,
                format!(
                    "database schema version {max} is newer than supported version {}",
                    plan.len()
                ),
            ));
        }
        if count != max || (count > 0 && min != 1) {
            return Err(crate::corrupt_record("incomplete migration history"));
        }
        max as usize
    } else {
        0
    };
    if applied == plan.len() {
        // Also retire copies from previous releases or interrupted upgrades.
        if let Err(error) = snapshots::cleanup(conn, paths) {
            tracing::warn!("migration snapshot cleanup deferred: {error}");
        }
        return Ok(());
    }
    if applied > 0 {
        // Retry only after removing earlier snapshots of this profile.
        snapshots::cleanup(conn, paths)?;
        snapshots::create(conn, paths, applied)?;
    }
    let result = apply_pending(conn, &plan[applied..]);
    // The transaction has committed or rolled back. Never delete the recovery
    // copy while SQLite is still in a transaction or cannot verify the profile.
    if applied > 0
        && conn.is_autocommit()
        && let Err(error) = snapshots::cleanup(conn, paths)
    {
        tracing::warn!("migration snapshot cleanup deferred: {error}");
    }
    result
}

fn apply_pending(conn: &mut Connection, pending: &[(i64, &str)]) -> DomainResult<()> {
    let tx = conn
        .transaction()
        .map_err(|e| migration_error("begin migration", e))?;
    for &(version, sql) in pending {
        tx.execute_batch(sql)
            .map_err(|e| migration_error(&format!("apply migration v{version}"), e))?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
            rusqlite::params![version, Utc::now().to_rfc3339()],
        )
        .map_err(|e| migration_error(&format!("record migration v{version}"), e))?;
    }
    tx.commit()
        .map_err(|e| migration_error("commit migrations", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_v1(test: impl FnOnce(&mut Connection, &DataPaths)) {
        let paths = DataPaths::from_root(
            std::env::temp_dir().join(format!("dp-upgrade-{}", uuid::Uuid::new_v4())),
        );
        paths.ensure_dirs().unwrap();
        let mut db = Connection::open(&paths.db_path).unwrap();
        configure_connection(&db).unwrap();
        db.execute_batch(MIGRATION_V1).unwrap();
        db.execute_batch(include_str!("../tests/fixtures/v1.sql"))
            .unwrap();
        test(&mut db, &paths);
        drop(db);
        std::fs::remove_dir_all(&paths.root).unwrap();
    }

    fn inspect(db: &Connection) -> (i64, String) {
        db.query_row("SELECT MAX(version), (SELECT title FROM history_entries WHERE item_id='note') FROM schema_migrations",
            [], |r|Ok((r.get(0)?,r.get(1)?))).unwrap()
    }

    #[test]
    fn upgrades_v1_once_preserving_wal_data_without_retaining_a_private_copy() {
        with_v1(|db, paths| {
            run_migrations(db, paths).unwrap();
            run_migrations(db, paths).unwrap();
            assert_eq!(inspect(db), (LATEST_DB_VERSION, "Notes".into()));
            db.execute("INSERT INTO host_settings VALUES ('test','yes','2026')", [])
                .unwrap();
            assert_eq!(std::fs::read_dir(&paths.backups_dir).unwrap().count(), 0);
        });
    }

    #[test]
    fn upgrades_and_clipboard_clear_remove_only_matching_profile_snapshots() {
        with_v1(|db, paths| {
            let snapshot = paths
                .backups_dir
                .join(format!("data_v1_{}.db.bak", uuid::Uuid::new_v4()));
            let legacy = paths.backups_dir.join("data_v1_20260101T120000Z.db.bak");
            let user = paths.backups_dir.join("data_v1_manual.db.bak");
            let other = paths
                .backups_dir
                .join(format!("data_v1_{}.db.bak", uuid::Uuid::new_v4()));
            let foreign = paths
                .backups_dir
                .join(format!("data_v1_{}.db.bak", uuid::Uuid::new_v4()));
            db.execute("VACUUM INTO ?1", [snapshot.to_str().unwrap()])
                .unwrap();
            let backup = Connection::open(&snapshot).unwrap();
            assert_eq!(inspect(&backup), (1, "Notes".into()));
            drop(backup);
            for target in [&legacy, &user, &other] {
                std::fs::copy(&snapshot, target).unwrap();
            }
            Connection::open(&other)
                .unwrap()
                .execute(
                    "UPDATE schema_migrations SET applied_at='another profile'",
                    [],
                )
                .unwrap();
            std::fs::write(&foreign, b"not a database").unwrap();
            run_migrations(db, paths).unwrap();
            assert!(!snapshot.exists() && !legacy.exists());
            std::fs::copy(&user, &snapshot).unwrap();
            run_migrations(db, paths).unwrap();
            assert!(!snapshot.exists());
            std::fs::copy(&user, &snapshot).unwrap();
            crate::clipboard::clear_clipboard(db, paths, true).unwrap();
            assert!(!snapshot.exists());
            assert!(user.exists() && foreign.exists() && other.exists());
        });
    }

    #[test]
    fn interrupted_snapshot_cleanup_recovers_without_opening_the_incomplete_database() {
        with_v1(|db, paths| {
            let name = format!("data_v1_{}.db.bak.partial", uuid::Uuid::new_v4());
            let file = |suffix: &str| paths.backups_dir.join(format!("{name}{suffix}"));
            let owner =
                snapshots::reserve(paths, &name, &snapshots::profile_created(db).unwrap()).unwrap();
            for suffix in ["", "-journal", "-wal", "-shm", ".notes"] {
                std::fs::write(file(suffix), b"synthetic private data").unwrap();
            }
            snapshots::cleanup(db, paths).unwrap();
            assert!(
                file("").exists() && file("-journal").exists(),
                "active backup"
            );
            drop(owner); // Crash during VACUUM. SQLite cannot open this incomplete copy.
            run_migrations(db, paths).unwrap();
            for suffix in ["", "-journal", "-wal", "-shm", ".owner"] {
                assert!(!file(suffix).exists(), "retained {suffix}");
            }
            assert!(file(".notes").exists());
            assert_eq!(inspect(db), (LATEST_DB_VERSION, "Notes".into()));
        });
    }

    #[test]
    fn partial_cleanup_requires_a_matching_profile_and_a_real_marker() {
        with_v1(|db, paths| {
            let candidate = || format!("data_v1_{}.db.bak.partial", uuid::Uuid::new_v4());
            let other = candidate();
            drop(snapshots::reserve(paths, &other, "other profile").unwrap());
            let unmarked = candidate();
            let manual = candidate();
            let marker = paths.backups_dir.join(format!("{manual}.owner"));
            std::fs::write(&marker, [b'x'; 64]).unwrap();
            for name in [&other, &unmarked, &manual] {
                std::fs::write(paths.backups_dir.join(name), b"user data").unwrap();
            }
            let current = candidate();
            drop(
                snapshots::reserve(paths, &current, &snapshots::profile_created(db).unwrap())
                    .unwrap(),
            );
            let journal = paths.backups_dir.join(format!("{current}-journal"));
            std::fs::write(&journal, b"leftover").unwrap();
            std::fs::remove_file(paths.backups_dir.join(&current)).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(
                paths.backups_dir.join(&manual),
                paths.backups_dir.join(&current),
            )
            .unwrap();
            crate::clipboard::clear_clipboard(db, paths, true).unwrap();
            assert!(!journal.exists());
            #[cfg(unix)]
            assert!(paths.backups_dir.join(current).is_symlink());
            for name in [other, unmarked, manual] {
                assert_eq!(
                    std::fs::read(paths.backups_dir.join(name)).unwrap(),
                    b"user data"
                );
            }
            assert!(marker.exists());
        });
    }

    #[test]
    fn never_remove_a_snapshot_outside_the_profiles_backup_directory() {
        with_v1(|db, paths| {
            let mut redirected = paths.clone();
            redirected.backups_dir = paths.root.join("manual");
            std::fs::create_dir(&redirected.backups_dir).unwrap();
            let saved = redirected
                .backups_dir
                .join(format!("data_v1_{}.db.bak", uuid::Uuid::new_v4()));
            db.execute("VACUUM INTO ?1", [saved.to_str().unwrap()])
                .unwrap();
            assert!(snapshots::cleanup(db, &redirected).is_err());
            #[cfg(unix)]
            {
                let link = paths.backups_dir.join(saved.file_name().unwrap());
                std::os::unix::fs::symlink(&saved, &link).unwrap();
                snapshots::cleanup(db, paths).unwrap();
                assert!(link.is_symlink());
                std::fs::remove_file(link).unwrap();
                std::fs::remove_dir(&paths.backups_dir).unwrap();
                std::os::unix::fs::symlink(&redirected.backups_dir, &paths.backups_dir).unwrap();
                assert!(snapshots::cleanup(db, paths).is_err());
                assert!(paths.ensure_dirs().is_err());
            }
            assert!(saved.is_file());
        });
    }

    #[test]
    fn upgrades_v4_without_assigning_an_author_to_legacy_source() {
        with_v1(|db, paths| {
            migrate(db, paths, &MIGRATIONS[..4]).unwrap();
            db.execute(
                "INSERT INTO plugin_revisions VALUES ('p',1,'hash','path','{}','2001-01-01T00:00:00Z')",
                [],
            ).unwrap();
            run_migrations(db, paths).unwrap();
            let author: Option<String> = db
                .query_row(
                    "SELECT source_client_id FROM plugin_revisions WHERE plugin_id='p'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(author, None);
        });
    }

    #[test]
    fn named_zone_upgrade_preserves_local_and_later_explicit_follow_settings() {
        with_v1(|db, paths| {
            migrate(db, paths, &MIGRATIONS[..4]).unwrap();
            db.execute_batch(r#"
                INSERT INTO reminders (id,title,schedule_json,status,missed_policy,revision,created_at,updated_at)
                SELECT 'local',title,json_set(schedule_json,'$.timezone','Local'),status,missed_policy,revision,created_at,updated_at FROM reminders WHERE id='shanghai';
                INSERT INTO reminders (id,title,schedule_json,status,missed_policy,revision,created_at,updated_at)
                SELECT 'explicit',title,schedule_json,status,missed_policy,revision,created_at,'2099-02-01T00:00:00Z' FROM reminders WHERE id='shanghai';
            "#).unwrap();
            run_migrations(db, paths).unwrap();
            for (id, expected) in [("shanghai", false), ("local", true), ("explicit", true)] {
                let def = crate::reminders::get_reminder(db, id).unwrap().unwrap();
                let dotools_protocol::ScheduleSpec::Daily {
                    follow_current_timezone,
                    ..
                } = def.schedule
                else {
                    panic!("expected daily schedule");
                };
                assert_eq!(follow_current_timezone, expected, "{id}");
            }
        });
    }

    #[test]
    fn upgrades_v3_keeping_grants_without_inventing_a_client_label() {
        with_v1(|db, paths| {
            let mut granted =
                dotools_protocol::ClientPrivacyGrants::conservative_default("mcp-0123456789abcdef");
            granted.allow_history_read = true;
            crate::operations::save_client_grants(db, &granted).unwrap();
            migrate(db, paths, &MIGRATIONS[..3]).unwrap();
            run_migrations(db, paths).unwrap();
            let metadata: (Option<String>, Option<String>) = db
                .query_row(
                    "SELECT display_label, last_seen_at FROM mcp_clients WHERE client_id='mcp-0123456789abcdef'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(metadata, (None, None));
            assert_eq!(
                crate::operations::get_or_create_client_grants(db, "mcp-0123456789abcdef").unwrap(),
                granted
            );
            crate::operations::record_mcp_connection(db, "mcp-new", "codex").unwrap();
            let list = crate::operations::list_mcp_client_access(db).unwrap();
            let old = list
                .iter()
                .find(|row| row.grants.client_id == "mcp-0123456789abcdef")
                .unwrap();
            let new = list
                .iter()
                .find(|row| row.grants.client_id == "mcp-new")
                .unwrap();
            assert_eq!(old.grants, granted);
            assert!(old.display_label.is_none());
            assert_eq!(new.display_label.as_deref(), Some("codex"));
            assert!(new.last_seen_at.is_some());
            assert!(!old.can_pair_with(new));
            assert_eq!(
                crate::operations::mcp_identity(db, "mcp-new").unwrap(),
                "mcp-new"
            );
            assert!(new.can_pair_with(old));
            let mut missing = old.clone();
            missing.last_seen_at = new.last_seen_at;
            assert!(!new.can_pair_with(&missing));
            let mut stale = new.clone();
            stale.last_seen_at = Some(chrono::Utc::now() - chrono::Duration::minutes(11));
            assert!(!stale.can_pair_with(old));
            crate::operations::set_mcp_pairing(db, "mcp-new", &old.grants.client_id, true).unwrap();
            assert_eq!(
                crate::operations::mcp_identity(db, "mcp-new").unwrap(),
                old.grants.client_id
            );
            crate::operations::set_mcp_pairing(db, "mcp-new", &old.grants.client_id, false)
                .unwrap();

            // Never pair a name with a different ID if the stored record is damaged.
            db.execute(
                "UPDATE mcp_clients SET client_id='other' WHERE client_id='mcp-0123456789abcdef'",
                [],
            )
            .unwrap();
            assert!(crate::operations::list_mcp_client_access(db).is_err());
            assert!(crate::operations::get_or_create_client_grants(db, "other").is_err());
            assert!(crate::operations::list_all_client_grants(db).is_err());
            assert!(
                crate::operations::mutate_client_grants_with_audit(
                    db,
                    "other",
                    "host_ui",
                    "test",
                    |_| panic!("mismatched grants should not reach the editor")
                )
                .is_err()
            );
        });
    }

    #[test]
    fn migrates_legacy_utc_times_without_rounding_or_claiming_extended_years() {
        with_v1(|db, paths| {
            db.execute_batch(r#"
                INSERT INTO reminders (id,title,schedule_json,status,missed_policy,revision,created_at,updated_at)
                VALUES ('r','r','{"kind":"relative_seconds","delay_seconds":1}','"enabled"','"deliver_on_wake"',1,'2027-01-01T00:00:00Z','2027-01-01T00:00:00Z');
            "#).unwrap();
            for (id, time) in [
                ("whole", "2027-01-01T00:00:00+00:00"),
                ("fraction", "2027-01-01T00:00:00.999999999+00:00"),
                ("invalid", "+10000-01-01T00:00:00+00:00"),
            ] {
                db.execute(
                    r#"INSERT INTO reminder_occurrences VALUES
                    (?1,'r',1,?2,'"scheduled"','"not_determined"',NULL,NULL,'2027-01-01T00:00:00Z')"#,
                    [id, time],
                ).unwrap();
            }
            run_migrations(db, paths).unwrap();
            let now = "2027-01-01T00:00:00Z".parse().unwrap();
            assert_eq!(
                crate::reminders::list_due_occurrences(db, now)
                    .unwrap()
                    .len(),
                1
            );
            let later = now + chrono::Duration::seconds(1);
            assert_eq!(
                crate::reminders::list_due_occurrences(db, later)
                    .unwrap()
                    .len(),
                2
            );
            let ms: i64 = db.query_row(
                "SELECT scheduled_for_ms FROM reminder_occurrences WHERE occurrence_id='fraction'",
                [], |r|r.get(0),
            ).unwrap();
            assert_eq!(ms, now.timestamp_millis() + 999);
        });
    }

    #[test]
    fn failed_upgrade_rolls_back_ddl_data_and_versions_before_retry() {
        with_v1(|db, paths| {
            let plan = [
                (1, MIGRATION_V1),
                (2, MIGRATION_V2),
                (
                    3,
                    "DELETE FROM history_entries; INSERT INTO missing VALUES(1);",
                ),
            ];
            assert!(migrate(db, paths, &plan).is_err());
            assert!(migrate(db, paths, &plan).is_err());
            assert_eq!(std::fs::read_dir(&paths.backups_dir).unwrap().count(), 0);
            assert_eq!(inspect(db), (1, "Notes".into()));
            assert!(db.prepare("SELECT * FROM host_settings").is_err());
            run_migrations(db, paths).unwrap();
            assert_eq!(inspect(db), (LATEST_DB_VERSION, "Notes".into()));
        });
    }

    #[test]
    fn refuses_newer_versions_and_missing_steps_without_touching_data() {
        with_v1(|db, paths| {
            db.execute(
                "UPDATE schema_migrations SET version=?1",
                [LATEST_DB_VERSION + 1],
            )
            .unwrap();
            assert_eq!(
                run_migrations(db, paths).unwrap_err().code,
                ErrorCode::ProtocolMismatch
            );
            db.execute(
                "UPDATE schema_migrations SET version=?1",
                [LATEST_DB_VERSION],
            )
            .unwrap();
            assert_eq!(
                run_migrations(db, paths).unwrap_err().code,
                ErrorCode::StorageError
            );
            assert_eq!(inspect(db), (LATEST_DB_VERSION, "Notes".into()));
            assert_eq!(std::fs::read_dir(&paths.backups_dir).unwrap().count(), 0);
        });
    }
}
