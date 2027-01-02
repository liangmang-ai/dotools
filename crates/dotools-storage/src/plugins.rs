use crate::paths::DataPaths;
use chrono::{DateTime, Utc};
use dotools_protocol::{
    ApprovalAction, ApprovalRecord, ApprovalStatus, DomainError, DomainResult, DraftRecord,
    DraftStatus, ErrorCode, OperationRecord, OperationStatus, Permission, PluginKind,
    PluginManifest, PluginOrigin, PluginRecord, PluginRevisionRecord, PluginRuntime, PluginStatus,
    canonical_manifest_json_and_hash, parse_strict_plugin_bytes,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

/// Input describing a single atomic plugin activation or mutation transaction.
#[derive(Debug, Clone)]
pub struct ActivationPlan {
    /// Validated plugin definition to publish.
    pub manifest: PluginManifest,
    /// Provenance for a new plugin. Updates preserve existing provenance.
    pub origin: PluginOrigin,
    /// Desired plugin state after activation.
    pub status: PluginStatus,
    /// Permissions granted for the new revision.
    pub approved_permissions: Vec<Permission>,
    /// Active revision observed by the editor. Use `None` or zero for a new plugin.
    pub expected_revision: Option<u64>,
    /// Trusted client identity for lock checks, replay and auditing.
    pub actor_client_id: String,
    /// Caller-provided request key scoped to one client.
    pub idempotency_key: Option<String>,
    /// Digest binding the replay key to the request payload.
    pub request_hash: Option<String>,
    /// Related operation to finalize in this transaction, if any.
    pub operation_id: Option<String>,
    /// Action name to include in the audit trail.
    pub audit_action: String,
    /// When set, marks this draft as Committed atomically inside the same transaction.
    pub commit_draft_id: Option<String>,
}

/// Cached response for one client's request and payload hash.
#[derive(Debug, Clone)]
pub struct IdempotencyRecord {
    /// Client namespace in which the request key is unique.
    pub client_id: String,
    /// Caller-provided request key scoped to one client.
    pub idempotency_key: String,
    /// Digest binding the replay key to the request payload.
    pub request_hash: String,
    /// Serialized successful response returned on a matching retry.
    pub response_json: String,
}

/// Result of a replay check. Reusing a key for another payload is an error.
#[derive(Debug, Clone)]
pub enum IdempotencyLookup {
    /// No saved response exists for this client and key.
    NotFound,
    /// The same request already succeeded. Contains its serialized response.
    Matched(String),
}

/// RAII cleanup guard ensuring a newly created snapshot file is removed if the DB transaction fails.
struct SnapshotRollbackGuard {
    path: Option<PathBuf>,
}

impl SnapshotRollbackGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for SnapshotRollbackGuard {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            let _ = fs::remove_file(&p);
            if let Some(parent) = p.parent() {
                let _ = fs::remove_dir(parent);
            }
        }
    }
}

/// Checks the client key and request hash using the caller's connection or transaction.
/// A mismatched hash returns `IdempotencyConflict`.
pub fn check_idempotency_tx(
    conn: &Connection,
    client_id: &str,
    idempotency_key: &str,
    request_hash: &str,
) -> DomainResult<IdempotencyLookup> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT request_hash, response_json FROM idempotency_records
             WHERE client_id = ?1 AND idempotency_key = ?2",
            params![client_id, idempotency_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(storage_err)?;

    match row {
        None => Ok(IdempotencyLookup::NotFound),
        Some((stored_hash, response_json)) => {
            if stored_hash != request_hash {
                Err(DomainError::new(
                    ErrorCode::IdempotencyConflict,
                    format!(
                        "idempotency_key `{idempotency_key}` was already used with a different request payload"
                    ),
                ))
            } else {
                Ok(IdempotencyLookup::Matched(response_json))
            }
        }
    }
}

fn validate_safe_plugin_id(plugin_id: &str) -> DomainResult<()> {
    if !dotools_protocol::portable_plugin_id(plugin_id) {
        return Err(DomainError::new(
            ErrorCode::ValidationFailed,
            format!("unsafe plugin_id `{plugin_id}` for snapshot path"),
        ));
    }
    Ok(())
}

/// Writes an immutable revision snapshot file without ever overwriting an existing file.
pub fn write_immutable_snapshot(
    paths: &DataPaths,
    plugin_id: &str,
    revision: u64,
    canonical_json: &str,
) -> DomainResult<PathBuf> {
    validate_safe_plugin_id(plugin_id)?;
    let target = paths.revision_file(plugin_id, revision);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| crate::storage_io_error("create revision directory", e))?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(|e| crate::storage_io_error("create immutable snapshot", e))?;
    // Arm rollback guard immediately after creating the file so partial write/sync errors
    // never leave a half-written file blocking retry.
    let mut guard = SnapshotRollbackGuard::new(target.clone());
    file.write_all(canonical_json.as_bytes())
        .map_err(|e| crate::storage_io_error("write immutable snapshot", e))?;
    file.sync_all()
        .map_err(|e| crate::storage_io_error("sync immutable snapshot", e))?;
    guard.disarm();
    Ok(target)
}

/// Atomically writes immutable snapshot + activates revision in SQLite IMMEDIATE transaction
/// with mandatory CAS on updates, paired idempotency validation,
/// rollback cleanup guard, authoritative re-read, and approval sync.
pub fn activate_plugin(
    conn: &mut Connection,
    paths: &DataPaths,
    plan: &ActivationPlan,
) -> DomainResult<(PluginRecord, Option<String>)> {
    // Enforce paired idempotency arguments
    if plan.idempotency_key.is_some() != plan.request_hash.is_some() {
        return Err(DomainError::new(
            ErrorCode::ValidationFailed,
            "idempotency_key and request_hash must either both be present or both be None",
        ));
    }

    let (canonical_json, content_hash) = canonical_manifest_json_and_hash(&plan.manifest)?;
    let _ = parse_strict_plugin_bytes(canonical_json.as_bytes())?;

    let now = Utc::now();
    let now_str = now.to_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;

    // 1. Idempotency check inside the transaction
    if let (Some(idem_key), Some(req_hash)) = (&plan.idempotency_key, &plan.request_hash)
        && let IdempotencyLookup::Matched(cached_json) =
            check_idempotency_tx(&tx, &plan.actor_client_id, idem_key, req_hash)?
    {
        let cached: PluginRecord =
            serde_json::from_str(&cached_json).map_err(crate::storage_decode_error)?;
        return Ok((cached, Some(cached_json)));
    }

    // 2. Require expected_revision on updates to prevent stale overwrites.
    let existing: Option<(u64, u64, String, i64, String)> = tx
        .query_row(
            "SELECT active_revision, latest_revision, origin, locked, created_at FROM plugins WHERE id = ?1",
            params![plan.manifest.id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)? as u64,
                    r.get::<_, i64>(1)? as u64,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(storage_err)?;

    let (next_revision, created_at_str, effective_origin, locked_flag) = match existing {
        None => {
            if let Some(exp) = plan.expected_revision
                && exp != 0
            {
                return Err(DomainError::revision_conflict(exp, 0));
            }
            (
                1u64,
                now_str.clone(),
                serde_json::to_string(&plan.origin).map_err(ser_err)?,
                0i64,
            )
        }
        Some((active_rev, latest_rev, stored_origin, locked, created_at)) => {
            let exp = plan.expected_revision.ok_or_else(|| {
                DomainError::new(
                    ErrorCode::RevisionConflict,
                    format!(
                        "updating existing plugin `{}` requires explicit expected_revision (current: {active_rev})",
                        plan.manifest.id
                    ),
                )
            })?;
            if exp != active_rev {
                return Err(DomainError::revision_conflict(exp, active_rev));
            }
            if locked != 0 && plan.actor_client_id != "host_ui" {
                return Err(DomainError::new(
                    ErrorCode::PluginLocked,
                    format!(
                        "plugin `{}` is locked by user; unlock manually before modifying",
                        plan.manifest.id
                    ),
                ));
            }
            let parsed_origin: PluginOrigin =
                serde_json::from_str(&stored_origin).map_err(crate::storage_decode_error)?;
            if parsed_origin == PluginOrigin::Builtin && plan.actor_client_id != "host_ui" {
                return Err(DomainError::new(
                    ErrorCode::BuiltinProtected,
                    format!(
                        "builtin plugin `{}` cannot be modified via MCP",
                        plan.manifest.id
                    ),
                ));
            }
            (latest_rev + 1, created_at, stored_origin, locked)
        }
    };

    // 3. Write immutable snapshot with rollback guard
    let snapshot_path =
        write_immutable_snapshot(paths, &plan.manifest.id, next_revision, &canonical_json)?;
    let mut snapshot_guard = SnapshotRollbackGuard::new(snapshot_path.clone());
    let snapshot_str = snapshot_path.to_string_lossy().to_string();

    let kind_str = serde_json::to_string(&plan.manifest.kind).map_err(ser_err)?;
    let runtime_str = serde_json::to_string(&plan.manifest.runtime).map_err(ser_err)?;
    let status_str = serde_json::to_string(&plan.status).map_err(ser_err)?;
    let perms_str = serde_json::to_string(&plan.approved_permissions).map_err(ser_err)?;

    // Re-creation must not inherit a previous user's manual search priority
    // or charge automatic activations to a previous owner.
    let creating = matches!(
        plan.audit_action.as_str(),
        "ui_create_shortcut" | "create_plugin"
    );
    tx.execute(
        "INSERT INTO plugins (
            id, name, kind, runtime, origin, status, locked,
            active_revision, latest_revision, content_hash,
            approved_permissions_json, created_by_client, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(id) DO UPDATE SET
            origin = CASE WHEN ?15 AND plugins.status = ?16 THEN ?17 ELSE plugins.origin END,
            created_by_client = CASE WHEN ?15 AND plugins.status = ?16 THEN excluded.created_by_client ELSE plugins.created_by_client END,
            name = excluded.name,
            kind = excluded.kind,
            runtime = excluded.runtime,
            status = excluded.status,
            active_revision = excluded.active_revision,
            latest_revision = excluded.latest_revision,
            content_hash = excluded.content_hash,
            approved_permissions_json = excluded.approved_permissions_json,
            updated_at = excluded.updated_at",
        params![
            plan.manifest.id,
            plan.manifest.name,
            kind_str,
            runtime_str,
            effective_origin,
            status_str,
            locked_flag,
            next_revision as i64,
            next_revision as i64,
            content_hash,
            perms_str,
            plan.actor_client_id,
            created_at_str,
            now_str,
            creating,
            serde_json::to_string(&PluginStatus::Deleted).map_err(ser_err)?,
            serde_json::to_string(&plan.origin).map_err(ser_err)?,
        ],
    )
    .map_err(storage_err)?;

    tx.execute(
        "INSERT INTO plugin_revisions (plugin_id, revision, content_hash, snapshot_path, manifest_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            plan.manifest.id,
            next_revision as i64,
            content_hash,
            snapshot_str,
            canonical_json,
            now_str,
        ],
    )
    .map_err(storage_err)?;

    // Draft commit must verify draft exists and is still active (affected rows == 1)
    if let Some(draft_id) = &plan.commit_draft_id {
        let draft_s = serde_json::to_string(&DraftStatus::Draft).map_err(ser_err)?;
        let committed_s = serde_json::to_string(&DraftStatus::Committed).map_err(ser_err)?;
        let affected = tx
            .execute(
                "UPDATE plugin_drafts
                 SET status = ?1, revoked_at = ?2, updated_at = ?2
                 WHERE draft_id = ?3 AND plugin_id = ?4 AND status = ?5 AND revoked_at IS NULL AND locked = 0 AND user_taken_over = 0",
                params![committed_s, now_str, draft_id, plan.manifest.id, draft_s],
            )
            .map_err(storage_err)?;
        if affected != 1 {
            return Err(DomainError::new(
                ErrorCode::DraftRevoked,
                format!("draft `{draft_id}` is no longer active or eligible to commit"),
            ));
        }
    }

    // Re-read authoritative PluginRecord from DB so `created_by_client` matches persisted truth
    let record = get_plugin(&tx, &plan.manifest.id)?
        .ok_or_else(|| crate::corrupt_record("activated plugin missing"))?;
    let record_json = serde_json::to_string(&record).map_err(ser_err)?;

    // Update operation & transition matching Pending approval atomically,
    // refusing activation if the approval or operation is already cancelled/rejected/expired.
    if let Some(op_id) = &plan.operation_id {
        let existing_approval: Option<(String, String, String)> = tx
            .query_row(
                "SELECT status, plugin_id, content_hash FROM approvals WHERE operation_id = ?1",
                params![op_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(storage_err)?;
        if let Some((app_st_s, app_pid, app_hash)) = existing_approval {
            let app_st: ApprovalStatus =
                serde_json::from_str(&app_st_s).map_err(crate::storage_decode_error)?;
            if app_st != ApprovalStatus::Pending
                || app_pid != plan.manifest.id
                || app_hash != content_hash
            {
                return Err(DomainError::new(
                    ErrorCode::RevisionConflict,
                    format!(
                        "approval `{op_id}` cannot be activated (status={app_st:?}, plugin/hash mismatch or already cancelled)"
                    ),
                ));
            }
            let pending_app_s = serde_json::to_string(&ApprovalStatus::Pending).map_err(ser_err)?;
            let approved_app_s =
                serde_json::to_string(&ApprovalStatus::Approved).map_err(ser_err)?;
            let updated_approvals = tx
                .execute(
                    "UPDATE approvals SET status = ?1, decided_at = ?2
                     WHERE operation_id = ?3 AND status = ?4 AND plugin_id = ?5 AND content_hash = ?6",
                    params![
                        approved_app_s,
                        now_str,
                        op_id,
                        pending_app_s,
                        plan.manifest.id,
                        content_hash,
                    ],
                )
                .map_err(storage_err)?;
            if updated_approvals != 1 {
                return Err(DomainError::new(
                    ErrorCode::RevisionConflict,
                    format!("approval `{op_id}` was modified concurrently"),
                ));
            }
        }

        let existing_op: Option<String> = tx
            .query_row(
                "SELECT status FROM operations WHERE operation_id = ?1",
                params![op_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_err)?;
        if let Some(op_st_s) = existing_op {
            let prev_op: OperationStatus =
                serde_json::from_str(&op_st_s).map_err(crate::storage_decode_error)?;
            if prev_op.is_terminal() {
                return Err(DomainError::new(
                    ErrorCode::RevisionConflict,
                    format!(
                        "operation `{op_id}` is already in terminal state `{prev_op:?}` and cannot be activated"
                    ),
                ));
            }
        }

        let ok_status = serde_json::to_string(&OperationStatus::Succeeded).map_err(ser_err)?;
        tx.execute(
            "INSERT INTO operations (operation_id, client_id, kind, status, summary, result_json, error_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?7)
             ON CONFLICT(operation_id) DO UPDATE SET
               status = excluded.status,
               summary = excluded.summary,
               result_json = excluded.result_json,
               updated_at = excluded.updated_at",
            params![
                op_id,
                plan.actor_client_id,
                plan.audit_action,
                ok_status,
                format!("activated {} rev {}", plan.manifest.id, next_revision),
                record_json,
                now_str,
            ],
        )
        .map_err(storage_err)?;
    }

    let detail_json = serde_json::json!({
        "revision": next_revision,
        "content_hash": content_hash,
        "status": plan.status,
    })
    .to_string();
    tx.execute(
        "INSERT INTO audit_logs (actor_client_id, action, target_id, detail_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            plan.actor_client_id,
            plan.audit_action,
            plan.manifest.id,
            detail_json,
            now_str,
        ],
    )
    .map_err(storage_err)?;

    if let (Some(idem_key), Some(req_hash)) = (&plan.idempotency_key, &plan.request_hash) {
        tx.execute(
            "INSERT INTO idempotency_records (client_id, idempotency_key, request_hash, response_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                plan.actor_client_id,
                idem_key,
                req_hash,
                record_json,
                now_str,
            ],
        )
        .map_err(storage_err)?;
    }

    tx.commit().map_err(storage_err)?;
    snapshot_guard.disarm();
    if let Some(op_id) = &plan.operation_id {
        let candidate = paths.candidate_file(op_id);
        if candidate.exists() {
            let _ = fs::remove_file(&candidate);
        }
    }
    Ok((record, None))
}

/// Loads the current record by ID, including disabled or deleted records.
pub fn get_plugin(conn: &Connection, plugin_id: &str) -> DomainResult<Option<PluginRecord>> {
    conn.query_row(
        "SELECT id, name, kind, runtime, origin, status, locked, active_revision,
                content_hash, approved_permissions_json, created_by_client, created_at, updated_at
         FROM plugins WHERE id = ?1",
        params![plugin_id],
        row_to_plugin_record,
    )
    .optional()
    .map_err(storage_err)
}

/// Lists records matching all supplied runtime, status and keyword filters.
/// Deleted records are excluded unless explicitly requested.
pub fn list_plugins(
    conn: &Connection,
    runtime: Option<PluginRuntime>,
    status: Option<PluginStatus>,
    keyword: Option<&str>,
) -> DomainResult<Vec<PluginRecord>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, name, kind, runtime, origin, status, locked, active_revision,
                    content_hash, approved_permissions_json, created_by_client, created_at, updated_at
             FROM plugins ORDER BY updated_at DESC",
        )
        .map_err(storage_err)?;
    let rows = stmt
        .query_map([], row_to_plugin_record)
        .map_err(storage_err)?;
    let kw_lower = keyword.map(|k| k.to_ascii_lowercase());
    let mut out = Vec::new();
    for r in rows {
        let rec = r.map_err(storage_err)?;
        if let Some(rt) = runtime
            && rec.runtime != rt
        {
            continue;
        }
        if let Some(st) = status {
            if rec.status != st {
                continue;
            }
        } else if rec.status == PluginStatus::Deleted {
            continue;
        }
        if let Some(kw) = &kw_lower
            && !rec.id.to_ascii_lowercase().contains(kw)
            && !rec.name.to_ascii_lowercase().contains(kw)
        {
            continue;
        }
        out.push(rec);
    }
    Ok(out)
}

/// Looks up a single stored revision, even when it is no longer active.
pub fn get_plugin_revision(
    conn: &Connection,
    plugin_id: &str,
    revision: u64,
) -> DomainResult<Option<PluginRevisionRecord>> {
    conn.query_row(
        "SELECT plugin_id, revision, content_hash, snapshot_path, manifest_json, created_at
         FROM plugin_revisions WHERE plugin_id = ?1 AND revision = ?2",
        params![plugin_id, revision as i64],
        |r| {
            let manifest_json: String = r.get(4)?;
            let manifest: PluginManifest =
                serde_json::from_str(&manifest_json).map_err(|e| decode_sql_err(4, e))?;
            let created_str: String = r.get(5)?;
            let created_at = parse_ts_strict(&created_str).map_err(|e| decode_sql_err(5, e))?;
            Ok(PluginRevisionRecord {
                plugin_id: r.get(0)?,
                revision: r.get::<_, i64>(1)? as u64,
                content_hash: r.get(2)?,
                snapshot_path: r.get(3)?,
                manifest,
                created_at,
            })
        },
    )
    .optional()
    .map_err(storage_err)
}

/// Advances the revision on status changes so concurrent writers detect a stale update.
pub fn update_plugin_status_cas(
    conn: &mut Connection,
    plugin_id: &str,
    expected_revision: u64,
    new_status: PluginStatus,
    actor_client_id: &str,
    audit_action: &str,
    idempotency: Option<(&str, &str)>,
) -> DomainResult<PluginRecord> {
    let now = Utc::now();
    let now_str = now.to_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;

    if let Some((key, hash)) = idempotency
        && let IdempotencyLookup::Matched(cached) =
            check_idempotency_tx(&tx, actor_client_id, key, hash)?
    {
        return serde_json::from_str(&cached).map_err(crate::storage_decode_error);
    }
    let current = get_plugin(&tx, plugin_id)?.ok_or_else(|| {
        DomainError::new(
            ErrorCode::NotFound,
            format!("plugin `{plugin_id}` not found"),
        )
    })?;
    if current.active_revision != expected_revision {
        return Err(DomainError::revision_conflict(
            expected_revision,
            current.active_revision,
        ));
    }
    if current.locked && actor_client_id != "host_ui" {
        return Err(DomainError::new(
            ErrorCode::PluginLocked,
            format!("plugin `{plugin_id}` is locked"),
        ));
    }
    if current.origin == PluginOrigin::Builtin && actor_client_id != "host_ui" {
        return Err(DomainError::new(
            ErrorCode::BuiltinProtected,
            format!("builtin plugin `{plugin_id}` cannot be modified"),
        ));
    }

    let latest_rev: i64 = tx
        .query_row(
            "SELECT latest_revision FROM plugins WHERE id = ?1",
            params![plugin_id],
            |r| r.get(0),
        )
        .map_err(storage_err)?;
    let next_rev = latest_rev
        .checked_add(1)
        .ok_or_else(|| crate::corrupt_record("revision overflow"))?;

    // A status change reuses the immutable snapshot. Legacy IDs (e.g. Windows
    // device names) and paths are data only, never interpreted as filenames.
    let previous = get_plugin_revision(&tx, plugin_id, current.active_revision)?
        .ok_or_else(|| crate::corrupt_record("missing current plugin revision"))?;
    let (canonical, hash) = canonical_manifest_json_and_hash(&previous.manifest)?;
    if previous.plugin_id != plugin_id
        || previous.manifest.id != plugin_id
        || previous.revision != expected_revision
        || hash != previous.content_hash
        || hash != current.content_hash
    {
        return Err(crate::corrupt_record(
            "inconsistent current plugin revision",
        ));
    }
    tx.execute(
        "INSERT INTO plugin_revisions (plugin_id, revision, content_hash, snapshot_path, manifest_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![plugin_id, next_rev, hash, previous.snapshot_path, canonical, now_str],
    ).map_err(storage_err)?;

    let status_str = serde_json::to_string(&new_status).map_err(ser_err)?;
    tx.execute(
        "UPDATE plugins SET status = ?1, active_revision = ?2, latest_revision = ?2, updated_at = ?3 WHERE id = ?4",
        params![status_str, next_rev, now_str, plugin_id],
    )
    .map_err(storage_err)?;

    let detail = serde_json::json!({ "new_status": new_status, "revision": next_rev }).to_string();
    tx.execute(
        "INSERT INTO audit_logs (actor_client_id, action, target_id, detail_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![actor_client_id, audit_action, plugin_id, detail, now_str],
    )
    .map_err(storage_err)?;

    let updated = get_plugin(&tx, plugin_id)?
        .ok_or_else(|| crate::corrupt_record("plugin missing during status update"))?;
    if let Some((key, hash)) = idempotency {
        tx.execute(
            "INSERT INTO idempotency_records (client_id, idempotency_key, request_hash, response_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![actor_client_id, key, hash, serde_json::to_string(&updated).map_err(ser_err)?, now_str],
        ).map_err(storage_err)?;
    }
    tx.commit().map_err(storage_err)?;
    Ok(updated)
}

/// Sets the user lock against client edits and returns the persisted record.
pub fn set_plugin_locked(
    conn: &mut Connection,
    plugin_id: &str,
    locked: bool,
) -> DomainResult<PluginRecord> {
    let now_str = Utc::now().to_rfc3339();
    let changed = conn
        .execute(
            "UPDATE plugins SET locked = ?1, updated_at = ?2 WHERE id = ?3",
            params![if locked { 1 } else { 0 }, now_str, plugin_id],
        )
        .map_err(storage_err)?;
    if changed == 0 {
        return Err(DomainError::new(
            ErrorCode::NotFound,
            format!("plugin `{plugin_id}` not found"),
        ));
    }
    get_plugin(conn, plugin_id)?.ok_or_else(|| DomainError::new(ErrorCode::NotFound, "not found"))
}

/// CAS-aware draft save preventing stale overwrites or resurrection of revoked/committed drafts.
pub fn save_draft(conn: &Connection, draft: &DraftRecord) -> DomainResult<()> {
    let status_str = serde_json::to_string(&draft.status).map_err(ser_err)?;
    let origin_str = serde_json::to_string(&draft.origin).map_err(ser_err)?;

    let existing: Option<(i64, String, Option<String>)> = conn
        .query_row(
            "SELECT draft_revision, status, revoked_at FROM plugin_drafts WHERE draft_id = ?1",
            params![draft.draft_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(storage_err)?;

    if let Some((cur_rev, cur_status_s, cur_revoked)) = existing {
        let cur_status: DraftStatus =
            serde_json::from_str(&cur_status_s).map_err(crate::storage_decode_error)?;
        if cur_status == DraftStatus::Committed && draft.status != DraftStatus::Committed {
            return Err(DomainError::new(
                ErrorCode::DraftRevoked,
                format!("committed draft `{}` cannot be resurrected", draft.draft_id),
            ));
        }
        if cur_revoked.is_some() && draft.revoked_at.is_none() {
            return Err(DomainError::new(
                ErrorCode::DraftRevoked,
                format!("revoked draft `{}` cannot be un-revoked", draft.draft_id),
            ));
        }
        if (draft.draft_revision as i64) < cur_rev {
            return Err(DomainError::revision_conflict(
                draft.draft_revision,
                cur_rev as u64,
            ));
        }
    }

    conn.execute(
        "INSERT INTO plugin_drafts (
            draft_id, plugin_id, status, origin, locked, base_revision, draft_revision,
            client_id, content_hash, manifest_json, user_taken_over, expires_at, revoked_at,
            created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
         ON CONFLICT(draft_id) DO UPDATE SET
            status = excluded.status,
            locked = excluded.locked,
            draft_revision = excluded.draft_revision,
            content_hash = excluded.content_hash,
            manifest_json = excluded.manifest_json,
            user_taken_over = excluded.user_taken_over,
            expires_at = excluded.expires_at,
            revoked_at = excluded.revoked_at,
            updated_at = excluded.updated_at",
        params![
            draft.draft_id,
            draft.plugin_id,
            status_str,
            origin_str,
            if draft.locked { 1 } else { 0 },
            draft.base_revision.map(|v| v as i64),
            draft.draft_revision as i64,
            draft.client_id,
            draft.content_hash,
            draft.manifest_json,
            if draft.user_taken_over { 1 } else { 0 },
            draft.expires_at.to_rfc3339(),
            draft.revoked_at.map(|d| d.to_rfc3339()),
            draft.created_at.to_rfc3339(),
            draft.updated_at.to_rfc3339(),
        ],
    )
    .map_err(storage_err)?;
    Ok(())
}

/// Fetches a draft by ID. Callers must check its state before editing.
pub fn get_draft(conn: &Connection, draft_id: &str) -> DomainResult<Option<DraftRecord>> {
    conn.query_row(
        "SELECT draft_id, plugin_id, status, origin, locked, base_revision, draft_revision,
                client_id, content_hash, manifest_json, user_taken_over, expires_at, revoked_at,
                created_at, updated_at
         FROM plugin_drafts WHERE draft_id = ?1",
        params![draft_id],
        |r| {
            let status_s: String = r.get(2)?;
            let origin_s: String = r.get(3)?;
            let expires_s: String = r.get(11)?;
            let revoked_s: Option<String> = r.get(12)?;
            let created_s: String = r.get(13)?;
            let updated_s: String = r.get(14)?;
            Ok(DraftRecord {
                draft_id: r.get(0)?,
                plugin_id: r.get(1)?,
                status: serde_json::from_str(&status_s).map_err(|e| decode_sql_err(2, e))?,
                origin: serde_json::from_str(&origin_s).map_err(|e| decode_sql_err(3, e))?,
                locked: r.get::<_, i64>(4)? != 0,
                base_revision: r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
                draft_revision: r.get::<_, i64>(6)? as u64,
                client_id: r.get(7)?,
                content_hash: r.get(8)?,
                manifest_json: r.get(9)?,
                user_taken_over: r.get::<_, i64>(10)? != 0,
                expires_at: parse_ts_strict(&expires_s).map_err(|e| decode_sql_err(11, e))?,
                revoked_at: revoked_s
                    .as_deref()
                    .map(parse_ts_strict)
                    .transpose()
                    .map_err(|e| decode_sql_err(12, e))?,
                created_at: parse_ts_strict(&created_s).map_err(|e| decode_sql_err(13, e))?,
                updated_at: parse_ts_strict(&updated_s).map_err(|e| decode_sql_err(14, e))?,
            })
        },
    )
    .optional()
    .map_err(storage_err)
}

/// Prevents overwriting terminal approvals (Approved/Rejected/Expired/Cancelled).
pub fn save_approval_and_operation(
    conn: &mut Connection,
    approval: &ApprovalRecord,
    operation: &OperationRecord,
) -> DomainResult<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;

    let existing_status: Option<(String, String)> = tx
        .query_row(
            "SELECT status, content_hash FROM approvals WHERE operation_id = ?1",
            params![approval.operation_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(storage_err)?;
    if let Some((st_s, existing_hash)) = existing_status {
        let st: ApprovalStatus =
            serde_json::from_str(&st_s).map_err(crate::storage_decode_error)?;
        if st != ApprovalStatus::Pending
            && (st != approval.status || existing_hash != approval.content_hash)
        {
            return Err(DomainError::new(
                ErrorCode::RevisionConflict,
                format!(
                    "approval `{}` is already in terminal state `{st:?}` and cannot be overwritten",
                    approval.operation_id
                ),
            ));
        }
    }

    let action_s = serde_json::to_string(&approval.action).map_err(ser_err)?;
    let perms_s = serde_json::to_string(&approval.requested_permissions).map_err(ser_err)?;
    let app_status_s = serde_json::to_string(&approval.status).map_err(ser_err)?;
    tx.execute(
        "INSERT INTO approvals (
            operation_id, plugin_id, client_id, action, action_summary,
            base_revision, target_revision, candidate_snapshot_path, content_hash,
            requested_permissions_json, diff_summary, status, expires_at, created_at, decided_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
         ON CONFLICT(operation_id) DO UPDATE SET
            status = excluded.status,
            decided_at = excluded.decided_at",
        params![
            approval.operation_id,
            approval.plugin_id,
            approval.client_id,
            action_s,
            approval.action_summary,
            approval.base_revision.map(|v| v as i64),
            approval.target_revision as i64,
            approval.candidate_snapshot_path,
            approval.content_hash,
            perms_s,
            approval.diff_summary,
            app_status_s,
            approval.expires_at.to_rfc3339(),
            approval.created_at.to_rfc3339(),
            approval.decided_at.map(|d| d.to_rfc3339()),
        ],
    )
    .map_err(storage_err)?;

    let op_status_s = serde_json::to_string(&operation.status).map_err(ser_err)?;
    let err_s = operation
        .error
        .as_ref()
        .map(|e| serde_json::to_string(e).map_err(ser_err))
        .transpose()?;
    tx.execute(
        "INSERT INTO operations (operation_id, client_id, kind, status, summary, result_json, error_json, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(operation_id) DO UPDATE SET
            status = excluded.status,
            summary = excluded.summary,
            result_json = excluded.result_json,
            error_json = excluded.error_json,
            updated_at = excluded.updated_at",
        params![
            operation.operation_id,
            operation.client_id,
            operation.kind,
            op_status_s,
            operation.summary,
            operation.result_json,
            err_s,
            operation.created_at.to_rfc3339(),
            operation.updated_at.to_rfc3339(),
        ],
    )
    .map_err(storage_err)?;
    tx.commit().map_err(storage_err)?;
    Ok(())
}

/// Looks up the approval associated with an operation ID, including past decisions.
pub fn get_approval(conn: &Connection, operation_id: &str) -> DomainResult<Option<ApprovalRecord>> {
    conn.query_row(
        "SELECT operation_id, plugin_id, client_id, action, action_summary,
                base_revision, target_revision, candidate_snapshot_path, content_hash,
                requested_permissions_json, diff_summary, status, expires_at, created_at, decided_at
         FROM approvals WHERE operation_id = ?1",
        params![operation_id],
        row_to_approval,
    )
    .optional()
    .map_err(storage_err)
}

pub(crate) fn url_run_approved(
    conn: &Connection,
    client: &str,
    record: &PluginRecord,
) -> DomainResult<bool> {
    let action = serde_json::to_string(&dotools_protocol::ApprovalAction::AuthorizeUrlRun)
        .map_err(ser_err)?;
    let approved = serde_json::to_string(&ApprovalStatus::Approved).map_err(ser_err)?;
    conn.query_row("SELECT EXISTS(SELECT 1 FROM approvals WHERE client_id=?1 AND plugin_id=?2
         AND base_revision=?3 AND content_hash=?4 AND action=?5 AND status=?6 AND decided_at IS NOT NULL)",
        params![client, record.id, record.active_revision as i64,record.content_hash,action,approved], |row|row.get(0))
        .map_err(storage_err)
}

/// Lists undecided approvals newest first. Expiration runs separately.
pub fn list_pending_approvals(conn: &Connection) -> DomainResult<Vec<ApprovalRecord>> {
    let pending_s = serde_json::to_string(&ApprovalStatus::Pending).map_err(ser_err)?;
    let mut stmt = conn
        .prepare(
            "SELECT operation_id, plugin_id, client_id, action, action_summary,
                    base_revision, target_revision, candidate_snapshot_path, content_hash,
                    requested_permissions_json, diff_summary, status, expires_at, created_at, decided_at
             FROM approvals WHERE status = ?1 ORDER BY created_at DESC",
        )
        .map_err(storage_err)?;
    let rows = stmt
        .query_map(params![pending_s], row_to_approval)
        .map_err(storage_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
}

/// Safely cleans up orphan `rev_<n>` snapshot directories on startup.
/// Uses `(plugin_id, revision)` from SQLite rather than stored absolute paths so relocating
/// `data_root` never deletes referenced snapshots.
pub fn cleanup_orphan_snapshots(conn: &Connection, paths: &DataPaths) -> DomainResult<usize> {
    let mut referenced: HashSet<(String, u64)> = HashSet::new();
    let mut stmt = conn
        .prepare("SELECT plugin_id, revision FROM plugin_revisions")
        .map_err(storage_err)?;
    for row in stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .map_err(storage_err)?
    {
        let (pid, rev) = row.map_err(storage_err)?;
        if rev >= 0 {
            referenced.insert((pid, rev as u64));
        }
    }

    let mut removed = 0usize;
    let Ok(plugin_dirs) = fs::read_dir(&paths.revisions_dir) else {
        return Ok(0);
    };
    for p_entry in plugin_dirs.flatten() {
        let p_path = p_entry.path();
        if fs::symlink_metadata(&p_path)
            .map(|m| m.file_type().is_symlink() || !m.is_dir())
            .unwrap_or(true)
        {
            continue;
        }
        let Some(plugin_dir_name) = p_path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if validate_safe_plugin_id(plugin_dir_name).is_err() {
            continue;
        }
        let Ok(rev_dirs) = fs::read_dir(&p_path) else {
            continue;
        };
        for r_entry in rev_dirs.flatten() {
            let r_path = r_entry.path();
            if fs::symlink_metadata(&r_path)
                .map(|m| m.file_type().is_symlink() || !m.is_dir())
                .unwrap_or(true)
            {
                continue;
            }
            let Some(rev_name) = r_path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(rev_num) = rev_name
                .strip_prefix("rev_")
                .filter(|digits| !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
                .and_then(|digits| digits.parse::<u64>().ok())
            else {
                continue;
            };
            if !referenced.contains(&(plugin_dir_name.to_string(), rev_num)) {
                if let Err(error) = fs::remove_dir_all(&r_path) {
                    tracing::warn!(revision = rev_num, %error, "orphan snapshot cleanup deferred until next startup");
                    continue;
                }
                removed += 1;
            }
        }
    }
    Ok(removed)
}

fn row_to_plugin_record(r: &rusqlite::Row<'_>) -> rusqlite::Result<PluginRecord> {
    let kind_s: String = r.get(2)?;
    let runtime_s: String = r.get(3)?;
    let origin_s: String = r.get(4)?;
    let status_s: String = r.get(5)?;
    let perms_s: String = r.get(9)?;
    let created_s: String = r.get(11)?;
    let updated_s: String = r.get(12)?;
    Ok(PluginRecord {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: serde_json::from_str::<PluginKind>(&kind_s).map_err(|e| decode_sql_err(2, e))?,
        runtime: serde_json::from_str::<PluginRuntime>(&runtime_s)
            .map_err(|e| decode_sql_err(3, e))?,
        origin: serde_json::from_str::<PluginOrigin>(&origin_s)
            .map_err(|e| decode_sql_err(4, e))?,
        status: serde_json::from_str::<PluginStatus>(&status_s)
            .map_err(|e| decode_sql_err(5, e))?,
        locked: r.get::<_, i64>(6)? != 0,
        active_revision: r.get::<_, i64>(7)? as u64,
        content_hash: r.get(8)?,
        approved_permissions: serde_json::from_str(&perms_s).map_err(|e| decode_sql_err(9, e))?,
        created_by_client: r.get(10)?,
        created_at: parse_ts_strict(&created_s).map_err(|e| decode_sql_err(11, e))?,
        updated_at: parse_ts_strict(&updated_s).map_err(|e| decode_sql_err(12, e))?,
    })
}

fn row_to_approval(r: &rusqlite::Row<'_>) -> rusqlite::Result<ApprovalRecord> {
    let action_s: String = r.get(3)?;
    let perms_s: String = r.get(9)?;
    let status_s: String = r.get(11)?;
    let exp_s: String = r.get(12)?;
    let created_s: String = r.get(13)?;
    let decided_s: Option<String> = r.get(14)?;
    Ok(ApprovalRecord {
        operation_id: r.get(0)?,
        plugin_id: r.get(1)?,
        client_id: r.get(2)?,
        action: serde_json::from_str::<ApprovalAction>(&action_s)
            .map_err(|e| decode_sql_err(3, e))?,
        action_summary: r.get(4)?,
        base_revision: r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
        target_revision: r.get::<_, i64>(6)? as u64,
        candidate_snapshot_path: r.get(7)?,
        content_hash: r.get(8)?,
        requested_permissions: serde_json::from_str(&perms_s).map_err(|e| decode_sql_err(9, e))?,
        diff_summary: r.get(10)?,
        status: serde_json::from_str::<ApprovalStatus>(&status_s)
            .map_err(|e| decode_sql_err(11, e))?,
        expires_at: parse_ts_strict(&exp_s).map_err(|e| decode_sql_err(12, e))?,
        created_at: parse_ts_strict(&created_s).map_err(|e| decode_sql_err(13, e))?,
        decided_at: decided_s
            .as_deref()
            .map(parse_ts_strict)
            .transpose()
            .map_err(|e| decode_sql_err(14, e))?,
    })
}

pub(crate) fn parse_ts_strict(s: &str) -> Result<DateTime<Utc>, chrono::ParseError> {
    DateTime::parse_from_rfc3339(s).map(|dt| dt.with_timezone(&Utc))
}

pub(crate) fn decode_sql_err(
    col: usize,
    e: impl std::error::Error + Send + Sync + 'static,
) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(col, rusqlite::types::Type::Text, Box::new(e))
}

pub(crate) fn storage_err(e: rusqlite::Error) -> DomainError {
    crate::storage_error::sqlite("SQLite operation", e)
}

pub(crate) fn ser_err(e: serde_json::Error) -> DomainError {
    DomainError::new(ErrorCode::Internal, format!("serialization error: {e}"))
}
