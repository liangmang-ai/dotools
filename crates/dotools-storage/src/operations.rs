use crate::plugins::{decode_sql_err, parse_ts_strict, ser_err, storage_err};
use chrono::{DateTime, Utc};
use dotools_protocol::{
    ApprovalStatus, ClientPrivacyGrants, DomainError, DomainResult, ErrorCode, OperationRecord,
    OperationStatus,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

/// Upserts an operation record while preventing accidental overwrite of terminal states.
pub fn upsert_operation(conn: &Connection, op: &OperationRecord) -> DomainResult<()> {
    let existing: Option<String> = conn
        .query_row(
            "SELECT status FROM operations WHERE operation_id = ?1",
            params![op.operation_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(storage_err)?;
    if let Some(st_s) = existing {
        let prev: OperationStatus =
            serde_json::from_str(&st_s).map_err(crate::storage_decode_error)?;
        if prev.is_terminal() && prev != op.status {
            return Err(DomainError::new(
                ErrorCode::RevisionConflict,
                format!(
                    "operation `{}` is already in terminal state `{prev:?}`",
                    op.operation_id
                ),
            ));
        }
    }

    let status_s = serde_json::to_string(&op.status).map_err(ser_err)?;
    let err_s = op
        .error
        .as_ref()
        .map(|e| serde_json::to_string(e).map_err(ser_err))
        .transpose()?;
    conn.execute(
        "INSERT INTO operations (operation_id, client_id, kind, status, summary, result_json, error_json, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(operation_id) DO UPDATE SET
            status = excluded.status,
            summary = excluded.summary,
            result_json = excluded.result_json,
            error_json = excluded.error_json,
            updated_at = excluded.updated_at",
        params![
            op.operation_id,
            op.client_id,
            op.kind,
            status_s,
            op.summary,
            op.result_json,
            err_s,
            op.created_at.to_rfc3339(),
            op.updated_at.to_rfc3339(),
        ],
    )
    .map_err(storage_err)?;
    Ok(())
}

/// Records cancellation for an operation belonging to the requesting client.
pub fn cancel_operation(
    conn: &mut Connection,
    operation_id: &str,
    actor_client_id: &str,
) -> DomainResult<OperationRecord> {
    let now = Utc::now();
    let now_s = now.to_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;

    let op = get_operation(&tx, operation_id)?.ok_or_else(|| {
        DomainError::new(
            ErrorCode::NotFound,
            format!("operation `{operation_id}` not found"),
        )
    })?;
    if op.client_id != actor_client_id && actor_client_id != "host_ui" {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "cannot cancel another client's operation",
        ));
    }
    if op.status.is_terminal() && op.status != OperationStatus::Cancelled {
        return Err(DomainError::new(
            ErrorCode::RevisionConflict,
            format!(
                "operation `{operation_id}` is already in terminal state `{:?}`",
                op.status
            ),
        ));
    }

    let requested = match op.status {
        OperationStatus::Running | OperationStatus::Cancelling => OperationStatus::Cancelling,
        _ => OperationStatus::Cancelled,
    };
    let cancelled_op_s = serde_json::to_string(&requested).map_err(ser_err)?;
    tx.execute(
        "UPDATE operations SET status = ?1, updated_at = ?2 WHERE operation_id = ?3",
        params![cancelled_op_s, now_s, operation_id],
    )
    .map_err(storage_err)?;

    let updated = get_operation(&tx, operation_id)?
        .ok_or_else(|| crate::corrupt_record("cancelled operation missing"))?;
    tx.commit().map_err(storage_err)?;
    Ok(updated)
}

/// The host cannot infer the result of an interrupted action, even after a cancel request.
pub fn recover_interrupted_operations(conn: &mut Connection) -> DomainResult<usize> {
    let cancelling_s = serde_json::to_string(&OperationStatus::Cancelling).map_err(ser_err)?;
    let running_s = serde_json::to_string(&OperationStatus::Running).map_err(ser_err)?;
    let unknown_s = serde_json::to_string(&OperationStatus::OutcomeUnknown).map_err(ser_err)?;
    let now_s = Utc::now().to_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    // Requests awaiting a decision in older releases must never be executed
    // implicitly. Keep terminal decisions and in-progress execution history.
    tx.execute(
        "UPDATE approvals SET status = ?1, decided_at = ?2 WHERE status = ?3",
        params![
            serde_json::to_string(&ApprovalStatus::Cancelled).map_err(ser_err)?,
            now_s,
            serde_json::to_string(&ApprovalStatus::Pending).map_err(ser_err)?
        ],
    )
    .map_err(storage_err)?;
    let cancelled = tx.execute(
        "UPDATE operations SET status = ?1, updated_at = ?2, summary = 'Legacy request cancelled on upgrade' WHERE status = ?3",
        params![serde_json::to_string(&OperationStatus::Cancelled).map_err(ser_err)?, now_s, serde_json::to_string(&OperationStatus::PendingApproval).map_err(ser_err)?],
    ).map_err(storage_err)?;
    let changed = tx
        .execute(
            "UPDATE operations SET status = ?1, summary = summary || ' (host restarted before completion)', updated_at = ?2
             WHERE status IN (?3, ?4)",
            params![unknown_s, now_s, running_s, cancelling_s],
        )
        .map_err(storage_err)?;
    tx.commit().map_err(storage_err)?;
    Ok(changed + cancelled)
}

/// Retrieves a single operation by ID. Clients must be authorized by the caller.
pub fn get_operation(
    conn: &Connection,
    operation_id: &str,
) -> DomainResult<Option<OperationRecord>> {
    conn.query_row(
        "SELECT operation_id, client_id, kind, status, summary, result_json, error_json, created_at, updated_at
         FROM operations WHERE operation_id = ?1",
        params![operation_id],
        row_to_operation,
    )
    .optional()
    .map_err(storage_err)
}

/// Lists running and cancelling operations, optionally limited to one client.
pub fn list_pending_operations_for_client(
    conn: &Connection,
    client_id: Option<&str>,
) -> DomainResult<Vec<OperationRecord>> {
    let cancelling_s = serde_json::to_string(&OperationStatus::Cancelling).map_err(ser_err)?;
    let running_s = serde_json::to_string(&OperationStatus::Running).map_err(ser_err)?;
    let mut out = Vec::new();
    if let Some(cid) = client_id {
        let mut stmt = conn
            .prepare(
                "SELECT operation_id, client_id, kind, status, summary, result_json, error_json, created_at, updated_at
                 FROM operations WHERE client_id = ?1 AND status IN (?2, ?3) ORDER BY updated_at DESC",
            )
            .map_err(storage_err)?;
        for r in stmt
            .query_map(params![cid, running_s, cancelling_s], row_to_operation)
            .map_err(storage_err)?
        {
            out.push(r.map_err(storage_err)?);
        }
    } else {
        let mut stmt = conn
            .prepare(
                "SELECT operation_id, client_id, kind, status, summary, result_json, error_json, created_at, updated_at
                 FROM operations WHERE status IN (?1, ?2) ORDER BY updated_at DESC",
            )
            .map_err(storage_err)?;
        for r in stmt
            .query_map(params![running_s, cancelling_s], row_to_operation)
            .map_err(storage_err)?
        {
            out.push(r.map_err(storage_err)?);
        }
    }
    Ok(out)
}

/// Inserts conservative default grants with `ON CONFLICT DO NOTHING` to avoid clobbering concurrent updates.
pub fn get_or_create_client_grants(
    conn: &Connection,
    client_id: &str,
) -> DomainResult<ClientPrivacyGrants> {
    let now_str = Utc::now().to_rfc3339();
    let default_grants = ClientPrivacyGrants::conservative_default(client_id);
    let default_json = serde_json::to_string(&default_grants).map_err(ser_err)?;
    conn.execute(
        "INSERT INTO mcp_clients (client_id, grants_json, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?3)
         ON CONFLICT(client_id) DO NOTHING",
        params![client_id, default_json, now_str],
    )
    .map_err(storage_err)?;

    let raw: String = conn
        .query_row(
            "SELECT grants_json FROM mcp_clients WHERE client_id = ?1",
            params![client_id],
            |r| r.get(0),
        )
        .map_err(storage_err)?;
    decode_grants(&raw, client_id).map_err(storage_err)
}

pub(crate) fn decode_grants(
    json: &str,
    expected_id: &str,
) -> rusqlite::Result<ClientPrivacyGrants> {
    let grants: ClientPrivacyGrants =
        serde_json::from_str(json).map_err(|e| decode_sql_err(0, e))?;
    if grants.client_id != expected_id {
        return Err(decode_sql_err(
            0,
            std::io::Error::new(std::io::ErrorKind::InvalidData, "client grant ID mismatch"),
        ));
    }
    Ok(grants)
}

/// Metadata for native consent UI only. The peer's label is never an authorization key.
#[derive(Debug, Clone)]
pub struct McpClientAccess {
    /// Permissions stored for this client ID.
    pub grants: ClientPrivacyGrants,
    /// Optional peer-supplied label for display only, never authorization.
    pub display_label: Option<String>,
    /// Time of the most recent known connection, absent for older records.
    pub last_seen_at: Option<DateTime<Utc>>,
    /// Host-approved identity used for this session. Never contains a credential.
    pub paired_with: Option<String>,
}

impl McpClientAccess {
    /// Checks whether this recent session can be offered for pairing with `other`.
    /// The write transaction checks eligibility again after the user confirms.
    pub fn can_pair_with(&self, other: &Self) -> bool {
        self.grants.client_id != other.grants.client_id
            && self.grants.client_id.starts_with("mcp-")
            && other.grants.client_id.starts_with("mcp-")
            && self.display_label.is_some()
            // Pre-v4 rows lack both fields. Only an explicit selection in
            // the host UI may link one, never a connection or a label alone.
            && (self.display_label == other.display_label
                || (other.display_label.is_none() && other.last_seen_at.is_none()))
            && self.paired_with.is_none()
            && other.paired_with.is_none()
            && self
                .last_seen_at
                .is_some_and(|at| at >= Utc::now() - chrono::Duration::minutes(10))
    }
}

fn pairing_key(session: &str) -> String {
    format!("mcp.pair.{session}")
}

/// Resolves the host-approved pairing, falling back to the session's own ID.
pub fn mcp_identity(conn: &Connection, session: &str) -> DomainResult<String> {
    Ok(get_host_setting(conn, &pairing_key(session))?.unwrap_or_else(|| session.to_owned()))
}

/// Host UI only. Bind two existing, explicitly selected IDs without copying
/// grants. Validate the displayed relationship again under the writer lock.
pub fn set_mcp_pairing(
    conn: &mut Connection,
    session: &str,
    identity: &str,
    linked: bool,
) -> DomainResult<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    let key = pairing_key(session);
    let changed = || {
        DomainError::new(
            ErrorCode::RevisionConflict,
            "配对信息已改变或会话已过期。请重新调用 get_diagnostics 并刷新。",
        )
    };
    if linked {
        let clients = list_mcp_client_access(&tx)?;
        let find = |id: &str| {
            clients
                .iter()
                .find(|row| row.grants.client_id == id)
                .ok_or_else(changed)
        };
        if !find(session)?.can_pair_with(find(identity)?)
            || clients
                .iter()
                .any(|row| row.paired_with.as_deref() == Some(session))
        {
            return Err(changed());
        }
        set_host_setting(&tx, &key, identity)?;
    } else if tx
        .execute(
            "DELETE FROM host_settings WHERE key = ?1 AND value = ?2",
            params![key, identity],
        )
        .map_err(storage_err)?
        != 1
    {
        return Err(changed());
    }
    append_audit_log(
        &tx,
        "host_ui",
        "set_mcp_pairing",
        Some(session),
        &serde_json::json!({"identity":identity, "linked":linked}),
    )?;
    tx.commit().map_err(storage_err)
}

/// Prune stale, unpaired sessions only when both the original conservative
/// grants and the absence of owned data can be proved. Preserve unknown schemas.
pub(crate) fn prune_unused_clients(conn: &Connection) -> DomainResult<()> {
    let mut stmt = conn.prepare(
        "SELECT client_id, grants_json FROM mcp_clients AS c
         WHERE client_id GLOB 'mcp-*' AND julianday(COALESCE(last_seen_at, updated_at)) < julianday('now','-90 days')
         AND NOT EXISTS (SELECT 1 FROM host_settings
             WHERE key = 'mcp.pair.' || c.client_id OR (key GLOB 'mcp.pair.*' AND value=c.client_id))
         AND NOT EXISTS (SELECT 1 FROM reminders WHERE created_by_client=c.client_id)
         AND NOT EXISTS (SELECT 1 FROM plugins WHERE created_by_client=c.client_id)
         AND NOT EXISTS (SELECT 1 FROM plugin_drafts WHERE client_id=c.client_id)
         AND NOT EXISTS (SELECT 1 FROM approvals WHERE client_id=c.client_id)
         AND NOT EXISTS (SELECT 1 FROM operations WHERE client_id=c.client_id)
         AND NOT EXISTS (SELECT 1 FROM idempotency_records WHERE client_id=c.client_id)"
    ).map_err(storage_err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(storage_err)?;
    let mut unused = Vec::new();
    for (id, json) in rows.flatten() {
        let default = ClientPrivacyGrants::conservative_default(&id);
        if json == serde_json::to_string(&default).map_err(ser_err)? {
            unused.push(id);
        }
    }
    for id in unused {
        conn.execute("DELETE FROM mcp_clients WHERE client_id=?1", [id])
            .map_err(storage_err)?;
    }
    Ok(())
}

/// Updates a client's display label and last connection time for local review.
pub fn record_mcp_connection(
    conn: &mut Connection,
    client_id: &str,
    label: &str,
) -> DomainResult<()> {
    let tx = conn.transaction().map_err(storage_err)?;
    // Check that existing permissions are readable before recording a successful hello.
    get_or_create_client_grants(&tx, client_id)?;
    tx.execute(
        "UPDATE mcp_clients SET display_label = ?2, last_seen_at = ?3 WHERE client_id = ?1",
        params![client_id, label, Utc::now().to_rfc3339()],
    )
    .map_err(storage_err)?;
    tx.commit().map_err(storage_err)
}

/// Lists grants and connection metadata for the local consent screen.
pub fn list_mcp_client_access(conn: &Connection) -> DomainResult<Vec<McpClientAccess>> {
    client_access_for_display(conn, None)
}

pub(crate) fn client_access_for_display(
    conn: &Connection,
    skipped: Option<&std::sync::atomic::AtomicBool>,
) -> DomainResult<Vec<McpClientAccess>> {
    let mut stmt = conn
        .prepare(
            "SELECT grants_json, display_label, last_seen_at, client_id, host_settings.value
             FROM mcp_clients LEFT JOIN host_settings ON host_settings.key = 'mcp.pair.' || client_id
             ORDER BY client_id",
        )
        .map_err(storage_err)?;
    let rows = stmt
        .query_map([], |row| {
            let json: String = row.get(0)?;
            let timestamp: Option<String> = row.get(2)?;
            let grants = decode_grants(&json, &row.get::<_, String>(3)?)?;
            Ok(McpClientAccess {
                grants,
                display_label: row.get(1)?,
                paired_with: row.get(4)?,
                last_seen_at: timestamp
                    .as_deref()
                    .map(parse_ts_strict)
                    .transpose()
                    .map_err(|e| decode_sql_err(2, e))?,
            })
        })
        .map_err(storage_err)?;
    crate::storage_error::display_rows(rows, "mcp_clients", skipped).collect()
}

/// Replaces the client's complete set of privacy grants.
pub fn save_client_grants(conn: &Connection, grants: &ClientPrivacyGrants) -> DomainResult<()> {
    let now_str = Utc::now().to_rfc3339();
    let json = serde_json::to_string(grants).map_err(ser_err)?;
    conn.execute(
        "INSERT INTO mcp_clients (client_id, grants_json, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?3)
         ON CONFLICT(client_id) DO UPDATE SET
            grants_json = excluded.grants_json,
            updated_at = excluded.updated_at",
        params![grants.client_id, json, now_str],
    )
    .map_err(storage_err)?;
    Ok(())
}

/// Lists client IDs registered in local storage.
pub fn list_mcp_clients(conn: &Connection) -> DomainResult<Vec<String>> {
    let mut stmt = conn
        .prepare("SELECT client_id FROM mcp_clients ORDER BY updated_at DESC")
        .map_err(storage_err)?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(storage_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
}

/// Returns persisted privacy grants for every registered client.
pub fn list_all_client_grants(conn: &Connection) -> DomainResult<Vec<ClientPrivacyGrants>> {
    let mut stmt = conn
        .prepare("SELECT grants_json, client_id FROM mcp_clients ORDER BY updated_at DESC")
        .map_err(storage_err)?;
    let rows = stmt
        .query_map([], |r| {
            decode_grants(&r.get::<_, String>(0)?, &r.get::<_, String>(1)?)
        })
        .map_err(storage_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
}

/// Looks up a host setting by key. `None` means no value has been saved.
pub fn get_host_setting(conn: &Connection, key: &str) -> DomainResult<Option<String>> {
    conn.query_row(
        "SELECT value FROM host_settings WHERE key = ?1",
        params![key],
        |r| r.get(0),
    )
    .optional()
    .map_err(storage_err)
}

/// Stores or replaces one host setting without appending an audit entry.
pub fn set_host_setting(conn: &Connection, key: &str, value: &str) -> DomainResult<()> {
    conn.execute(
        "INSERT INTO host_settings (key, value, updated_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET
            value = excluded.value,
            updated_at = excluded.updated_at",
        params![key, value, Utc::now().to_rfc3339()],
    )
    .map_err(storage_err)?;
    Ok(())
}

/// Atomically updates a host setting and appends its audit entry in a single IMMEDIATE transaction.
pub fn set_host_setting_with_audit(
    conn: &mut Connection,
    key: &str,
    value: &str,
    actor_client_id: &str,
    audit_action: &str,
    audit_detail: &serde_json::Value,
) -> DomainResult<()> {
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    set_host_setting(&tx, key, value)?;
    append_audit_log(&tx, actor_client_id, audit_action, Some(key), audit_detail)?;
    tx.commit().map_err(storage_err)?;
    Ok(())
}

/// Atomically reads a client's current grants row, applies a field-level mutation, saves it,
/// and records an audit log entry inside one IMMEDIATE SQLite transaction.
pub fn mutate_client_grants_with_audit<F>(
    conn: &mut Connection,
    client_id: &str,
    actor_client_id: &str,
    audit_action: &str,
    mutate: F,
) -> DomainResult<ClientPrivacyGrants>
where
    F: FnOnce(&mut ClientPrivacyGrants),
{
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    let existing_json: Option<String> = tx
        .query_row(
            "SELECT grants_json FROM mcp_clients WHERE client_id = ?1",
            params![client_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(storage_err)?;
    let raw = existing_json.ok_or_else(|| {
        DomainError::new(
            ErrorCode::NotFound,
            format!("MCP client `{client_id}` not found"),
        )
    })?;
    let mut grants = decode_grants(&raw, client_id).map_err(storage_err)?;
    mutate(&mut grants);
    if grants.client_id != client_id {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "cannot change grant owner",
        ));
    }
    save_client_grants(&tx, &grants)?;
    let detail = serde_json::to_value(&grants).map_err(ser_err)?;
    append_audit_log(&tx, actor_client_id, audit_action, Some(client_id), &detail)?;
    tx.commit().map_err(storage_err)?;
    Ok(grants)
}

/// Appends an audit event. Callers must exclude secrets and private content from details.
pub fn append_audit_log(
    conn: &Connection,
    actor_client_id: &str,
    action: &str,
    target_id: Option<&str>,
    detail: &serde_json::Value,
) -> DomainResult<()> {
    conn.execute(
        "INSERT INTO audit_logs (actor_client_id, action, target_id, detail_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            actor_client_id,
            action,
            target_id,
            detail.to_string(),
            Utc::now().to_rfc3339(),
        ],
    )
    .map_err(storage_err)?;
    Ok(())
}

/// Returns up to 20 plugin operations ordered by last update, newest first.
pub fn recent_plugin_runs(conn: &Connection) -> DomainResult<Vec<OperationRecord>> {
    let mut stmt = conn.prepare(
        "SELECT operation_id, client_id, kind, status, summary, result_json, error_json, created_at, updated_at
         FROM operations WHERE kind GLOB 'run_plugin:*' ORDER BY updated_at DESC LIMIT 20"
    ).map_err(storage_err)?;
    stmt.query_map([], row_to_operation)
        .map_err(storage_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(storage_err)
}

/// Apply identity and plugin filters before limiting so another client cannot
/// displace these entries. Revision numbers are metadata, like list_plugins.
pub fn client_activity(
    conn: &Connection,
    client: &str,
    plugin_id: Option<&str>,
) -> DomainResult<dotools_protocol::ClientActivity> {
    use dotools_protocol::{AuditSummary, ClientActivity, RevisionSummary, RunSummary};
    let mut runs = conn.prepare(
        "SELECT operation_id, client_id, kind, status, summary, result_json, error_json, created_at, updated_at
         FROM operations WHERE client_id=?1 AND kind GLOB 'run_plugin:*'
         AND (?2 IS NULL OR kind='run_plugin:' || ?2) ORDER BY updated_at DESC LIMIT 20"
    ).map_err(storage_err)?;
    let runs = runs
        .query_map(params![client, plugin_id], row_to_operation)
        .map_err(storage_err)?
        .map(|row| {
            let op = row.map_err(storage_err)?;
            let error = op.error.or_else(|| {
                op.steps
                    .iter()
                    .find_map(|step| step.error_code)
                    .map(|code| DomainError::new(code, ""))
            });
            Ok(RunSummary {
                operation_id: op.operation_id,
                plugin_id: op.kind.trim_start_matches("run_plugin:").to_owned(),
                status: op.status,
                updated_at: op.updated_at,
                error_code: error.as_ref().map(|e| e.code),
                suggestion: error.map(|e| e.recovery_hint().to_owned()),
            })
        })
        .collect::<DomainResult<Vec<_>>>()?;
    let mut audit = conn
        .prepare(
            "SELECT action, created_at FROM audit_logs WHERE actor_client_id=?1
         AND (?2 IS NULL OR target_id=?2) ORDER BY id DESC LIMIT 50",
        )
        .map_err(storage_err)?;
    let audit = audit
        .query_map(params![client, plugin_id], |row| {
            Ok(AuditSummary {
                action: row.get(0)?,
                created_at: parse_ts_strict(&row.get::<_, String>(1)?)
                    .map_err(|e| decode_sql_err(1, e))?,
            })
        })
        .map_err(storage_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(storage_err)?;
    let mut revisions = conn
        .prepare(
            "SELECT r.revision, r.revision=p.active_revision, r.created_at
         FROM plugin_revisions r JOIN plugins p ON r.plugin_id=p.id WHERE r.plugin_id=?1
         ORDER BY r.revision DESC LIMIT 20",
        )
        .map_err(storage_err)?;
    let revisions = revisions
        .query_map([plugin_id], |row| {
            Ok(RevisionSummary {
                revision: u64::try_from(row.get::<_, i64>(0)?).map_err(|e| decode_sql_err(0, e))?,
                active: row.get(1)?,
                created_at: parse_ts_strict(&row.get::<_, String>(2)?)
                    .map_err(|e| decode_sql_err(2, e))?,
            })
        })
        .map_err(storage_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(storage_err)?;
    Ok(ClientActivity {
        runs,
        audit,
        revisions,
    })
}

fn row_to_operation(r: &rusqlite::Row<'_>) -> rusqlite::Result<OperationRecord> {
    #[derive(serde::Deserialize)]
    struct RunDetails {
        steps: Vec<dotools_protocol::WorkflowStepResult>,
    }
    let kind: String = r.get(2)?;
    let result_json: Option<String> = r.get(5)?;
    let steps = result_json
        .as_deref()
        .filter(|_| kind.starts_with("run_plugin:"))
        .and_then(|s| serde_json::from_str::<RunDetails>(s).ok())
        .map(|details| details.steps)
        .unwrap_or_default();
    let status_s: String = r.get(3)?;
    let err_s: Option<String> = r.get(6)?;
    let created_s: String = r.get(7)?;
    let updated_s: String = r.get(8)?;
    Ok(OperationRecord {
        operation_id: r.get(0)?,
        client_id: r.get(1)?,
        kind,
        status: serde_json::from_str(&status_s).map_err(|e| decode_sql_err(3, e))?,
        summary: r.get(4)?,
        result_json,
        steps,
        error: err_s
            .map(|s| serde_json::from_str(&s))
            .transpose()
            .map_err(|e| decode_sql_err(6, e))?,
        created_at: parse_ts_strict(&created_s).map_err(|e| decode_sql_err(7, e))?,
        updated_at: parse_ts_strict(&updated_s).map_err(|e| decode_sql_err(8, e))?,
    })
}
