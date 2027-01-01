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
    pub manifest: PluginManifest,
    pub origin: PluginOrigin,
    pub status: PluginStatus,
    pub approved_permissions: Vec<Permission>,
    pub expected_revision: Option<u64>,
    pub actor_client_id: String,
    pub idempotency_key: Option<String>,
    pub request_hash: Option<String>,
    pub operation_id: Option<String>,
    pub audit_action: String,
    /// When set, marks this draft as Committed atomically inside the same transaction.
    pub commit_draft_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct IdempotencyRecord {
    pub client_id: String,
    pub idempotency_key: String,
    pub request_hash: String,
    pub response_json: String,
}

#[derive(Debug, Clone)]
pub enum IdempotencyLookup {
    NotFound,
    Matched(String),
}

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

/// Writes an immutable revision snapshot file without ever overwriting an existing file.
pub fn write_immutable_snapshot(
    paths: &DataPaths,
    plugin_id: &str,
    revision: u64,
    canonical_json: &str,
) -> DomainResult<PathBuf> {
    let target = paths.revision_file(plugin_id, revision);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("failed creating revision dir `{}`: {e}", parent.display()),
            )
        })?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!(
                    "failed creating immutable snapshot `{}` (overwrite forbidden): {e}",
                    target.display()
                ),
            )
        })?;
    file.write_all(canonical_json.as_bytes()).map_err(|e| {
        DomainError::new(
            ErrorCode::StorageError,
            format!("failed writing immutable snapshot: {e}"),
        )
    })?;
    file.sync_all().map_err(|e| {
        DomainError::new(
            ErrorCode::StorageError,
            format!("failed fsyncing immutable snapshot: {e}"),
        )
    })?;
    Ok(target)
}

/// Atomically writes immutable snapshot + activates revision in SQLite IMMEDIATE transaction
/// with CAS (`expected_revision`), audit log, operation update, and idempotency record.
pub fn activate_plugin(
    conn: &mut Connection,
    paths: &DataPaths,
    plan: &ActivationPlan,
) -> DomainResult<(PluginRecord, Option<String>)> {
    let (canonical_json, content_hash) = canonical_manifest_json_and_hash(&plan.manifest)?;
    // Verify canonical output still passes strict validation before touching disk/DB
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
        let cached: PluginRecord = serde_json::from_str(&cached_json).map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("corrupted cached idempotency record: {e}"),
            )
        })?;
        return Ok((cached, Some(cached_json)));
    }

    // 2. CAS check on existing plugin record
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
            if let Some(exp) = plan.expected_revision
                && exp != active_rev
            {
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
                serde_json::from_str(&stored_origin).map_err(ser_err)?;
            if parsed_origin == PluginOrigin::Builtin && plan.actor_client_id != "host_ui" {
                return Err(DomainError::new(
                    ErrorCode::BuiltinProtected,
                    format!(
                        "builtin plugin `{}` cannot be modified via MCP",
                        plan.manifest.id
                    ),
                ));
            }
            // Monotonic revision increment even for rollbacks
            (latest_rev + 1, created_at, stored_origin, locked)
        }
    };

    // 3. Write immutable snapshot file before DB commit
    let snapshot_path =
        write_immutable_snapshot(paths, &plan.manifest.id, next_revision, &canonical_json)?;
    let snapshot_str = snapshot_path.to_string_lossy().to_string();

    let kind_str = serde_json::to_string(&plan.manifest.kind).map_err(ser_err)?;
    let runtime_str = serde_json::to_string(&plan.manifest.runtime).map_err(ser_err)?;
    let status_str = serde_json::to_string(&plan.status).map_err(ser_err)?;
    let perms_str = serde_json::to_string(&plan.approved_permissions).map_err(ser_err)?;

    tx.execute(
        "INSERT INTO plugins (
            id, name, kind, runtime, origin, status, locked,
            active_revision, latest_revision, content_hash,
            approved_permissions_json, created_by_client, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(id) DO UPDATE SET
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

    if let Some(draft_id) = &plan.commit_draft_id {
        let committed_str = serde_json::to_string(&DraftStatus::Committed).map_err(ser_err)?;
        tx.execute(
            "UPDATE plugin_drafts SET status = ?1, revoked_at = ?2, updated_at = ?2 WHERE draft_id = ?3",
            params![committed_str, now_str, draft_id],
        )
        .map_err(storage_err)?;
    }

    let final_origin: PluginOrigin = serde_json::from_str(&effective_origin).map_err(ser_err)?;
    let created_at = DateTime::parse_from_rfc3339(&created_at_str)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or(now);

    let record = PluginRecord {
        id: plan.manifest.id.clone(),
        name: plan.manifest.name.clone(),
        kind: plan.manifest.kind,
        runtime: plan.manifest.runtime,
        origin: final_origin,
        status: plan.status,
        locked: locked_flag != 0,
        active_revision: next_revision,
        content_hash: content_hash.clone(),
        approved_permissions: plan.approved_permissions.clone(),
        created_by_client: Some(plan.actor_client_id.clone()),
        created_at,
        updated_at: now,
    };
    let record_json = serde_json::to_string(&record).map_err(ser_err)?;

    // Record operation if present
    if let Some(op_id) = &plan.operation_id {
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

    // Record audit log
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

    // Record idempotency entry inside the same transaction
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
    Ok((record, None))
}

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
            let manifest: PluginManifest = serde_json::from_str(&manifest_json).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    4,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
            let created_str: String = r.get(5)?;
            let created_at = DateTime::parse_from_rfc3339(&created_str)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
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

pub fn update_plugin_status_cas(
    conn: &mut Connection,
    plugin_id: &str,
    expected_revision: u64,
    new_status: PluginStatus,
    actor_client_id: &str,
    audit_action: &str,
) -> DomainResult<PluginRecord> {
    let now = Utc::now();
    let now_str = now.to_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;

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

    let status_str = serde_json::to_string(&new_status).map_err(ser_err)?;
    tx.execute(
        "UPDATE plugins SET status = ?1, updated_at = ?2 WHERE id = ?3",
        params![status_str, now_str, plugin_id],
    )
    .map_err(storage_err)?;

    let detail = serde_json::json!({ "new_status": new_status }).to_string();
    tx.execute(
        "INSERT INTO audit_logs (actor_client_id, action, target_id, detail_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![actor_client_id, audit_action, plugin_id, detail, now_str],
    )
    .map_err(storage_err)?;

    let updated = get_plugin(&tx, plugin_id)?.expect("plugin just updated");
    tx.commit().map_err(storage_err)?;
    Ok(updated)
}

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

pub fn save_draft(conn: &Connection, draft: &DraftRecord) -> DomainResult<()> {
    let status_str = serde_json::to_string(&draft.status).map_err(ser_err)?;
    let origin_str = serde_json::to_string(&draft.origin).map_err(ser_err)?;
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
                status: serde_json::from_str(&status_s).unwrap_or(DraftStatus::Revoked),
                origin: serde_json::from_str(&origin_s).unwrap_or(PluginOrigin::AiCreated),
                locked: r.get::<_, i64>(4)? != 0,
                base_revision: r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
                draft_revision: r.get::<_, i64>(6)? as u64,
                client_id: r.get(7)?,
                content_hash: r.get(8)?,
                manifest_json: r.get(9)?,
                user_taken_over: r.get::<_, i64>(10)? != 0,
                expires_at: parse_ts(&expires_s),
                revoked_at: revoked_s.as_deref().map(parse_ts),
                created_at: parse_ts(&created_s),
                updated_at: parse_ts(&updated_s),
            })
        },
    )
    .optional()
    .map_err(storage_err)
}

pub fn save_approval_and_operation(
    conn: &mut Connection,
    approval: &ApprovalRecord,
    operation: &OperationRecord,
) -> DomainResult<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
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

/// Cleans up orphan revision snapshot files on startup that are not referenced by SQLite.
pub fn cleanup_orphan_snapshots(conn: &Connection, paths: &DataPaths) -> DomainResult<usize> {
    let mut referenced = HashSet::new();
    let mut stmt = conn
        .prepare("SELECT snapshot_path FROM plugin_revisions")
        .map_err(storage_err)?;
    for p in stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(storage_err)?
    {
        referenced.insert(p.map_err(storage_err)?);
    }

    let mut removed = 0usize;
    let Ok(plugin_dirs) = fs::read_dir(&paths.revisions_dir) else {
        return Ok(0);
    };
    for p_entry in plugin_dirs.flatten() {
        let Ok(rev_dirs) = fs::read_dir(p_entry.path()) else {
            continue;
        };
        for r_entry in rev_dirs.flatten() {
            let file_path = r_entry.path().join("plugin.json");
            let key = file_path.to_string_lossy().to_string();
            if !referenced.contains(&key) {
                let _ = fs::remove_dir_all(r_entry.path());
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
        kind: serde_json::from_str(&kind_s).unwrap_or(PluginKind::Plugin),
        runtime: serde_json::from_str(&runtime_s).unwrap_or(PluginRuntime::Declarative),
        origin: serde_json::from_str(&origin_s).unwrap_or(PluginOrigin::UserManual),
        status: serde_json::from_str(&status_s).unwrap_or(PluginStatus::Disabled),
        locked: r.get::<_, i64>(6)? != 0,
        active_revision: r.get::<_, i64>(7)? as u64,
        content_hash: r.get(8)?,
        approved_permissions: serde_json::from_str(&perms_s).unwrap_or_default(),
        created_by_client: r.get(10)?,
        created_at: parse_ts(&created_s),
        updated_at: parse_ts(&updated_s),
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
        action: serde_json::from_str(&action_s).unwrap_or(ApprovalAction::UpdatePlugin),
        action_summary: r.get(4)?,
        base_revision: r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
        target_revision: r.get::<_, i64>(6)? as u64,
        candidate_snapshot_path: r.get(7)?,
        content_hash: r.get(8)?,
        requested_permissions: serde_json::from_str(&perms_s).unwrap_or_default(),
        diff_summary: r.get(10)?,
        status: serde_json::from_str(&status_s).unwrap_or(ApprovalStatus::Pending),
        expires_at: parse_ts(&exp_s),
        created_at: parse_ts(&created_s),
        decided_at: decided_s.as_deref().map(parse_ts),
    })
}

pub(crate) fn parse_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

pub(crate) fn storage_err(e: rusqlite::Error) -> DomainError {
    DomainError::new(ErrorCode::StorageError, format!("sqlite error: {e}"))
}

pub(crate) fn ser_err(e: serde_json::Error) -> DomainError {
    DomainError::new(ErrorCode::Internal, format!("serialization error: {e}"))
}
