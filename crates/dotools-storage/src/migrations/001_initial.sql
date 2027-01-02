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
