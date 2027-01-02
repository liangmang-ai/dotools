//! JSON-RPC over a platform-verified local stream. A connection owns its
//! authenticated identity. Never accept a client ID or grants from a command.
pub(crate) mod processes;
pub use processes::{ProcessSnapshot, ProxyInfo};

use crate::service::{AppService, HOST_VERSION};
use dotools_platform::{
    VerifiedPeerIdentity, read_jsonrpc_request, transport::LocalIpcListener, write_jsonrpc_response,
};
use dotools_protocol::{
    ActionSpec, ClientPrivacyGrants, DEFAULT_IPC_TIMEOUT_MS, DomainError, DomainResult, ErrorCode,
    HelloReply, IpcCommand, IpcParams, IpcPayload, IpcResult, IpcVersions, ItemId, ItemKind,
    ItemTarget, JsonRpcRequest, JsonRpcResponse, MAX_STRING_LEN, OperationRecord, Permission,
    PluginManifest, PluginRecord, PreferenceType, ReminderDefinition, RequestMeta,
    SUPPORTED_IPC_VERSIONS, StorageDiagnostic, StorageErrorKind, sha256_hex,
};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, BufReader},
    sync::{Mutex, OwnedSemaphorePermit, Semaphore},
    time::{Instant, timeout, timeout_at},
};

const IO_TIMEOUT: Duration = Duration::from_millis(DEFAULT_IPC_TIMEOUT_MS);
const CONNECTION_LIMIT: usize = 64;

struct Host {
    service: Arc<AppService>,
    // Bridge the check/insert gap for concurrent IPC requests. Durable crash
    // consistency still requires a single storage transaction in AppService.
    reminder_creates: Mutex<()>,
}

#[derive(Clone)]
struct Session {
    id: String,
    client: String,
}

impl Session {
    fn check_pairing(&self, service: &AppService) -> DomainResult<()> {
        if service.storage.mcp_identity(&self.id)? != self.client {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "Client pairing changed. Reconnect.",
            ));
        }
        Ok(())
    }
}

pub(crate) const RETRY_DELAY: Duration = Duration::from_millis(100);

pub(crate) async fn back_off(delay: &mut Duration) {
    tokio::time::sleep(*delay).await;
    *delay = (*delay * 2).min(Duration::from_secs(3));
}

async fn accept_ready<T, F: Future<Output = DomainResult<T>>>(
    online: &AtomicBool,
    mut accept: impl FnMut() -> F,
) -> DomainResult<T> {
    let mut delay = RETRY_DELAY;
    loop {
        match accept().await {
            Err(e) if e.code == ErrorCode::PermissionDenied => continue,
            Err(e) => {
                online.store(false, Ordering::Relaxed);
                if e.code == ErrorCode::HostNotRunning {
                    return Err(e);
                }
                tracing::warn!("IPC accept failed, retrying in {delay:?}: {e}");
                back_off(&mut delay).await;
            }
            Ok(connection) => {
                online.store(true, Ordering::Relaxed);
                return Ok(connection);
            }
        }
    }
}

/// Own the task so shutdown cancels both the active server and any rebind loop.
pub async fn supervise_local_ipc(service: Arc<AppService>, listener: LocalIpcListener) {
    let mut server = tokio::task::JoinSet::new();
    server.spawn(serve_local_ipc(service.clone(), listener));
    restart_on_exit(service, server).await;
}

async fn restart_on_exit(
    service: Arc<AppService>,
    mut server: tokio::task::JoinSet<DomainResult<()>>,
) {
    while let Some(result) = server.join_next().await {
        service.ipc_online.store(false, Ordering::Relaxed);
        tracing::error!("IPC listener stopped, restarting: {result:?}");
        let mut delay = RETRY_DELAY;
        loop {
            back_off(&mut delay).await;
            match LocalIpcListener::bind(&service.storage.paths().root) {
                Ok(listener) => {
                    server.spawn(serve_local_ipc(service.clone(), listener));
                    break;
                }
                Err(error) => tracing::warn!("cannot rebind local IPC: {error}"),
            }
        }
    }
}

/// Accepts verified peers on a bound listener and dispatches their requests.
/// Use [supervise_local_ipc] for automatic restart after a listener failure.
pub async fn serve_local_ipc(
    service: Arc<AppService>,
    listener: LocalIpcListener,
) -> DomainResult<()> {
    service.ipc_online.store(true, Ordering::Relaxed);
    let host = Arc::new(Host {
        service,
        reminder_creates: Mutex::new(()),
    });
    let slots = Arc::new(Semaphore::new(CONNECTION_LIMIT));
    // Cancelling the listener must also disconnect its clients. Reap finished
    // sessions as new peers arrive so a long-running host stays bounded.
    let mut sessions = tokio::task::JoinSet::new();
    loop {
        let (stream, peer) = accept_ready(&host.service.ipc_online, || listener.accept()).await?;
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        while let Some(result) = sessions.try_join_next() {
            if let Err(error) = result {
                tracing::warn!("IPC session task failed: {error}");
            }
        }
        sessions.spawn(handle_connection(
            host.clone(),
            stream,
            peer,
            Arc::new(slot),
        ));
    }
}

fn identify(
    peer: &VerifiedPeerIdentity,
    req: JsonRpcRequest,
    safe_mode: bool,
) -> DomainResult<(HelloReply, String)> {
    let IpcParams::Hello(hello) = req.params else {
        return Err(DomainError::new(
            ErrorCode::ProtocolMismatch,
            "first IPC frame must be hello",
        ));
    };
    let client = hello
        .supported_versions
        .unwrap_or(IpcVersions::exact(hello.protocol_version));
    let selected = client
        .highest_common(SUPPORTED_IPC_VERSIONS)
        .filter(|_| hello.protocol_version == client.max)
        .ok_or_else(|| client.mismatch(SUPPORTED_IPC_VERSIONS))?;
    if hello.pid == 0 || peer.peer_pid.is_some_and(|pid| pid != hello.pid) {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "IPC peer PID mismatch",
        ));
    }
    let label = hello.client_name.trim();
    if req.id.trim().is_empty()
        || label.is_empty()
        || label.len() > 256
        || label.chars().any(char::is_control)
        || hello.client_version.trim().is_empty()
    {
        return Err(DomainError::new(
            ErrorCode::ValidationFailed,
            "invalid IPC hello metadata",
        ));
    }
    let credential = hello.credential.ok_or_else(|| {
        DomainError::new(
            ErrorCode::PermissionDenied,
            "Missing proxy credential. Restart the AI client.",
        )
    })?;
    // Verify the PID above on every connection, but do not make it part of the
    // durable identity. A matching label alone cannot recover an old identity.
    let mut identity = format!("dotools-mcp-v3\0{}\0{label}\0", peer.os_uid_or_sid).into_bytes();
    identity.extend_from_slice(&credential.0);
    let fingerprint = sha256_hex(&identity);
    Ok((
        HelloReply {
            protocol_version: selected,
            supported_versions: Some(SUPPORTED_IPC_VERSIONS),
            host_version: HOST_VERSION.to_string(),
            assigned_client_id: format!("mcp-{}", &fingerprint[..32]),
            safe_mode,
        },
        label.to_owned(),
    ))
}

async fn write_frame(
    w: &mut (impl AsyncWrite + Unpin),
    response: JsonRpcResponse,
) -> DomainResult<()> {
    timeout(IO_TIMEOUT, async {
        match write_jsonrpc_response(w, &response).await {
            // The platform checks size before writing the first byte.
            Err(e) if e.code == ErrorCode::PayloadTooLarge => {
                let id = match response {
                    JsonRpcResponse::Ok { id, .. } | JsonRpcResponse::Err { id, .. } => id,
                };
                write_jsonrpc_response(w, &JsonRpcResponse::err(id, e)).await
            }
            result => result,
        }
    })
    .await
    .map_err(|_| DomainError::new(ErrorCode::Timeout, "IPC write timed out"))?
}

/// The first process can hold the lock while it is still opening the database.
pub async fn request_running_launcher(root: &std::path::Path) -> DomainResult<()> {
    timeout(Duration::from_secs(4), async {
        let mut stream = loop {
            match dotools_platform::transport::connect_local_ipc(root).await {
                Ok(stream) => break stream,
                Err(error) if error.code == ErrorCode::HostNotRunning => {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                }
                Err(error) => return Err(error),
            }
        };
        let request = JsonRpcRequest::show_launcher("reopen");
        dotools_platform::write_jsonrpc_request(&mut stream, &request).await?;
        match dotools_platform::read_jsonrpc_response(&mut BufReader::new(stream)).await? {
            JsonRpcResponse::Ok { id, result, .. }
                if id == request.id && matches!(*result, IpcResult::LauncherRequested) =>
            {
                Ok(())
            }
            JsonRpcResponse::Err { id, error, .. } if id == request.id => Err(error.data),
            _ => Err(DomainError::new(
                ErrorCode::ProtocolMismatch,
                "DoTools 未确认唤窗请求。请重启已运行的 DoTools。",
            )),
        }
    })
    .await
    .map_err(|_| {
        DomainError::new(
            ErrorCode::Timeout,
            "DoTools 已在运行，但唤窗请求超时。请从托盘打开或重启 DoTools。",
        )
    })?
}

fn redacted_failure(id: String, mut error: DomainError) -> JsonRpcResponse {
    redact_error(&mut error);
    JsonRpcResponse::err(id, error)
}

async fn handle_connection(
    host: Arc<Host>,
    stream: impl AsyncRead + AsyncWrite + Unpin,
    peer: VerifiedPeerIdentity,
    slot: Arc<OwnedSemaphorePermit>,
) -> DomainResult<()> {
    let (r, mut w) = tokio::io::split(stream);
    let mut reader = BufReader::new(r);
    let Some(first) = read_jsonrpc_request(&mut reader).await? else {
        return Ok(());
    };
    let id = first.id.clone();
    // A local OS-verified peer may raise the launcher. This one-shot request
    // neither creates a client record nor opens a command session.
    if let IpcParams::ShowLauncher { pid } = &first.params {
        let response = if peer.peer_pid.is_some_and(|actual| actual != *pid) {
            JsonRpcResponse::err(
                id,
                DomainError::new(ErrorCode::PermissionDenied, "launcher PID mismatch"),
            )
        } else {
            match host.service.request_launcher() {
                Ok(()) => JsonRpcResponse::ok(id, IpcResult::LauncherRequested),
                Err(error) => JsonRpcResponse::err(id, error),
            }
        };
        return write_frame(&mut w, response).await;
    }
    // The stdio marker is a display hint only. Never use it for access,
    // identity, or to select a PID supplied in a request.
    let stdio =
        matches!(&first.params,IpcParams::Hello(h) if h.client_version.ends_with("+mcp-stdio"));
    let (mut hello, label) = match identify(&peer, first, host.service.safe_mode) {
        Ok(hello) => hello,
        Err(e) => return write_frame(&mut w, JsonRpcResponse::err(id, e)).await,
    };
    let session_id = hello.assigned_client_id.clone();
    // Do not acknowledge a session for which identity or grants cannot be loaded.
    // Returning a storage error without a response would look like a dead host.
    let storage = &host.service.storage;
    let cid = match storage.mcp_identity(&session_id).and_then(|cid| {
        if cid != session_id {
            // A link grants access, not proof that the target originally used
            // this label. Keep legacy identities unlabelled across reconnects.
            storage.get_or_create_client_grants(&cid)?;
        }
        storage.record_mcp_connection(&session_id, &label)?;
        Ok(cid)
    }) {
        Ok(cid) => cid,
        Err(error) => return write_frame(&mut w, redacted_failure(id, error)).await,
    };
    hello.assigned_client_id.clone_from(&cid);
    let session = Session {
        id: session_id,
        client: cid,
    };
    let process = peer
        .peer_pid
        .filter(|pid| stdio && *pid != std::process::id())
        .and_then(|pid| {
            host.service
                .proxy_processes
                .connected(pid, &label, &session.id)
        });
    write_frame(&mut w, JsonRpcResponse::ok(id, IpcResult::Hello(hello))).await?;
    while let Some(req) = read_jsonrpc_request(&mut reader).await? {
        let IpcParams::Command { meta, command } = req.params else {
            return write_frame(
                &mut w,
                JsonRpcResponse::err(
                    req.id,
                    DomainError::new(ErrorCode::ProtocolMismatch, "duplicate hello"),
                ),
            )
            .await;
        };
        // A revoked link invalidates even a long-lived, previously authenticated
        // connection. An existing connection cannot silently gain new rights.
        if let Err(error) = session.check_pairing(&host.service) {
            return write_frame(&mut w, redacted_failure(req.id, error)).await;
        }
        if let Some(lease) = &process {
            lease.activity();
        }
        let result = host
            .clone()
            .dispatch(session.clone(), meta, command, slot.clone())
            .await;
        let close = matches!(&result, Err(e) if matches!(e.code, ErrorCode::Timeout | ErrorCode::OutcomeUnknown));
        let response = match result {
            Ok(payload) => JsonRpcResponse::ok(req.id, IpcResult::Payload(Box::new(payload))),
            Err(error) => redacted_failure(req.id, error),
        };
        write_frame(&mut w, response).await?;
        if close {
            break;
        }
    }
    Ok(())
}

impl Host {
    async fn dispatch(
        self: Arc<Self>,
        session: Session,
        meta: RequestMeta,
        command: IpcCommand,
        slot: Arc<OwnedSemaphorePermit>,
    ) -> DomainResult<IpcPayload> {
        let deadline = Instant::now() + meta.command_budget(&command)?;
        let read_only = command.is_read_only();
        // Dropping dispatch mid-mutation could strand a Running operation or a
        // half-rescheduled reminder. Keep its slot until it finalizes, even if
        // the client times out or disconnects. Never replay a timed-out write.
        let mut work = tokio::spawn(async move {
            let _slot = slot;
            let _guard = if matches!(command, IpcCommand::CreateReminder { .. })
                && meta.idempotency_key.is_some()
            {
                Some(
                    timeout_at(deadline, self.reminder_creates.lock())
                        .await
                        .map_err(|_| {
                            DomainError::new(ErrorCode::Timeout, "command expired in queue")
                        })?,
                )
            } else {
                None
            };
            if Instant::now() >= deadline {
                return Err(DomainError::new(
                    ErrorCode::Timeout,
                    "command expired before dispatch",
                ));
            }
            // A queued request must not inherit a link revoked while it waited.
            session.check_pairing(&self.service)?;
            check_command(&self.service, &session.client, &command)?;
            let result = self
                .service
                .dispatch_and_recheck_grants(&session.client, &session.id, &meta, command)
                .await;
            // Reconfirm the actual proxy, not just its former owner's grants.
            if let Err(error) = session.check_pairing(&self.service) {
                if read_only {
                    return Err(error);
                }
                // A write that passed its admission check may have committed.
                // Withhold the former owner's result without inviting a retry.
                return Err(DomainError::new(
                    ErrorCode::OutcomeUnknown,
                    "Cannot confirm session after dispatch. Check the result before retrying.",
                ));
            }
            let (mut payload, grants) = result?;
            project(&mut payload, &grants)?;
            Ok(payload)
        });
        match timeout_at(deadline, &mut work).await {
            Ok(result) => {
                result.map_err(|_| DomainError::new(ErrorCode::Internal, "IPC command failed"))?
            }
            Err(_) if read_only => {
                work.abort();
                Err(DomainError::new(
                    ErrorCode::Timeout,
                    "IPC read deadline exceeded",
                ))
            }
            Err(_) => Err(DomainError::new(
                ErrorCode::OutcomeUnknown,
                "Command is still finalizing. Check list_pending_operations / get_operation before retrying.",
            )),
        }
    }
}

fn check_command(service: &AppService, cid: &str, command: &IpcCommand) -> DomainResult<()> {
    match command {
        IpcCommand::SearchItems { query, .. }
            if query.len() > MAX_STRING_LEN
                || query.bytes().filter(|b| matches!(b, b'(' | b'-')).count() > 128 =>
        {
            return Err(DomainError::new(
                ErrorCode::PayloadTooLarge,
                "search expression exceeds safe limits",
            ));
        }
        IpcCommand::SendNotification { on_click_url, .. } => {
            if !service
                .storage
                .get_or_create_client_grants(cid)?
                .allow_reminders_write
            {
                return Err(DomainError::new(
                    ErrorCode::PermissionDenied,
                    "notification access denied",
                ));
            }
            if on_click_url
                .as_ref()
                .is_some_and(|url| !url::Url::parse(url).is_ok_and(|u| u.scheme() == "https"))
            {
                return Err(DomainError::new(
                    ErrorCode::ValidationFailed,
                    "notification action requires HTTPS",
                ));
            }
        }
        IpcCommand::RunPlugin { plugin_id, .. } => {
            // Only the local launcher may dispatch high-risk actions.
            if service
                .plugins
                .execution_manifest(plugin_id)?
                .has_high_risk_permissions()
            {
                return Err(DomainError::new(
                    ErrorCode::PermissionDenied,
                    "run high-risk actions from the local launcher",
                ));
            }
        }
        _ => (),
    }
    Ok(())
}

fn redact_error(error: &mut DomainError) {
    if error.code == ErrorCode::StorageError {
        // Older operation records lack diagnostics. Do not let a stored message,
        // malformed identifier or stale retry hint escape as trusted metadata.
        let (kind, id) = error
            .storage
            .as_ref()
            .and_then(|diagnostic| {
                uuid::Uuid::parse_str(&diagnostic.error_id)
                    .ok()
                    .map(|id| (diagnostic.storage_kind, id))
            })
            .unwrap_or_else(|| {
                let id = uuid::Uuid::new_v4();
                tracing::error!(error_id = %id, "unclassified local storage failure");
                (StorageErrorKind::Other, id)
            });
        error.message = kind.message().into();
        error.issues.clear();
        error.storage = Some(Box::new(StorageDiagnostic::new(kind, id.to_string())));
        return;
    }
    error.storage = None;
    if matches!(
        error.code,
        ErrorCode::Internal | ErrorCode::PlatformUnsupported
    ) {
        error.message = "Host operation failed. See local diagnostics.".into();
    }
}

fn project_operation(op: &mut OperationRecord) {
    // Older hosts collapsed handover into success. Recover only this known
    // status from their stored result before stripping all private details.
    if op.kind.starts_with("run_plugin:")
        && op.status == dotools_protocol::OperationStatus::Succeeded
        && op
            .result_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
            .is_some_and(|result| result["outcome"] == "handover_required")
    {
        op.status = dotools_protocol::OperationStatus::HandoverRequired;
    }
    // result_json is an internal snapshot, not a second, trusted IPC envelope.
    op.result_json = None;
    if op.kind.starts_with("run_plugin:") {
        op.summary = None;
    }
    if let Some(error) = &mut op.error {
        redact_error(error);
    }
}

fn project_permissions(permissions: &mut [Permission], grants: &ClientPrivacyGrants) {
    if !grants.allow_search_files {
        for p in permissions {
            match p {
                Permission::OpenPath { allowed_roots }
                | Permission::FsRead { allowed_roots }
                | Permission::FsWrite { allowed_roots } => allowed_roots.clear(),
                Permission::LaunchApp {
                    allowed_apps,
                    allowed_args,
                } => {
                    allowed_apps.clear();
                    allowed_args.clear();
                }
                _ => (),
            }
        }
    }
}

/// Keep the service's source lookup and the final IPC projection in sync.
/// The creator is the host-recorded principal, never a manifest field or label.
pub(crate) fn may_read_plugin_source(
    record: &PluginRecord,
    authenticated_id: &str,
    grants: &ClientPrivacyGrants,
) -> bool {
    grants.client_id == authenticated_id
        && (grants.allow_plugin_source_read
            || (record.origin == dotools_protocol::PluginOrigin::AiCreated
                && record.created_by_client.as_deref() == Some(authenticated_id)))
}

fn project_record(record: &mut PluginRecord, grants: &ClientPrivacyGrants) {
    project_permissions(&mut record.approved_permissions, grants);
    record.created_by_client = record
        .created_by_client
        .take()
        .filter(|id| id == &grants.client_id);
}

fn project_manifest(manifest: &mut PluginManifest, grants: &ClientPrivacyGrants) {
    for pref in &mut manifest.preferences {
        if pref.field_type == PreferenceType::Secret
            || (pref.field_type == PreferenceType::Path && !grants.allow_search_files)
        {
            pref.default = None;
            pref.options.clear();
        }
    }
    if !grants.allow_search_files {
        manifest.icon = None;
        project_permissions(&mut manifest.permissions, grants);
        for action in manifest.action.iter_mut().chain(
            manifest
                .workflow
                .iter_mut()
                .flat_map(|w| w.steps.iter_mut().map(|s| &mut s.action)),
        ) {
            match action {
                ActionSpec::OpenPath { path } => path.clear(),
                ActionSpec::LaunchApp { app_id, args, .. } => {
                    app_id.clear();
                    args.clear();
                }
                _ => (),
            }
        }
    }
}

fn project_reminder(reminder: &mut ReminderDefinition, grants: &ClientPrivacyGrants) {
    if !grants.allow_reminders_body_read {
        reminder.body = None;
        reminder.on_click_action = None;
    }
    reminder.created_by_client = reminder
        .created_by_client
        .take()
        .filter(|id| id == &grants.client_id);
}

// History and search use the same targets. A history grant alone does
// not authorize file paths, which may also occur in the item ID and subtitle.
fn project_target(
    grants: &ClientPrivacyGrants,
    kind: ItemKind,
    target: &mut ItemTarget,
    id: &mut ItemId,
    subtitle: &mut Option<String>,
) -> bool {
    match kind {
        ItemKind::Application if !grants.allow_search_apps => return false,
        ItemKind::File | ItemKind::Directory if !grants.allow_search_files => return false,
        ItemKind::Clipboard if !grants.allow_clipboard_read => return false,
        ItemKind::Reminder if !grants.allow_reminders_summary_read => return false,
        _ => (),
    }
    match target {
        ItemTarget::File { .. } | ItemTarget::Directory { .. } => grants.allow_search_files,
        ItemTarget::Application { app_id, path } => {
            if !grants.allow_search_files {
                *subtitle = None;
                *id = ItemId::new(sha256_hex(id.0.as_bytes()));
                path.clear();
                if app_id.contains(['/', '\\']) {
                    app_id.clone_from(&id.0);
                }
            }
            grants.allow_search_apps
        }
        // URL targets in this index are reconstructed from stored history.
        ItemTarget::Url { url } => {
            grants.allow_history_read
                && (grants.allow_search_files
                    || url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "https" | "http")))
        }
        ItemTarget::Plugin { .. } | ItemTarget::Builtin { .. } => true,
    }
}

/// Final IPC projection also applies to cached mutations and nested DTOs.
pub(crate) fn project(payload: &mut IpcPayload, grants: &ClientPrivacyGrants) -> DomainResult<()> {
    // Permission may have been revoked while an asynchronous command ran.
    let authorized = match payload {
        IpcPayload::History { .. } => grants.allow_history_read,
        IpcPayload::ClipboardEntries { .. } => grants.allow_clipboard_read,
        IpcPayload::Reminders { .. } => grants.allow_reminders_summary_read,
        _ => true,
    };
    if !authorized {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "read access revoked",
        ));
    }
    match payload {
        IpcPayload::ApprovalPending {
            operation,
            approval,
            ..
        } => {
            approval.candidate_snapshot_path = None;
            project_permissions(&mut approval.requested_permissions, grants);
            project_operation(operation);
        }
        IpcPayload::Plugins { plugins } => {
            for record in plugins {
                project_record(record, grants);
            }
        }
        IpcPayload::PluginMutated { record, .. } => project_record(record, grants),
        IpcPayload::PluginDetail {
            record,
            manifest,
            raw_manifest_json,
            compatibility_error,
        } => {
            project_record(record, grants);
            if !may_read_plugin_source(record, &grants.client_id, grants) {
                *manifest = None;
                *compatibility_error = None;
            }
            *raw_manifest_json = if let Some(m) = manifest {
                project_manifest(m, grants);
                serde_json::to_string_pretty(m).ok()
            } else {
                None
            };
        }
        IpcPayload::DraftCreated { draft, .. } => {
            let mut manifest: PluginManifest = serde_json::from_str(&draft.manifest_json)
                .map_err(dotools_storage::storage_decode_error)?;
            project_manifest(&mut manifest, grants);
            draft.manifest_json = serde_json::to_string_pretty(&manifest)
                .map_err(|_| DomainError::new(ErrorCode::Internal, "invalid draft"))?;
        }
        IpcPayload::TestResult { result } => {
            project_permissions(&mut result.detected_permissions, grants);
            for step in &mut result.step_traces {
                project_permissions(&mut step.required_permissions, grants);
            }
        }
        IpcPayload::RunResult {
            message,
            outcome,
            handover,
            ..
        } => {
            // Always replace the private local message, including on a retry.
            *message = handover.map_or_else(
                || format!("Workflow outcome: {outcome:?}"),
                |progress| progress.guidance(),
            );
        }
        IpcPayload::Logs { lines } => {
            for line in lines {
                if let Some(end) = [" msg=", " error="]
                    .iter()
                    .filter_map(|key| line.find(key))
                    .min()
                {
                    line.truncate(end);
                } else {
                    *line = "[redacted]".into();
                }
            }
        }
        IpcPayload::Operation { operation } => project_operation(operation),
        IpcPayload::Operations { operations } => {
            for op in operations {
                project_operation(op);
            }
        }
        IpcPayload::Reminders {
            reminders,
            occurrences,
            ..
        } => {
            let mut visible = HashSet::new();
            for r in reminders {
                project_reminder(r, grants);
                visible.insert((&r.id, r.revision));
            }
            occurrences.retain_mut(|o| {
                o.error_message = None;
                visible.contains(&(&o.reminder_id, o.definition_revision))
            });
        }
        IpcPayload::ReminderMutated {
            reminder,
            occurrence,
            ..
        } => {
            project_reminder(reminder, grants);
            if let Some(o) = occurrence {
                o.error_message = None;
            }
        }
        IpcPayload::History { entries } => {
            entries.retain_mut(|item| {
                project_target(
                    grants,
                    item.kind,
                    &mut item.target,
                    &mut item.item_id,
                    &mut item.subtitle,
                )
            });
        }
        IpcPayload::ClipboardEntries { entries } if !grants.allow_search_files => {
            for entry in entries {
                entry.image_rel_path = None;
                entry.source_app = None;
            }
        }
        IpcPayload::SearchResults { items } => {
            let timing = tracing::enabled!(target: "dotools_mcp_search", tracing::Level::DEBUG)
                .then(std::time::Instant::now);
            let before = items.len();
            items.retain_mut(|item| {
                item.launch_preview = None;
                item.launch_manifest_digest = None;
                item.shortcut_label = None;
                if !project_target(
                    grants,
                    item.kind,
                    &mut item.target,
                    &mut item.id,
                    &mut item.subtitle,
                ) {
                    return false;
                }
                if !grants.allow_history_read {
                    if matches!(item.target, ItemTarget::Builtin { .. })
                        && matches!(item.primary_action, ActionSpec::PromptHandover { .. })
                    {
                        return false;
                    }
                    item.stale = false;
                }
                if !grants.allow_search_files {
                    item.source_hint = None;
                    item.icon = None;
                    item.secondary_actions.clear();
                    if let ItemTarget::Application { app_id, .. } = &item.target
                        && let ActionSpec::LaunchApp {
                            app_id: launch,
                            args,
                            ..
                        } = &mut item.primary_action
                    {
                        launch.clone_from(app_id);
                        args.clear();
                    }
                }
                true
            });
            if let Some(start) = timing {
                tracing::debug!(target: "dotools_mcp_search",
                    project_ns = start.elapsed().as_nanos() as u64,
                    revoked = before - items.len(), returned = items.len());
            }
        }
        IpcPayload::Diagnostics { report } => {
            report
                .connected_mcp_clients
                .retain(|id| id == &grants.client_id);
            if !grants.allow_clipboard_read {
                report.clipboard_stats = dotools_protocol::ClipboardStats {
                    total_entries: 0,
                    pinned_entries: 0,
                    total_bytes: 0,
                    pinned_bytes: 0,
                    quota_paused: false,
                };
            }
            if !grants.allow_reminders_summary_read {
                report.active_reminders = 0;
            }
            if !grants.allow_search_apps {
                report.indexed_apps = 0;
            }
            if !grants.allow_search_files {
                report.indexed_files = 0;
                report.file_index_truncated = false;
            }
        }
        _ => (),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    mod revocation;

    use super::*;
    use dotools_platform::{DiscoveredApp, read_jsonrpc_response, write_jsonrpc_request};
    use dotools_protocol::{HelloRequest, IPC_PROTOCOL_VERSION, OperationStatus, ScheduleSpec};
    use dotools_storage::PluginStore;
    use serde_json::json;
    use tokio::io::DuplexStream;
    use uuid::Uuid;

    #[test]
    fn storage_errors_keep_traceable_metadata_without_leaking_local_details() {
        let mut error = dotools_storage::storage_io_error(
            "test",
            std::io::Error::new(std::io::ErrorKind::StorageFull, "private path"),
        );
        let original = error.storage.as_ref().unwrap().error_id.clone();
        error.message = "private path".into();
        error.issues.push(dotools_protocol::ValidationIssue::new(
            "private path",
            "raw",
            "secret",
            None,
        ));
        redact_error(&mut error);
        let frame = JsonRpcResponse::err("request", error);
        let json = json!(frame);
        assert!(!json.to_string().contains("private"));
        assert!(!json.to_string().contains("secret"));
        assert_eq!(json["error"]["code"], -32070);
        let data = &json["error"]["data"];
        assert_eq!(data["error_id"], original);
        assert_eq!(data["storage_kind"], "disk_full");
        assert_eq!(data["retryable"], false);
        assert_eq!(
            serde_json::from_value::<JsonRpcResponse>(json).unwrap(),
            frame
        );

        let mut legacy: DomainError = serde_json::from_value(json!({
            "code":"storage_error","message":"private"
        }))
        .unwrap();
        redact_error(&mut legacy);
        let diagnostic = legacy.storage.unwrap();
        assert!(!diagnostic.retryable);
        assert!(Uuid::parse_str(&diagnostic.error_id).is_ok());
    }

    struct Fixture(Arc<Host>);
    impl From<&str> for Session {
        fn from(id: &str) -> Self {
            Self {
                id: id.into(),
                client: id.into(),
            }
        }
    }
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("dotools-ipc-{}", Uuid::new_v4()));
            Self(Arc::new(Host {
                service: AppService::open_default(root, false).unwrap(),
                reminder_creates: Mutex::new(()),
            }))
        }

        fn connect(&self) -> BufReader<DuplexStream> {
            self.connect_as(23)
        }

        fn connect_as(&self, pid: u32) -> BufReader<DuplexStream> {
            let (client, server) = tokio::io::duplex(64 * 1024);
            let peer = VerifiedPeerIdentity {
                os_uid_or_sid: "uid:test".into(),
                peer_pid: Some(pid),
            };
            tokio::spawn(handle_connection(self.0.clone(), server, peer, slot()));
            BufReader::new(client)
        }

        async fn command(&self, cid: &str, cmd: IpcCommand) -> DomainResult<IpcPayload> {
            self.0
                .clone()
                .dispatch(cid.into(), meta(), cmd, slot())
                .await
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0.service.storage.paths().root);
        }
    }

    fn slot() -> Arc<OwnedSemaphorePermit> {
        Arc::new(Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap())
    }
    fn meta() -> RequestMeta {
        RequestMeta {
            request_id: Uuid::new_v4().to_string(),
            idempotency_key: None,
            timeout_ms: None,
        }
    }
    fn hello(label: &str, pid: u32, version: u32) -> JsonRpcRequest {
        JsonRpcRequest::hello(
            "first",
            HelloRequest {
                protocol_version: version,
                supported_versions: None,
                client_name: label.into(),
                credential: Some(dotools_protocol::SessionCredential([1; 32])),
                client_version: "test".into(),
                pid,
            },
        )
    }
    async fn exchange<T: AsyncRead + AsyncWrite + Unpin>(
        io: &mut BufReader<T>,
        req: JsonRpcRequest,
    ) -> DomainResult<IpcResult> {
        write_jsonrpc_request(io.get_mut(), &req).await.unwrap();
        match read_jsonrpc_response(io).await.unwrap() {
            JsonRpcResponse::Ok { id, result, .. } => {
                assert_eq!(req.id, id);
                Ok(*result)
            }
            JsonRpcResponse::Err { id, error, .. } => {
                assert_eq!(req.id, id);
                Err(error.data)
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn transient_accept_failures_back_off_without_losing_the_listener() {
        let start = Instant::now();
        let mut attempts = [
            Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "rejected peer",
            )),
            Err(DomainError::new(
                ErrorCode::Internal,
                "temporary resource pressure",
            )),
            Err(DomainError::new(
                ErrorCode::Internal,
                "temporary resource pressure",
            )),
            Ok(42),
        ]
        .into_iter();
        let online = AtomicBool::new(true);
        let stream = accept_ready(&online, || std::future::ready(attempts.next().unwrap()))
            .await
            .unwrap();
        assert!(online.load(Ordering::Relaxed));
        assert_eq!(stream, 42);
        assert_eq!(start.elapsed(), Duration::from_millis(300));
    }

    #[tokio::test]
    async fn supervisor_rebinds_after_an_unrecoverable_listener_failure() {
        let fixture = Fixture::new();
        let service = fixture.0.service.clone();
        let mut server = tokio::task::JoinSet::new();
        server.spawn(async {
            Err(DomainError::new(
                ErrorCode::HostNotRunning,
                "invalid listener",
            ))
        });
        let supervisor = tokio::spawn(restart_on_exit(service.clone(), server));
        timeout(Duration::from_secs(5), async {
            while !service.ipc_online.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let stream =
                dotools_platform::transport::connect_local_ipc(&service.storage.paths().root)
                    .await
                    .unwrap();
            let reply = exchange(
                &mut BufReader::new(stream),
                hello("reconnected", std::process::id(), IPC_PROTOCOL_VERSION),
            )
            .await
            .unwrap();
            assert!(matches!(reply, IpcResult::Hello(_)));
        })
        .await
        .unwrap();
        supervisor.abort();
        assert!(supervisor.await.unwrap_err().is_cancelled());
    }

    #[tokio::test]
    async fn native_reopen_distinguishes_headless_from_running_gui() {
        let f = Fixture::new();
        let mut request = JsonRpcRequest::show_launcher("reopen");
        request.params = IpcParams::ShowLauncher { pid: 24 };
        let error = exchange(&mut f.connect(), request).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        let service = &f.0.service;
        let root = &service.storage.paths().root;
        let listener = LocalIpcListener::bind(root).unwrap();
        let server = tokio::spawn(serve_local_ipc(service.clone(), listener));
        let error = request_running_launcher(root).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::PlatformUnsupported);
        let mut show = service.subscribe_launcher_requests();
        request_running_launcher(root).await.unwrap();
        assert!(show.has_changed().unwrap());
        show.borrow_and_update();
        assert!(service.storage.list_mcp_clients().unwrap().is_empty());
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
    }

    #[tokio::test]
    async fn real_listener_rejects_bad_hello_serves_concurrent_peers_and_restarts() {
        use dotools_platform::transport::connect_local_ipc;
        use tokio::io::AsyncReadExt;
        let fixture = Fixture::new();
        let service = &fixture.0.service;
        let root = &service.storage.paths().root;
        let hello = || hello("real-client", std::process::id(), IPC_PROTOCOL_VERSION);
        timeout(Duration::from_secs(10), async {
            for _ in 0..2 {
                let listener = LocalIpcListener::bind_for_startup(root).await.unwrap();
                let server = tokio::spawn(serve_local_ipc(service.clone(), listener));
                let connect = || async { BufReader::new(connect_local_ipc(root).await.unwrap()) };
                let ping = || JsonRpcRequest::command(meta(), IpcCommand::Ping);
                assert_eq!(
                    exchange(&mut connect().await, ping())
                        .await
                        .unwrap_err()
                        .code,
                    ErrorCode::ProtocolMismatch
                );
                let mut first = connect().await;
                let result = exchange(&mut first, hello()).await.unwrap();
                assert!(matches!(result, IpcResult::Hello(_)));
                assert!(service.process_snapshot_ui().proxies.is_empty());
                // A connected but idle client must not block another session.
                let mut second = connect().await;
                assert_eq!(exchange(&mut second, hello()).await.unwrap(), result);
                for io in [&mut first, &mut second] {
                    let IpcResult::Payload(payload) = exchange(io, ping()).await.unwrap() else {
                        panic!()
                    };
                    assert!(matches!(*payload, IpcPayload::Pong { .. }));
                }
                server.abort();
                assert!(server.await.unwrap_err().is_cancelled());
                // No stale connection may keep the old host alive after shutdown.
                for mut client in [first, second] {
                    let closed = timeout(Duration::from_secs(1), client.read_u8()).await;
                    assert!(matches!(closed, Ok(Err(_))), "{closed:?}");
                }
            }
        })
        .await
        .expect("IPC lifecycle timed out");
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn stdio_runtime_fixture() {
        // Parent starts this exact test in a dedicated process. No real AI
        // client, credential store or user profile participates.
        let Some(root) = std::env::var_os("DOTOOLS_TEST_PROCESS_ROOT") else {
            return;
        };
        let mut stream = BufReader::new(
            dotools_platform::transport::connect_local_ipc(std::path::Path::new(&root))
                .await
                .unwrap(),
        );
        let mut req = hello("synthetic", std::process::id(), IPC_PROTOCOL_VERSION);
        let IpcParams::Hello(ref mut h) = req.params else {
            panic!()
        };
        h.client_version = "0.1.0+mcp-stdio".into();
        exchange(&mut stream, req).await.unwrap();
        exchange(
            &mut stream,
            JsonRpcRequest::command(meta(), IpcCommand::Ping),
        )
        .await
        .unwrap();
        let mut line = String::new();
        let mut stdin = BufReader::new(tokio::io::stdin());
        tokio::io::AsyncBufReadExt::read_line(&mut stdin, &mut line)
            .await
            .unwrap();
        drop(stream);
        tokio::io::AsyncBufReadExt::read_line(&mut stdin, &mut line)
            .await
            .unwrap();
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn real_stdio_runtime_tracks_stream_close_process_exit_and_an_independent_peer() {
        use tokio::io::AsyncWriteExt;
        let fixture = Fixture::new();
        let service = &fixture.0.service;
        let root = &service.storage.paths().root;
        let listener = LocalIpcListener::bind_for_startup(root).await.unwrap();
        let server = tokio::spawn(serve_local_ipc(service.clone(), listener));
        let spawn = || {
            let mut cmd = tokio::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "ipc::tests::stdio_runtime_fixture"])
                .env("DOTOOLS_TEST_PROCESS_ROOT", root)
                .stdin(std::process::Stdio::piped())
                .kill_on_drop(true);
            #[cfg(windows)]
            cmd.creation_flags(0x08000000);
            cmd.spawn().unwrap()
        };
        let wait = |count: usize, streams: usize| async move {
            timeout(Duration::from_secs(10), async {
                loop {
                    let state = service.process_snapshot_ui();
                    if state.proxies.len() == count
                        && state
                            .proxies
                            .iter()
                            .map(|proxy| proxy.connections)
                            .sum::<usize>()
                            == streams
                    {
                        return state;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "expected {count} proxies with {streams} streams, got {:?}",
                    service.process_snapshot_ui()
                )
            })
        };
        let mut first = spawn();
        let one = wait(1, 1).await;
        assert_eq!(one.host_pid, std::process::id());
        #[cfg(windows)]
        assert!(one.host_resident_bytes.is_some_and(|bytes| bytes > 0));
        assert_eq!(one.proxies[0].pid, first.id().unwrap());
        assert_eq!(one.proxies[0].label, "synthetic");
        assert!(one.proxies[0].client_id.starts_with("mcp-"));
        let mut second = spawn();
        wait(2, 2).await;
        first
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"close\n")
            .await
            .unwrap();
        first.stdin.as_mut().unwrap().flush().await.unwrap();
        wait(2, 1).await;
        drop(first.stdin.take());
        assert!(
            timeout(Duration::from_secs(10), first.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        assert_eq!(wait(1, 1).await.proxies[0].pid, second.id().unwrap());
        drop(second.stdin.take());
        assert!(
            timeout(Duration::from_secs(10), second.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        wait(0, 0).await;
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn legacy_hello_gets_an_actionable_version_mismatch() {
        let f = Fixture::new();
        let mut request = hello("codex", 23, 1);
        let IpcParams::Hello(hello) = &mut request.params else {
            unreachable!()
        };
        hello.credential = None;
        let error = exchange(&mut f.connect(), request).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::ProtocolMismatch);
        for expected in ["1..=1", "2..=2", "重启 AI 客户端"] {
            assert!(error.message.contains(expected), "{error:?}");
        }
        assert!(f.0.service.storage.list_mcp_clients().unwrap().is_empty());
    }

    #[tokio::test]
    async fn newer_proxy_can_offer_an_older_authenticated_protocol() {
        let f = Fixture::new();
        let mut request = hello("codex", 23, IPC_PROTOCOL_VERSION + 1);
        let IpcParams::Hello(body) = &mut request.params else {
            unreachable!()
        };
        body.supported_versions = Some(IpcVersions {
            min: IPC_PROTOCOL_VERSION,
            max: IPC_PROTOCOL_VERSION + 1,
        });
        let IpcResult::Hello(reply) = exchange(&mut f.connect(), request).await.unwrap() else {
            panic!()
        };
        assert_eq!(reply.protocol_version, IPC_PROTOCOL_VERSION);
        assert_eq!(reply.supported_versions, Some(SUPPORTED_IPC_VERSIONS));
    }

    #[test]
    fn a_verified_proxy_recovers_its_identity_across_pid_changes() {
        let identity = |pid| {
            let peer = VerifiedPeerIdentity {
                os_uid_or_sid: "uid:test".into(),
                peer_pid: Some(pid),
            };
            identify(&peer, hello("codex", pid, IPC_PROTOCOL_VERSION), false)
                .unwrap()
                .0
                .assigned_client_id
        };
        assert_eq!(identity(23), identity(24));
    }

    #[tokio::test]
    async fn activity_is_read_only_scoped_and_does_not_expose_snapshots() {
        use dotools_storage::PluginStore;
        let f = Fixture::new();
        let storage = &f.0.service.storage;
        for client in ["owner", "another"] {
            storage
                .append_audit_log(client, "run_plugin", Some("tea"), &json!({"secret":client}))
                .unwrap();
            let now = chrono::Utc::now();
            storage
                .upsert_operation(&OperationRecord {
                    operation_id: format!("run-{client}"),
                    client_id: client.into(),
                    kind: "run_plugin:tea".into(),
                    status: dotools_protocol::OperationStatus::Failed,
                    summary: Some("secret".into()),
                    result_json: Some(r#"{"secret":true}"#.into()),
                    steps: vec![],
                    error: Some(DomainError::new(ErrorCode::NotFound, "secret")),
                    created_at: now,
                    updated_at: now,
                })
                .unwrap();
        }
        f.0.service.set_mcp_read_only_ui(true).unwrap();
        let IpcPayload::Activity { activity } = f
            .command(
                "owner",
                IpcCommand::GetActivity {
                    plugin_id: Some("tea".into()),
                },
            )
            .await
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(activity.runs.len(), 1);
        assert_eq!(activity.audit.len(), 1);
        assert_eq!(activity.runs[0].operation_id, "run-owner");
        assert_eq!(activity.runs[0].error_code, Some(ErrorCode::NotFound));
        assert!(activity.runs[0].suggestion.is_some());
        assert!(!json!(activity).to_string().contains("secret"));
    }

    #[tokio::test]
    async fn restart_preserves_reminder_ownership_and_grants_across_verified_connections() {
        let f = Fixture::new();
        let mut before = f.connect();
        let IpcResult::Hello(owner) =
            exchange(&mut before, hello("codex", 23, IPC_PROTOCOL_VERSION))
                .await
                .unwrap()
        else {
            panic!()
        };
        f.0.service
            .update_client_grant_field_ui(
                &owner.assigned_client_id,
                crate::ClientGrantField::HistoryRead,
                true,
            )
            .unwrap();
        let create = IpcCommand::CreateReminder {
            title: "tea".into(),
            body: None,
            on_click_url: None,
            schedule: ScheduleSpec::RelativeSeconds { delay_seconds: 600 },
        };
        let IpcResult::Payload(result) =
            exchange(&mut before, JsonRpcRequest::command(meta(), create))
                .await
                .unwrap()
        else {
            panic!()
        };
        let IpcPayload::ReminderMutated { reminder, .. } = *result else {
            panic!()
        };
        drop(before);
        // A fresh temporary proxy with the same label must not inherit data.
        let mut separate = f.connect_as(25);
        let greeting = JsonRpcRequest::hello(
            "other",
            HelloRequest {
                protocol_version: IPC_PROTOCOL_VERSION,
                supported_versions: None,
                client_name: "codex".into(),
                credential: Some(dotools_protocol::SessionCredential([2; 32])),
                client_version: "test".into(),
                pid: 25,
            },
        );
        let IpcResult::Hello(second) = exchange(&mut separate, greeting).await.unwrap() else {
            panic!()
        };
        assert_ne!(second.assigned_client_id, owner.assigned_client_id);
        let IpcResult::Payload(page) = exchange(
            &mut separate,
            JsonRpcRequest::command(
                meta(),
                IpcCommand::ListReminders {
                    limit: None,
                    offset: 0,
                    include_inactive: false,
                },
            ),
        )
        .await
        .unwrap() else {
            panic!()
        };
        assert!(matches!(*page,IpcPayload::Reminders{ref reminders,..} if reminders.is_empty()));
        drop(separate);
        let mut after = f.connect_as(24);
        let IpcResult::Hello(reconnected) =
            exchange(&mut after, hello("codex", 24, IPC_PROTOCOL_VERSION))
                .await
                .unwrap()
        else {
            panic!()
        };
        assert_eq!(owner.assigned_client_id, reconnected.assigned_client_id);
        exchange(
            &mut after,
            JsonRpcRequest::command(meta(), IpcCommand::ListRecentHistory { limit: None }),
        )
        .await
        .unwrap();
        let list = IpcCommand::ListReminders {
            limit: None,
            offset: 0,
            include_inactive: false,
        };
        let IpcResult::Payload(page) = exchange(&mut after, JsonRpcRequest::command(meta(), list))
            .await
            .unwrap()
        else {
            panic!()
        };
        let IpcPayload::Reminders { reminders, .. } = *page else {
            panic!()
        };
        assert_eq!(reminders[0].id, reminder.id);
        let delete = IpcCommand::DeleteReminder {
            reminder_id: reminder.id,
            expected_revision: 1,
        };
        assert_eq!(
            f.command("unrelated", delete.clone())
                .await
                .unwrap_err()
                .code,
            ErrorCode::PermissionDenied
        );
        exchange(&mut after, JsonRpcRequest::command(meta(), delete))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn proxy_capabilities_require_explicit_pairing_and_support_revocation() {
        let f = Fixture::new();
        let service = &f.0.service;
        let request = |credential: Option<u8>| {
            let mut request = hello("codex", 23, IPC_PROTOCOL_VERSION);
            let IpcParams::Hello(body) = &mut request.params else {
                unreachable!()
            };
            body.credential = credential.map(|b| dotools_protocol::SessionCredential([b; 32]));
            request
        };
        let history =
            || JsonRpcRequest::command(meta(), IpcCommand::ListRecentHistory { limit: None });
        let mut io = f.connect();
        assert_eq!(
            exchange(&mut io, request(None)).await.unwrap_err().code,
            ErrorCode::PermissionDenied
        );
        let mut old = f.connect();
        let IpcResult::Hello(owner) = exchange(&mut old, request(Some(1))).await.unwrap() else {
            panic!()
        };
        let id = owner.assigned_client_id;
        service
            .update_client_grant_field_ui(&id, crate::ClientGrantField::HistoryRead, true)
            .unwrap();

        // The PID and label can both match. A different proof must still get
        // an independent principal without the prior session's permissions.
        let mut new = f.connect();
        let IpcResult::Hello(fresh) = exchange(&mut new, request(Some(2))).await.unwrap() else {
            panic!()
        };
        let session = fresh.assigned_client_id;
        assert_ne!(id, session);
        assert_eq!(
            exchange(&mut new, history()).await.unwrap_err().code,
            ErrorCode::PermissionDenied
        );
        let IpcResult::Payload(diagnostics) = exchange(
            &mut new,
            JsonRpcRequest::command(meta(), IpcCommand::GetDiagnostics),
        )
        .await
        .unwrap() else {
            panic!()
        };
        let IpcPayload::Diagnostics { report } = *diagnostics else {
            panic!()
        };
        assert_eq!(report.connected_mcp_clients, std::slice::from_ref(&session));

        let mut other = f.connect();
        let IpcResult::Hello(other) =
            exchange(&mut other, hello("cursor", 23, IPC_PROTOCOL_VERSION))
                .await
                .unwrap()
        else {
            panic!()
        };
        assert!(
            service
                .set_mcp_pairing_ui(&session, &other.assigned_client_id, true)
                .is_err()
        );
        service.set_mcp_pairing_ui(&session, &id, true).unwrap();
        assert!(service.set_mcp_pairing_ui(&id, &session, true).is_err());
        assert_eq!(
            exchange(&mut new, history()).await.unwrap_err().code,
            ErrorCode::PermissionDenied
        );
        let mut linked = f.connect();
        let IpcResult::Hello(reply) = exchange(&mut linked, request(Some(2))).await.unwrap() else {
            panic!()
        };
        assert_eq!(reply.assigned_client_id, id);
        service.set_mcp_read_only_ui(true).unwrap();
        exchange(&mut linked, history()).await.unwrap();
        let mutation = JsonRpcRequest::command(
            meta(),
            IpcCommand::CreatePlugin {
                manifest_json: manifest(),
                as_draft: true,
            },
        );
        assert_eq!(
            exchange(&mut linked, mutation).await.unwrap_err().code,
            ErrorCode::PermissionDenied
        );

        service.set_mcp_pairing_ui(&session, &id, false).unwrap();
        assert_eq!(
            exchange(&mut linked, history()).await.unwrap_err().code,
            ErrorCode::PermissionDenied
        );
        let mut detached = f.connect();
        let IpcResult::Hello(reply) = exchange(&mut detached, request(Some(2))).await.unwrap()
        else {
            panic!()
        };
        assert_eq!(reply.assigned_client_id, session);
        assert_eq!(
            exchange(&mut detached, history()).await.unwrap_err().code,
            ErrorCode::PermissionDenied
        );
        exchange(&mut old, history()).await.unwrap();
    }

    #[tokio::test]
    async fn only_accepted_handshakes_update_the_matching_client_display() {
        let f = Fixture::new();
        let service = &f.0.service;
        let rejected = hello("codex", 999, IPC_PROTOCOL_VERSION);
        assert!(exchange(&mut f.connect(), rejected).await.is_err());
        assert!(service.list_mcp_client_access_ui().unwrap().is_empty());

        async fn connect(f: &Fixture, name: &str) -> String {
            let mut io = f.connect();
            let IpcResult::Hello(reply) = exchange(&mut io, hello(name, 23, IPC_PROTOCOL_VERSION))
                .await
                .unwrap()
            else {
                panic!()
            };
            exchange(&mut io, JsonRpcRequest::command(meta(), IpcCommand::Ping))
                .await
                .unwrap();
            reply.assigned_client_id
        }
        let codex = connect(&f, " codex ").await;
        let cursor = connect(&f, "cursor").await;
        assert_ne!(codex, cursor);
        service
            .update_client_grant_field_ui(&codex, crate::ClientGrantField::HistoryRead, true)
            .unwrap();
        let before = chrono::Utc::now();
        assert_eq!(connect(&f, "codex").await, codex);
        let list = service.list_mcp_client_access_ui().unwrap();
        assert_eq!(list.len(), 2);
        let find = |id: &str| list.iter().find(|row| row.grants.client_id == id).unwrap();
        assert_eq!(find(&codex).display_label.as_deref(), Some("codex"));
        assert!(find(&codex).last_seen_at.unwrap() >= before);
        assert!(find(&codex).grants.allow_history_read);
        assert_eq!(find(&cursor).display_label.as_deref(), Some("cursor"));
        assert!(find(&cursor).last_seen_at.is_some());
        assert!(!find(&cursor).grants.allow_history_read);
    }

    #[tokio::test]
    async fn identity_lookup_failure_replies_to_hello_and_established_session() {
        let fixture = Fixture::new();
        let mut existing = fixture.connect();
        exchange(&mut existing, hello("client", 23, IPC_PROTOCOL_VERSION))
            .await
            .unwrap();

        // Break only the identity lookup in this fixture's temporary database.
        rusqlite::Connection::open(&fixture.0.service.storage.paths().db_path)
            .unwrap()
            .execute_batch("ALTER TABLE host_settings RENAME TO unavailable_settings")
            .unwrap();
        let mut new = fixture.connect();
        for (io, request) in [
            (&mut new, hello("client", 23, IPC_PROTOCOL_VERSION)),
            (
                &mut existing,
                JsonRpcRequest::command(meta(), IpcCommand::Ping),
            ),
        ] {
            // exchange also verifies the response carries the correct frame ID.
            let error = exchange(io, request).await.unwrap_err();
            assert_eq!(error.code, ErrorCode::StorageError);
            assert!(
                !serde_json::to_string(&error)
                    .unwrap()
                    .contains("host_settings")
            );
            let diagnostic = error.storage.unwrap();
            assert!(Uuid::parse_str(&diagnostic.error_id).is_ok());
            assert_eq!(error.message, diagnostic.storage_kind.message());
        }
    }

    #[tokio::test]
    async fn hello_is_mandatory_pid_checked_and_session_bound() {
        let f = Fixture::new();
        for (req, code) in [
            (
                JsonRpcRequest::command(meta(), IpcCommand::Ping),
                ErrorCode::ProtocolMismatch,
            ),
            (hello("client", 23, 999), ErrorCode::ProtocolMismatch),
            (
                hello("client", 24, IPC_PROTOCOL_VERSION),
                ErrorCode::PermissionDenied,
            ),
            (
                hello("  ", 23, IPC_PROTOCOL_VERSION),
                ErrorCode::ValidationFailed,
            ),
        ] {
            assert_eq!(
                exchange(&mut f.connect(), req).await.unwrap_err().code,
                code
            );
        }
        let mut io = f.connect();
        let IpcResult::Hello(reply) = exchange(&mut io, hello("client", 23, IPC_PROTOCOL_VERSION))
            .await
            .unwrap()
        else {
            panic!()
        };
        assert!(reply.assigned_client_id.starts_with("mcp-"));
        let mut bad = meta();
        bad.timeout_ms = Some(0);
        assert_eq!(
            exchange(&mut io, JsonRpcRequest::command(bad, IpcCommand::Ping))
                .await
                .unwrap_err()
                .code,
            ErrorCode::ValidationFailed
        );
        let IpcResult::Payload(payload) =
            exchange(&mut io, JsonRpcRequest::command(meta(), IpcCommand::Ping))
                .await
                .unwrap()
        else {
            panic!()
        };
        assert!(matches!(*payload, IpcPayload::Pong { .. }));
        assert_eq!(
            exchange(&mut io, hello("other", 23, IPC_PROTOCOL_VERSION))
                .await
                .unwrap_err()
                .code,
            ErrorCode::ProtocolMismatch
        );
    }

    #[tokio::test]
    async fn unsupported_notification_links_have_no_side_effects() {
        let f = Fixture::new();
        let link = Some("https://example.org".to_string());
        for cmd in [
            IpcCommand::CreateReminder {
                title: "tea".into(),
                body: None,
                on_click_url: link.clone(),
                schedule: ScheduleSpec::RelativeSeconds { delay_seconds: 1 },
            },
            IpcCommand::SendNotification {
                title: "tea".into(),
                body: "hot".into(),
                on_click_url: link,
            },
        ] {
            assert_eq!(
                f.command("owner", cmd).await.unwrap_err().code,
                ErrorCode::PlatformUnsupported
            );
        }
        assert!(f.0.service.storage.list_reminders(true).unwrap().is_empty());
    }

    #[tokio::test]
    async fn reminder_ownership_is_consistent_for_missing_records_at_both_boundaries() {
        let f = Fixture::new();
        for cmd in [
            IpcCommand::UpdateReminder {
                reminder_id: "missing".into(),
                expected_revision: 1,
                title: Some("changed".into()),
                body: None,
                schedule: None,
            },
            IpcCommand::DeleteReminder {
                reminder_id: "missing".into(),
                expected_revision: 1,
            },
        ] {
            let direct =
                f.0.service
                    .dispatch_ipc_command("owner", &meta(), cmd.clone())
                    .await
                    .unwrap_err();
            let ipc = f.command("owner", cmd).await.unwrap_err();
            assert_eq!(direct.code, ipc.code);
            assert_eq!(ipc.code, ErrorCode::PermissionDenied);
        }
    }

    #[tokio::test]
    async fn reminder_replays_are_private_and_concurrent_retries_create_once() {
        let f = Fixture::new();
        let create = || {
            f.0.clone().dispatch(
                "owner".into(),
                RequestMeta {
                    idempotency_key: Some("same".into()),
                    ..meta()
                },
                IpcCommand::CreateReminder {
                    title: "tea".into(),
                    body: Some("private".into()),
                    on_click_url: None,
                    schedule: ScheduleSpec::RelativeSeconds { delay_seconds: 60 },
                },
                slot(),
            )
        };
        let (a, b) = tokio::join!(create(), create());
        let a = a.unwrap();
        assert_eq!(a, b.unwrap());
        assert!(!json!(a).to_string().contains("private"));
        let IpcPayload::ReminderMutated { reminder, .. } = a else {
            panic!()
        };
        let storage = &f.0.service.storage;
        assert_eq!(storage.list_reminders(true).unwrap().len(), 1);
        assert_eq!(
            storage
                .get_reminder(&reminder.id)
                .unwrap()
                .unwrap()
                .body
                .as_deref(),
            Some("private")
        );
        let change = IpcCommand::UpdateReminder {
            reminder_id: reminder.id,
            expected_revision: 1,
            title: Some("changed".into()),
            body: None,
            schedule: None,
        };
        assert_eq!(
            f.command("other", change.clone()).await.unwrap_err().code,
            ErrorCode::PermissionDenied
        );
        let result = f.command("owner", change).await.unwrap();
        assert!(!json!(result).to_string().contains("private"));
        let IpcPayload::Reminders { occurrences, .. } = f
            .command(
                "owner",
                IpcCommand::ListReminders {
                    limit: None,
                    offset: 0,
                    include_inactive: false,
                },
            )
            .await
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(occurrences.len(), 1);
        assert_eq!(occurrences[0].definition_revision, 2);
    }

    fn manifest() -> String {
        json!({
            "schema_version":1,"api_version":1,"id":"test-plugin","name":"demo","version":"1",
            "runtime":"declarative","triggers":[{"type":"keyword","keywords":["hello"]}],
            "preferences":[{"key":"password","label":"Password","type":"secret","default":"hidden-secret"}],
            "action":{"type":"delay","duration_ms":180}
        }).to_string()
    }

    #[tokio::test]
    async fn creator_and_explicit_reader_receive_only_the_sanitized_manifest() {
        let f = Fixture::new();
        let create = |as_draft| IpcCommand::CreatePlugin {
            manifest_json: manifest(),
            as_draft,
        };
        let draft = f.command("owner", create(true)).await.unwrap();
        assert!(!json!(draft).to_string().contains("hidden-secret"));
        f.command("owner", create(false)).await.unwrap();
        let read = IpcCommand::GetPlugin {
            plugin_id: "test-plugin".into(),
        };
        let own = f.command("owner", read.clone()).await.unwrap();
        let IpcPayload::PluginDetail {
            manifest: Some(ref manifest),
            raw_manifest_json: Some(ref raw),
            ..
        } = own
        else {
            panic!("creator must receive its own manifest")
        };
        assert_eq!(
            serde_json::from_str::<PluginManifest>(raw).unwrap(),
            *manifest
        );
        assert_eq!(manifest.id, "test-plugin");
        assert!(!json!(own).to_string().contains("hidden-secret"));
        assert!(matches!(
            f.command("other", read.clone()).await.unwrap(),
            IpcPayload::PluginDetail {
                manifest: None,
                raw_manifest_json: None,
                ..
            }
        ));
        let mut grants = ClientPrivacyGrants::conservative_default("other");
        grants.allow_plugin_source_read = true;
        f.0.service.set_client_grants_ui(&grants).unwrap();
        let detail = f.command("other", read).await.unwrap();
        assert!(matches!(
            detail,
            IpcPayload::PluginDetail {
                manifest: Some(_),
                raw_manifest_json: Some(_),
                ..
            }
        ));
        assert!(!json!(detail).to_string().contains("hidden-secret"));
        let deleted = f
            .command(
                "owner",
                IpcCommand::DeletePlugin {
                    plugin_id: "test-plugin".into(),
                    expected_revision: 1,
                },
            )
            .await
            .unwrap();
        assert!(matches!(
            deleted,
            IpcPayload::PluginMutated {
                operation_id: None,
                ..
            }
        ));
        assert!(!json!(deleted).to_string().contains("hidden-secret"));
    }

    async fn can_read_source(f: &Fixture, client: &str) -> bool {
        let command = IpcCommand::GetPlugin {
            plugin_id: "test-plugin".into(),
        };
        let IpcPayload::PluginDetail {
            manifest,
            raw_manifest_json,
            ..
        } = f.command(client, command).await.unwrap()
        else {
            panic!("expected plugin detail")
        };
        assert_eq!(manifest.is_some(), raw_manifest_json.is_some());
        manifest.is_some()
    }

    #[tokio::test]
    async fn source_access_tracks_the_content_author_through_edits_and_status_changes() {
        let f = Fixture::new();
        f.command(
            "creator",
            IpcCommand::CreatePlugin {
                manifest_json: manifest(),
                as_draft: false,
            },
        )
        .await
        .unwrap();
        f.command(
            "editor",
            IpcCommand::UpdatePlugin {
                plugin_id: "test-plugin".into(),
                expected_revision: 1,
                draft_id: None,
                manifest_json: manifest().replace("180", "190"),
            },
        )
        .await
        .unwrap();
        assert!(!can_read_source(&f, "creator").await);
        for (expected_revision, enabled) in [(2, false), (3, true)] {
            f.command(
                "creator",
                IpcCommand::TogglePlugin {
                    plugin_id: "test-plugin".into(),
                    enabled,
                    expected_revision,
                },
            )
            .await
            .unwrap();
            assert!(!can_read_source(&f, "creator").await);
        }
        f.command(
            "editor",
            IpcCommand::RestorePlugin {
                plugin_id: "test-plugin".into(),
                expected_revision: 4,
                target_revision: Some(1),
            },
        )
        .await
        .unwrap();
        assert!(can_read_source(&f, "creator").await);
        assert!(!can_read_source(&f, "editor").await);
    }

    #[tokio::test]
    async fn reusing_a_deleted_id_does_not_transfer_source_access_to_older_revisions() {
        let f = Fixture::new();
        f.command(
            "first",
            IpcCommand::CreatePlugin {
                manifest_json: manifest(),
                as_draft: false,
            },
        )
        .await
        .unwrap();
        f.command(
            "first",
            IpcCommand::DeletePlugin {
                plugin_id: "test-plugin".into(),
                expected_revision: 1,
            },
        )
        .await
        .unwrap();
        f.command(
            "next",
            IpcCommand::CreatePlugin {
                manifest_json: manifest().replace("180", "190"),
                as_draft: false,
            },
        )
        .await
        .unwrap();
        assert!(can_read_source(&f, "next").await);
        f.command(
            "next",
            IpcCommand::RestorePlugin {
                plugin_id: "test-plugin".into(),
                expected_revision: 3,
                target_revision: Some(1),
            },
        )
        .await
        .unwrap();
        assert!(!can_read_source(&f, "next").await);
        let mut grants = ClientPrivacyGrants::conservative_default("next");
        grants.allow_plugin_source_read = true;
        f.0.service.set_client_grants_ui(&grants).unwrap();
        assert!(can_read_source(&f, "next").await);
        grants.allow_plugin_source_read = false;
        f.0.service.set_client_grants_ui(&grants).unwrap();
        assert!(!can_read_source(&f, "next").await);
    }

    #[tokio::test(start_paused = true)]
    async fn default_run_deadline_allows_a_long_workflow_within_its_manifest_limit() {
        let f = Fixture::new();
        let workflow = json!({
            "schema_version":1, "api_version":1, "id":"long-workflow", "name":"long",
            "version":"1", "kind":"workflow", "runtime":"declarative",
            "triggers":[{"type":"keyword", "keywords":["long"]}],
            "workflow":{"max_duration_ms": 30000, "steps":[
                {"id":"wait", "action":{"type":"delay", "duration_ms":20000}}
            ]}
        });
        f.command(
            "owner",
            IpcCommand::CreatePlugin {
                manifest_json: workflow.to_string(),
                as_draft: false,
            },
        )
        .await
        .unwrap();
        let result = f
            .command(
                "owner",
                IpcCommand::RunPlugin {
                    plugin_id: "long-workflow".into(),
                    input: None,
                },
            )
            .await
            .unwrap();
        assert!(matches!(
            result,
            IpcPayload::RunResult {
                outcome: dotools_protocol::ExecutionOutcome::Succeeded,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn guidance_handover_returns_only_public_progress_and_warns_about_unrun_steps() {
        let f = Fixture::new();
        let workflow = json!({
            "schema_version":1,"api_version":1,"id":"handover-demo","name":"demo","version":"1","kind":"workflow","runtime":"declarative",
            "triggers":[{"type":"keyword","keywords":["handover-demo"]}],
            "workflow":{"steps":[
                {"id":"first","action":{"type":"prompt_handover","message":"private message 1"}},
                {"id":"second","action":{"type":"prompt_handover","message":"private message 2"}}
            ]}
        });
        let test = f
            .command(
                "owner",
                IpcCommand::TestPlugin {
                    target: dotools_protocol::TestPluginTarget::CandidateJson {
                        manifest_json: workflow.to_string(),
                    },
                    mock_input: None,
                },
            )
            .await
            .unwrap();
        f.command(
            "owner",
            IpcCommand::CreatePlugin {
                manifest_json: workflow.to_string(),
                as_draft: false,
            },
        )
        .await
        .unwrap();
        let result = f
            .command(
                "owner",
                IpcCommand::RunPlugin {
                    plugin_id: "handover-demo".into(),
                    input: None,
                },
            )
            .await
            .unwrap();
        let data = json!(result);
        assert!(!data.to_string().contains("private message"));
        assert_eq!(data["handover"]["step"], 1);
        assert_eq!(data["handover"]["remaining_steps"], 1);
        assert_eq!(data["handover"]["can_resume"], false);
        assert!(data["message"].as_str().unwrap().contains("DoTools"));
        assert!(json!(test).to_string().contains("cannot resume"));
        assert!(!json!(test).to_string().contains("private message"));
    }

    #[tokio::test]
    async fn handover_stays_visible_in_operation_status_without_private_details() {
        let f = Fixture::new();
        let mut candidate: serde_json::Value = serde_json::from_str(&manifest()).unwrap();
        candidate["action"] = json!({"type":"prompt_handover", "message":"private handover note"});
        f.command(
            "owner",
            IpcCommand::CreatePlugin {
                manifest_json: candidate.to_string(),
                as_draft: false,
            },
        )
        .await
        .unwrap();
        let IpcPayload::RunResult {
            operation_id,
            outcome,
            ..
        } = f
            .command(
                "owner",
                IpcCommand::RunPlugin {
                    plugin_id: "test-plugin".into(),
                    input: None,
                },
            )
            .await
            .unwrap()
        else {
            panic!("run result expected")
        };
        assert_eq!(
            outcome,
            dotools_protocol::ExecutionOutcome::HandoverRequired
        );
        let IpcPayload::Operation { operation } = f
            .command(
                "owner",
                IpcCommand::GetOperation {
                    operation_id: operation_id.clone(),
                },
            )
            .await
            .unwrap()
        else {
            panic!("operation expected")
        };
        assert_eq!(json!(operation.status), "handover_required");
        let stored =
            f.0.service
                .storage
                .get_operation(&operation_id)
                .unwrap()
                .unwrap();
        assert!(!json!(stored).to_string().contains("private handover note"));
        let (id, _, _) =
            f.0.service
                .run_plugin_by_id("host_ui", "test-plugin", "")
                .await
                .unwrap();
        let mut local = f.0.service.storage.get_operation(&id).unwrap().unwrap();
        assert!(json!(local).to_string().contains("private handover note"));
        project_operation(&mut local);
        assert!(!json!(local).to_string().contains("private handover note"));
        let logs = f.0.service.get_plugin_logs_redacted("test-plugin", 20);
        assert!(!logs.join(" ").contains("private handover note"));
        let activity =
            f.0.service
                .storage
                .client_activity("host_ui", None)
                .unwrap();
        assert!(
            !json!(activity)
                .to_string()
                .contains("private handover note")
        );
        assert_eq!(json!(operation)["steps"][0]["step_id"], "action");
        assert_eq!(json!(operation)["steps"][0]["attempts"], 1);
        let query = IpcCommand::GetOperation {
            operation_id: operation_id.clone(),
        };
        assert_eq!(
            f.command("other", query).await.unwrap_err().code,
            ErrorCode::PermissionDenied
        );
        assert_eq!(
            f.0.service
                .storage
                .get_operation(&operation_id)
                .unwrap()
                .unwrap()
                .status,
            OperationStatus::HandoverRequired
        );
        assert!(operation.summary.is_none() && operation.result_json.is_none());
        let mut legacy = operation;
        legacy.status = OperationStatus::Succeeded;
        legacy.result_json = Some(
            json!({"outcome":"handover_required","handover_message":"local only"}).to_string(),
        );
        project_operation(&mut legacy);
        assert_eq!(legacy.status, OperationStatus::HandoverRequired);
        assert!(legacy.result_json.is_none());
        let mut failed = stored;
        failed.operation_id = "failed-workflow".into();
        failed.status = OperationStatus::Failed;
        failed.result_json = Some(json!({"steps":[{"step_id":"notify","attempts":2,"outcome":"failed","error_code":"permission_denied","body":"private"}]}).to_string());
        f.0.service.storage.upsert_operation(&failed).unwrap();
        let failure = f
            .command(
                "owner",
                IpcCommand::GetOperation {
                    operation_id: failed.operation_id,
                },
            )
            .await
            .unwrap();
        let projected = json!(failure);
        assert_eq!(
            projected["operation"]["steps"][0]["error_code"],
            "permission_denied"
        );
        assert!(!projected.to_string().contains("private"));
        assert!(
            f.0.service
                .recent_plugin_runs_ui()
                .unwrap()
                .iter()
                .any(|op| op.steps.iter().any(|step| step.step_id == "notify"
                    && step.attempts == 2
                    && step.error_code == Some(ErrorCode::PermissionDenied)))
        );
        assert!(
            f.0.service
                .storage
                .list_pending_operations(Some("owner"))
                .unwrap()
                .is_empty()
        );
        let err = f
            .command("owner", IpcCommand::CancelOperation { operation_id })
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::RevisionConflict);
    }

    #[tokio::test]
    async fn timeout_does_not_strand_an_in_flight_workflow() {
        let f = Fixture::new();
        f.command(
            "owner",
            IpcCommand::CreatePlugin {
                manifest_json: manifest(),
                as_draft: false,
            },
        )
        .await
        .unwrap();
        let err =
            f.0.clone()
                .dispatch(
                    "owner".into(),
                    RequestMeta {
                        timeout_ms: Some(40),
                        ..meta()
                    },
                    IpcCommand::RunPlugin {
                        plugin_id: "test-plugin".into(),
                        input: None,
                    },
                    slot(),
                )
                .await
                .unwrap_err();
        assert_eq!(err.code, ErrorCode::OutcomeUnknown);
        assert!(matches!(
            f.command("other", IpcCommand::Ping).await.unwrap(),
            IpcPayload::Pong { .. }
        ));
        assert!(
            f.0.service
                .search_local("97+3", 2)
                .unwrap()
                .iter()
                .any(|item| item.title == "100")
        );
        let mut launcher = f.0.service.subscribe_launcher_requests();
        f.0.service.request_launcher().unwrap();
        assert!(launcher.has_changed().unwrap());
        launcher.borrow_and_update();
        assert!(matches!(
            f.command(
                "other",
                IpcCommand::ListReminders {
                    limit: None,
                    offset: 0,
                    include_inactive: false
                }
            )
            .await
            .unwrap(),
            IpcPayload::Reminders { .. }
        ));
        let storage = &f.0.service.storage;
        let id = storage.list_pending_operations(Some("owner")).unwrap()[0]
            .operation_id
            .clone();
        timeout(Duration::from_secs(2), async {
            loop {
                if storage.get_operation(&id).unwrap().unwrap().status == OperationStatus::Succeeded
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn history_requires_separate_path_access() {
        let f = Fixture::new();
        let service = &f.0.service;
        for (kind, target, title) in [
            (
                ItemKind::File,
                ItemTarget::File {
                    path: "/private/notes".into(),
                },
                "notes",
            ),
            (
                ItemKind::Application,
                ItemTarget::Application {
                    app_id: "app:demo".into(),
                    path: "/private/Demo.app".into(),
                },
                "Demo",
            ),
        ] {
            let id = ItemId::new(format!("/private/{title}"));
            service
                .storage
                .record_history_launch(&id, kind, title, Some("/private"), &target)
                .unwrap();
        }
        let command = IpcCommand::ListRecentHistory { limit: None };
        let mut grants = ClientPrivacyGrants::conservative_default("reader");
        grants.allow_history_read = true;
        service.set_client_grants_ui(&grants).unwrap();
        let restricted = json!(f.command("reader", command.clone()).await.unwrap()).to_string();
        assert!(restricted.contains("Demo"));
        assert!(!restricted.contains("private") && !restricted.contains("notes"));
        grants.allow_search_files = true;
        service.set_client_grants_ui(&grants).unwrap();
        let mut payload = f.command("reader", command).await.unwrap();
        assert!(json!(payload).to_string().contains("/private/notes"));
        grants.allow_history_read = false;
        assert_eq!(
            project(&mut payload, &grants).unwrap_err().code,
            ErrorCode::PermissionDenied
        );
    }

    #[tokio::test]
    async fn hidden_file_matches_never_consume_the_approved_application_limit() {
        let f = Fixture::new();
        let svc = &f.0.service;
        let dir = svc.storage.paths().root.join("documents");
        std::fs::create_dir(&dir).unwrap();
        for n in 0..125 {
            std::fs::write(dir.join(format!("Report {n}.pdf")), []).unwrap();
        }
        svc.scan_user_directory(&dir).unwrap();
        svc.index_discovered_apps(&[DiscoveredApp {
            app_id: "app:report".into(),
            name: "Create Report".into(),
            localized_name: None,
            path: "/private/Report.app".into(),
            icon: None,
        }])
        .unwrap();
        let search = || IpcCommand::SearchItems {
            query: "report".into(),
            limit: Some(1),
        };
        for history in [false, true] {
            let mut grants = ClientPrivacyGrants::conservative_default("client");
            grants.allow_history_read = history;
            svc.set_client_grants_ui(&grants).unwrap();
            let IpcPayload::SearchResults { items } = f.command("client", search()).await.unwrap()
            else {
                panic!()
            };
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].title, "Create Report");
            assert!(items[0].source_hint.is_none());
        }
    }

    #[tokio::test]
    async fn hides_application_paths_and_blocks_unsafe_input_before_dispatch() {
        let f = Fixture::new();
        f.0.service
            .index_discovered_apps(&[DiscoveredApp {
                app_id: "app:demo".into(),
                name: "Demo".into(),
                localized_name: None,
                path: "/private/User/Demo.app".into(),
                icon: Some("/private/icon".into()),
            }])
            .unwrap();
        let search = |query: String| IpcCommand::SearchItems { query, limit: None };
        let hits = f.command("client", search("Demo".into())).await.unwrap();
        assert!(json!(hits).to_string().contains("Demo"));
        assert!(!json!(hits).to_string().contains("/private"));
        assert_eq!(
            f.command("client", search("-".repeat(4096)))
                .await
                .unwrap_err()
                .code,
            ErrorCode::PayloadTooLarge
        );
        let unsafe_notification = IpcCommand::SendNotification {
            title: "test".into(),
            body: "test".into(),
            on_click_url: Some("file:///tmp/private".into()),
        };
        assert_eq!(
            f.command("client", unsafe_notification)
                .await
                .unwrap_err()
                .code,
            ErrorCode::ValidationFailed
        );
    }
}
