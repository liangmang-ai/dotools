use crate::paths::DataPaths;
use chrono::Utc;
use dotools_protocol::{DomainError, DomainResult, ErrorCode};
use rusqlite::Connection;

pub const LATEST_DB_VERSION: i64 = 2;

const MIGRATION_V2: &str = r#"
CREATE TABLE IF NOT EXISTS host_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
"#;

const MIGRATION_V1: &str = r#"
CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS plugins (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    runtime TEXT NOT NULL,
    origin TEXT NOT NULL,
    status TEXT NOT NULL,
    locked INTEGER NOT NULL DEFAULT 0,
    active_revision INTEGER NOT NULL,
    latest_revision INTEGER NOT NULL,
    content_hash TEXT NOT NULL,
    approved_permissions_json TEXT NOT NULL,
    created_by_client TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS plugin_revisions (
    plugin_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    content_hash TEXT NOT NULL,
    snapshot_path TEXT NOT NULL,
    manifest_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (plugin_id, revision)
);

CREATE TABLE IF NOT EXISTS plugin_drafts (
    draft_id TEXT PRIMARY KEY,
    plugin_id TEXT NOT NULL,
    status TEXT NOT NULL,
    origin TEXT NOT NULL,
    locked INTEGER NOT NULL DEFAULT 0,
    base_revision INTEGER,
    draft_revision INTEGER NOT NULL,
    client_id TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    manifest_json TEXT NOT NULL,
    user_taken_over INTEGER NOT NULL DEFAULT 0,
    expires_at TEXT NOT NULL,
    revoked_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS approvals (
    operation_id TEXT PRIMARY KEY,
    plugin_id TEXT NOT NULL,
    client_id TEXT NOT NULL,
    action TEXT NOT NULL,
    action_summary TEXT NOT NULL,
    base_revision INTEGER,
    target_revision INTEGER NOT NULL,
    candidate_snapshot_path TEXT,
    content_hash TEXT NOT NULL,
    requested_permissions_json TEXT NOT NULL,
    diff_summary TEXT NOT NULL,
    status TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL,
    decided_at TEXT
);

CREATE TABLE IF NOT EXISTS operations (
    operation_id TEXT PRIMARY KEY,
    client_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    summary TEXT,
    result_json TEXT,
    error_json TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS idempotency_records (
    client_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    response_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (client_id, idempotency_key)
);

CREATE TABLE IF NOT EXISTS audit_logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    actor_client_id TEXT NOT NULL,
    action TEXT NOT NULL,
    target_id TEXT,
    detail_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS history_entries (
    item_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    subtitle TEXT,
    target_json TEXT NOT NULL,
    use_count INTEGER NOT NULL DEFAULT 1,
    last_used_at TEXT NOT NULL,
    stale INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS pinned_items (
    item_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    subtitle TEXT,
    target_json TEXT NOT NULL,
    sort_order INTEGER NOT NULL,
    pinned_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS clipboard_items (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    content_hash TEXT NOT NULL UNIQUE,
    text_content TEXT,
    image_rel_path TEXT,
    size_bytes INTEGER NOT NULL,
    source_app TEXT,
    pinned INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    last_used_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS reminders (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    body TEXT,
    schedule_json TEXT NOT NULL,
    status TEXT NOT NULL,
    missed_policy TEXT NOT NULL,
    on_click_action_json TEXT,
    revision INTEGER NOT NULL,
    created_by_client TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS reminder_occurrences (
    occurrence_id TEXT PRIMARY KEY,
    reminder_id TEXT NOT NULL,
    definition_revision INTEGER NOT NULL,
    scheduled_for TEXT NOT NULL,
    status TEXT NOT NULL,
    permission_status TEXT NOT NULL,
    os_notification_id TEXT,
    error_message TEXT,
    updated_at TEXT NOT NULL,
    FOREIGN KEY (reminder_id) REFERENCES reminders(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS mcp_clients (
    client_id TEXT PRIMARY KEY,
    grants_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS target_bindings (
    target_key TEXT PRIMARY KEY,
    plugin_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    binding_json TEXT NOT NULL,
    verified_at TEXT,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_history_last_used ON history_entries(last_used_at DESC);
CREATE INDEX IF NOT EXISTS idx_clipboard_last_used ON clipboard_items(pinned DESC, last_used_at DESC);
CREATE INDEX IF NOT EXISTS idx_occurrences_scheduled ON reminder_occurrences(status, scheduled_for ASC);
CREATE INDEX IF NOT EXISTS idx_approvals_status ON approvals(status, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_operations_client ON operations(client_id, status, updated_at DESC);
"#;

pub fn configure_connection(conn: &Connection) -> DomainResult<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;",
    )
    .map_err(|e| DomainError::new(ErrorCode::StorageError, format!("PRAGMA init failed: {e}")))
}

/// Checks migration table existence properly (fixes ST-01), rejects newer DB versions,
/// and performs a consistent WAL-safe `VACUUM INTO` backup before upgrading (fixes ST-02).
pub fn run_migrations(conn: &mut Connection, paths: &DataPaths) -> DomainResult<()> {
    let has_table: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("failed probing schema_migrations: {e}"),
            )
        })?;

    let applied_version: i64 = if has_table != 0 {
        conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |r| r.get(0),
        )
        .map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("failed reading schema_migrations version: {e}"),
            )
        })?
    } else {
        0
    };

    if applied_version > LATEST_DB_VERSION {
        return Err(DomainError::new(
            ErrorCode::ProtocolMismatch,
            format!(
                "database schema version {applied_version} is newer than supported version {LATEST_DB_VERSION}"
            ),
        ));
    }

    if applied_version == LATEST_DB_VERSION {
        return Ok(());
    }

    // Consistent WAL-safe backup before upgrading an existing schema (ST-02)
    if applied_version > 0 {
        let backup_name = format!(
            "data_v{applied_version}_{}.db.bak",
            Utc::now().format("%Y%m%dT%H%M%SZ")
        );
        let backup_path = paths.backups_dir.join(backup_name);
        let escaped = backup_path.to_string_lossy().replace('\'', "''");
        conn.execute(&format!("VACUUM INTO '{escaped}'"), [])
            .map_err(|e| {
                DomainError::new(
                    ErrorCode::StorageError,
                    format!("consistent pre-migration backup failed: {e}"),
                )
            })?;
    }

    let tx = conn.transaction().map_err(|e| {
        DomainError::new(
            ErrorCode::StorageError,
            format!("migration tx start failed: {e}"),
        )
    })?;
    let now = Utc::now().to_rfc3339();
    if applied_version < 1 {
        tx.execute_batch(MIGRATION_V1).map_err(|e| {
            DomainError::new(ErrorCode::StorageError, format!("migration v1 failed: {e}"))
        })?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (1, ?1)",
            rusqlite::params![now],
        )
        .map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("failed to record migration v1: {e}"),
            )
        })?;
    }
    if applied_version < 2 {
        tx.execute_batch(MIGRATION_V2).map_err(|e| {
            DomainError::new(ErrorCode::StorageError, format!("migration v2 failed: {e}"))
        })?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (2, ?1)",
            rusqlite::params![now],
        )
        .map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("failed to record migration v2: {e}"),
            )
        })?;
    }
    tx.commit().map_err(|e| {
        DomainError::new(
            ErrorCode::StorageError,
            format!("migration commit failed: {e}"),
        )
    })?;
    Ok(())
}
