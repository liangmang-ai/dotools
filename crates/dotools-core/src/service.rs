use crate::builtins::evaluate_instant_builtins;
use crate::reminders::ReminderService;
use chrono::Utc;
use dotools_platform::{
    ClipboardBackend, DiscoveredApp, ForegroundWindowIdentity, NoopPlatformSearch,
    NotificationBackend, OsClipboardBackend, OsNotificationBackend, OsPlatformActions,
    PasteOutcome, PlatformActions, PlatformSearch, discover_installed_apps,
};
use dotools_plugin::{
    ApprovalPreview, MutationContext, PlatformActionSink, PluginManager, TriggerBindings,
    WorkflowExecutor,
};
use dotools_protocol::{
    ActionExecutionResult, ActionSpec, ApprovalRecord, ClientPrivacyGrants, ClipboardEntry,
    ClipboardPolicy, DiagnosticReport, DomainError, DomainResult, ErrorCode, ExecutionOutcome,
    HistoryEntry, IpcCommand, IpcPayload, ItemKind, ItemTarget, OperationRecord, OperationStatus,
    PLUGIN_JSON_SCHEMA_2020_12, PinnedItem, PlatformTarget, PluginManifest, PluginRecord,
    PluginStatus, RequestMeta, SearchItem, sha256_hex,
};
use dotools_search::{IndexConfig, SearchIndex, SearchSession};
use dotools_storage::{PluginStore, Storage};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::watch;
use uuid::Uuid;

pub const HOST_VERSION: &str = env!("CARGO_PKG_VERSION");
const WORKER_REQUEST_ID: &str = "host-js-1";

/// Single authoritative DoTools host service (PRD §11.1 & §13.1).
/// All UI, MCP IPC, and CLI state mutations go through `AppService`.
pub struct AppService {
    pub storage: Storage,
    pub safe_mode: bool,
    pub plugins: PluginManager,
    pub executor: WorkflowExecutor,
    pub reminders: ReminderService,
    pub search_index: Arc<RwLock<SearchIndex>>,
    pub platform_actions: Arc<dyn PlatformActions>,
    pub platform_search: Arc<dyn PlatformSearch>,
    pub notifier: Arc<dyn NotificationBackend>,
    pub clipboard: Arc<dyn ClipboardBackend>,
    clipboard_policy: RwLock<ClipboardPolicy>,
    active_cancellations: Mutex<HashMap<String, watch::Sender<bool>>>,
    plugin_logs: Mutex<HashMap<String, Vec<String>>>,
    hotkey_registered: RwLock<bool>,
    indexed_apps_count: RwLock<usize>,
}

impl AppService {
    pub fn open_default(data_root: impl AsRef<Path>, safe_mode: bool) -> DomainResult<Arc<Self>> {
        let storage = Storage::open(data_root)?;
        Self::with_backends(
            storage,
            safe_mode,
            Arc::new(OsPlatformActions),
            Arc::new(NoopPlatformSearch),
            Arc::new(OsNotificationBackend),
            Arc::new(OsClipboardBackend),
        )
    }

    pub fn with_backends(
        storage: Storage,
        safe_mode: bool,
        platform_actions: Arc<dyn PlatformActions>,
        platform_search: Arc<dyn PlatformSearch>,
        notifier: Arc<dyn NotificationBackend>,
        clipboard: Arc<dyn ClipboardBackend>,
    ) -> DomainResult<Arc<Self>> {
        let store_arc: Arc<dyn PluginStore> = Arc::new(storage.clone());
        let mut reserved = TriggerBindings::default();
        reserved.reserve_keyword("dotools");
        reserved.reserve_keyword("settings");
        reserved.reserve_keyword("clipboard");
        reserved.reserve_keyword("reminders");

        let plugins = PluginManager::new(store_arc).with_bindings(reserved);
        let _ = plugins.reconcile_approvals_internal();
        let _ = storage.recover_interrupted_operations();

        let sink = Arc::new(PlatformActionSink::new(
            platform_actions.clone(),
            notifier.clone(),
            clipboard.clone(),
        ));
        let platform_target = PlatformTarget::current().unwrap_or(PlatformTarget::Macos);
        let executor = WorkflowExecutor::new(sink, platform_target);
        let reminders = ReminderService::new(storage.clone(), notifier.clone());

        let search_index = Arc::new(RwLock::new(SearchIndex::new(IndexConfig::default())));

        let svc = Arc::new(Self {
            storage,
            safe_mode,
            plugins,
            executor,
            reminders,
            search_index,
            platform_actions,
            platform_search,
            notifier,
            clipboard,
            clipboard_policy: RwLock::new(ClipboardPolicy::default()),
            active_cancellations: Mutex::new(HashMap::new()),
            plugin_logs: Mutex::new(HashMap::new()),
            hotkey_registered: RwLock::new(false),
            indexed_apps_count: RwLock::new(0),
        });

        svc.refresh_index_from_storage()?;
        Ok(svc)
    }

    /// Rebuilds in-memory Tier-1 index from history, pins, and active plugins (skipped in safe mode).
    /// Also filters out history/pins referencing deleted or disabled plugins (P1-05).
    pub fn refresh_index_from_storage(&self) -> DomainResult<()> {
        let mut history = self.storage.list_recent_history(200)?;
        let mut pins = self.storage.list_pinned_items()?;

        let active_plugins = if self.safe_mode {
            Vec::new()
        } else {
            self.plugins
                .list_plugins(None, Some(PluginStatus::Active), None)?
        };
        let active_ids: std::collections::HashSet<String> =
            active_plugins.iter().map(|p| p.id.clone()).collect();

        let keep_target = |kind: ItemKind, target: &ItemTarget| -> bool {
            let is_plugin_item = matches!(
                kind,
                ItemKind::Plugin | ItemKind::Shortcut | ItemKind::Workflow
            );
            if self.safe_mode && is_plugin_item {
                return false;
            }
            if let ItemTarget::Plugin { plugin_id } = target {
                return active_ids.contains(plugin_id);
            }
            true
        };
        history.retain(|h| keep_target(h.kind, &h.target));
        pins.retain(|p| keep_target(p.kind, &p.target));

        let mut idx = self
            .search_index
            .write()
            .map_err(|_| DomainError::new(ErrorCode::Internal, "search index lock poisoned"))?;
        idx.clear_plugins();
        idx.set_recent(&history, &pins);

        if !self.safe_mode {
            for rec in active_plugins {
                if let Ok(manifest) = self.plugins.current_manifest(&rec) {
                    idx.index_plugin(&manifest);
                }
            }
        }
        Ok(())
    }

    /// Indexes discovered OS applications into Tier-1 search index (run off UI thread).
    pub fn index_discovered_apps(&self, apps: &[DiscoveredApp]) -> DomainResult<usize> {
        let mut idx = self
            .search_index
            .write()
            .map_err(|_| DomainError::new(ErrorCode::Internal, "search index lock poisoned"))?;
        for app in apps {
            idx.index_app(app);
        }
        if let Ok(mut cnt) = self.indexed_apps_count.write() {
            *cnt = apps.len();
        }
        Ok(apps.len())
    }

    pub fn scan_os_apps(&self) -> DomainResult<usize> {
        let apps = discover_installed_apps();
        self.index_discovered_apps(&apps)
    }

    pub fn scan_user_directory(&self, dir: &Path) -> DomainResult<usize> {
        let mut idx = self
            .search_index
            .write()
            .map_err(|_| DomainError::new(ErrorCode::Internal, "search index lock poisoned"))?;
        let report = idx.scan_directory(dir).map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("directory scan failed: {e}"),
            )
        })?;
        Ok(report.indexed)
    }

    pub fn set_hotkey_registered(&self, ok: bool) {
        if let Ok(mut flag) = self.hotkey_registered.write() {
            *flag = ok;
        }
    }

    pub fn new_search_session(&self) -> SearchSession {
        SearchSession::new(self.platform_search.clone())
    }

    /// Synchronous Tier-1 search combining built-in instant calculators/DevTools with indexed results.
    pub fn search_local(&self, query: &str, limit: usize) -> DomainResult<Vec<SearchItem>> {
        self.search_local_with_history(query, limit, true)
    }

    /// Tier-1 search with explicit history isolation (`include_history = false` prevents
    /// any history frecency, pin weighting, or history-only item leakage — P0-07).
    pub fn search_local_with_history(
        &self,
        query: &str,
        limit: usize,
        include_history: bool,
    ) -> DomainResult<Vec<SearchItem>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut results = evaluate_instant_builtins(query);
        results.truncate(limit);
        let idx = self
            .search_index
            .read()
            .map_err(|_| DomainError::new(ErrorCode::Internal, "search index lock poisoned"))?;
        let remaining = limit.saturating_sub(results.len());
        if remaining > 0 {
            if include_history {
                results.extend(idx.search(query, remaining));
            } else {
                results.extend(idx.search_without_history(query, remaining));
            }
        }
        Ok(results)
    }

    /// Activates a selected launcher item from the native UI and records history ONLY on success (PRD §7.2).
    pub async fn activate_ui_item(
        &self,
        item: &SearchItem,
        input: &str,
        privacy_mode: bool,
    ) -> DomainResult<ActionExecutionResult> {
        let result = match &item.primary_action {
            ActionSpec::OpenUrl { url } => {
                self.platform_actions.open_url(url)?;
                ActionExecutionResult {
                    outcome: ExecutionOutcome::Succeeded,
                    message: format!("Opened URL {url}"),
                    operation_id: None,
                }
            }
            ActionSpec::OpenPath { path } => {
                self.platform_actions.open_path(path)?;
                ActionExecutionResult {
                    outcome: ExecutionOutcome::Succeeded,
                    message: format!("Opened {path}"),
                    operation_id: None,
                }
            }
            ActionSpec::LaunchApp { app_id, args, .. } => {
                self.platform_actions.launch_app(app_id, args)?;
                ActionExecutionResult {
                    outcome: ExecutionOutcome::Succeeded,
                    message: format!("Launched {app_id}"),
                    operation_id: None,
                }
            }
            ActionSpec::ClipboardSet { text } => {
                self.clipboard.write_text(text)?;
                ActionExecutionResult {
                    outcome: ExecutionOutcome::Succeeded,
                    message: "Copied to clipboard".into(),
                    operation_id: None,
                }
            }
            ActionSpec::RunPlugin {
                plugin_id,
                input: preset,
            } => {
                let effective_input = preset.as_deref().unwrap_or(input);
                let (op_id, outcome, message) = self
                    .run_plugin_by_id("host_ui", plugin_id, effective_input)
                    .await?;
                ActionExecutionResult {
                    outcome,
                    message,
                    operation_id: Some(op_id),
                }
            }
            ActionSpec::Notify { title, body } => {
                let receipt = self.notifier.send_now(title, body, None).await?;
                let outcome = match receipt.status {
                    dotools_protocol::OccurrenceStatus::Submitted
                    | dotools_protocol::OccurrenceStatus::Delivered => ExecutionOutcome::Succeeded,
                    _ => ExecutionOutcome::Failed,
                };
                ActionExecutionResult {
                    outcome,
                    message: format!("Notification status: {:?}", receipt.status),
                    operation_id: None,
                }
            }
            other => {
                return Err(DomainError::new(
                    ErrorCode::ValidationFailed,
                    format!("unsupported direct primary action: {other:?}"),
                ));
            }
        };

        // P0-07: Never persist dynamic built-in command outputs (UUID/timestamp/calculator) into history.
        if result.outcome == ExecutionOutcome::Succeeded
            && !privacy_mode
            && !matches!(
                item.kind,
                ItemKind::Clipboard
                    | ItemKind::Reminder
                    | ItemKind::Calculator
                    | ItemKind::BuiltinCommand
            )
        {
            let _ = self.storage.record_history_launch(
                &item.id,
                item.kind,
                &item.title,
                item.subtitle.as_deref(),
                &item.target,
            );
            if let Ok(mut idx) = self.search_index.write() {
                idx.record_execution(item, ExecutionOutcome::Succeeded, false);
            }
        }

        Ok(result)
    }

    // --- Clipboard Policy & Safe Paste ---

    pub fn clipboard_policy(&self) -> ClipboardPolicy {
        self.clipboard_policy
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn set_clipboard_policy(&self, policy: ClipboardPolicy) -> DomainResult<()> {
        if let Ok(mut guard) = self.clipboard_policy.write() {
            *guard = policy.clone();
        }
        let _ = self.storage.prune_expired_clipboard(&policy);
        Ok(())
    }

    pub fn poll_clipboard_once(&self) -> DomainResult<Option<ClipboardEntry>> {
        let policy = self.clipboard_policy();
        if !policy.enabled || policy.paused {
            return Ok(None);
        }
        if self.clipboard.has_sensitive_exclusion_marker() {
            return Ok(None);
        }
        let source_app = self
            .clipboard
            .capture_foreground_window()
            .map(|f| f.app_name);
        let Some(text) = self.clipboard.read_text()? else {
            return Ok(None);
        };
        // P0-01: Re-check policy right before committing in case user disabled/paused during OS read
        let fresh_policy = self.clipboard_policy();
        if !fresh_policy.enabled || fresh_policy.paused {
            return Ok(None);
        }
        self.storage
            .record_text_clipboard(&fresh_policy, &text, source_app)
    }

    pub fn paste_clipboard_entry_safely(
        &self,
        entry: &ClipboardEntry,
        expected_target: Option<&ForegroundWindowIdentity>,
    ) -> DomainResult<PasteOutcome> {
        let text = entry.text_content.as_deref().ok_or_else(|| {
            DomainError::new(
                ErrorCode::ValidationFailed,
                "image clipboard pasting requires image bytes",
            )
        })?;
        self.clipboard.verify_and_paste(text, expected_target)
    }

    // --- Host-UI-only Approval & Governance APIs (NEVER exposed to public IPC) ---

    pub fn list_pending_approvals_ui(&self) -> DomainResult<Vec<ApprovalRecord>> {
        self.storage.list_pending_approvals()
    }

    pub fn preview_approval_ui(&self, operation_id: &str) -> DomainResult<ApprovalPreview> {
        self.plugins.approval_preview_internal(operation_id)
    }

    pub fn decide_approval_ui(
        &self,
        operation_id: &str,
        approve: bool,
    ) -> DomainResult<OperationRecord> {
        let op = self
            .plugins
            .decide_approval_internal(operation_id, approve)?;
        let _ = self.refresh_index_from_storage();
        Ok(op)
    }

    pub fn set_plugin_locked_ui(
        &self,
        plugin_id: &str,
        locked: bool,
    ) -> DomainResult<PluginRecord> {
        self.plugins.set_plugin_locked_internal(plugin_id, locked)
    }

    pub fn set_client_grants_ui(&self, grants: &ClientPrivacyGrants) -> DomainResult<()> {
        self.storage.save_client_grants(grants)
    }

    /// Native host-UI entrypoint for creating a brand-new low-risk local User shortcut
    /// (refuses overwriting existing plugin IDs and enforces reserved/active keyword conflict checks).
    pub fn create_local_shortcut_ui(&self, manifest_json: &str) -> DomainResult<PluginRecord> {
        let record = self.plugins.create_local_shortcut_internal(manifest_json)?;
        let _ = self.refresh_index_from_storage();
        Ok(record)
    }

    // --- Plugin Execution & Logs ---

    pub async fn run_plugin_by_id(
        &self,
        actor_client_id: &str,
        plugin_id: &str,
        input: &str,
    ) -> DomainResult<(String, ExecutionOutcome, String)> {
        if self.safe_mode {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "third-party plugins are disabled in Safe Mode",
            ));
        }
        // P0-03: Bind ONE immutable `(record, manifest)` snapshot before risk check and execution (eliminates TOCTOU).
        let (record, manifest) = self.plugins.execution_snapshot(plugin_id)?;
        if actor_client_id != "host_ui"
            && manifest
                .permissions
                .iter()
                .any(dotools_protocol::Permission::is_high_risk)
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "high-risk plugin execution via MCP requires interactive host UI confirmation",
            ));
        }

        let op_id = Uuid::new_v4().to_string();
        let now = Utc::now();
        // P1-06: Register cancellation channel BEFORE persisting Running status so immediate cancel works.
        let (cancel_tx, cancel_rx) = watch::channel(false);
        if let Ok(mut map) = self.active_cancellations.lock() {
            map.insert(op_id.clone(), cancel_tx);
        }

        let running_op = OperationRecord {
            operation_id: op_id.clone(),
            client_id: actor_client_id.to_string(),
            kind: format!("run_plugin:{plugin_id}"),
            status: OperationStatus::Running,
            summary: Some(format!("Running plugin `{plugin_id}`")),
            result_json: None,
            error: None,
            created_at: now,
            updated_at: now,
        };
        if let Err(e) = self.storage.upsert_operation(&running_op) {
            if let Ok(mut map) = self.active_cancellations.lock() {
                map.remove(&op_id);
            }
            return Err(e);
        }

        // P1-07 & P0-03: Execute L2 QuickJS strictly on the bound `active_revision` inside isolated worker subprocess.
        if manifest.runtime == dotools_protocol::PluginRuntime::Js {
            let js_res = self
                .execute_js_plugin(&manifest, record.active_revision, input, cancel_rx)
                .await;
            if let Ok(mut map) = self.active_cancellations.lock() {
                map.remove(&op_id);
            }
            return match js_res {
                Ok(view) => {
                    let msg = match &view {
                        dotools_protocol::ViewSpec::Detail { title, body, .. } => {
                            format!("{title}: {body}")
                        }
                        dotools_protocol::ViewSpec::List { title, items, .. } => format!(
                            "{} ({} items)",
                            title.as_deref().unwrap_or(&manifest.name),
                            items.len()
                        ),
                        _ => format!("rendered view for `{}`", manifest.id),
                    };
                    let finished = OperationRecord {
                        status: OperationStatus::Succeeded,
                        summary: Some(msg.clone()),
                        result_json: serde_json::to_string(&view).ok(),
                        updated_at: Utc::now(),
                        ..running_op
                    };
                    let _ = self.storage.upsert_operation(&finished);
                    Ok((op_id, ExecutionOutcome::Succeeded, msg))
                }
                Err(err) => {
                    let finished = OperationRecord {
                        status: OperationStatus::Failed,
                        summary: Some(err.message.clone()),
                        error: Some(err.clone()),
                        updated_at: Utc::now(),
                        ..running_op
                    };
                    let _ = self.storage.upsert_operation(&finished);
                    Err(err)
                }
            };
        }

        let exec_res = self
            .executor
            .execute(&manifest, &manifest.permissions, input, cancel_rx)
            .await;

        if let Ok(mut map) = self.active_cancellations.lock() {
            map.remove(&op_id);
        }

        match exec_res {
            Ok(report) => {
                let summary_msg = report.handover_message.clone().unwrap_or_else(|| {
                    format!(
                        "workflow finished with outcome {:?} ({} steps)",
                        report.outcome,
                        report.steps.len()
                    )
                });
                self.append_plugin_log(
                    plugin_id,
                    format!(
                        "[{}] outcome={:?} steps={} msg={}",
                        Utc::now().to_rfc3339(),
                        report.outcome,
                        report.steps.len(),
                        summary_msg
                    ),
                );
                let final_status = match report.outcome {
                    ExecutionOutcome::Succeeded | ExecutionOutcome::HandoverRequired => {
                        OperationStatus::Succeeded
                    }
                    ExecutionOutcome::Cancelled => OperationStatus::Cancelled,
                    ExecutionOutcome::OutcomeUnknown => OperationStatus::OutcomeUnknown,
                    ExecutionOutcome::Failed => OperationStatus::Failed,
                };
                let finished = OperationRecord {
                    status: final_status,
                    summary: Some(summary_msg.clone()),
                    result_json: Some(
                        serde_json::json!({
                            "outcome": report.outcome,
                            "steps_count": report.steps.len(),
                            "handover_message": report.handover_message,
                        })
                        .to_string(),
                    ),
                    updated_at: Utc::now(),
                    ..running_op
                };
                let _ = self.storage.upsert_operation(&finished);
                Ok((op_id, report.outcome, summary_msg))
            }
            Err(err) => {
                self.append_plugin_log(
                    plugin_id,
                    format!("[{}] error={}", Utc::now().to_rfc3339(), err.message),
                );
                let failed = OperationRecord {
                    status: OperationStatus::Failed,
                    summary: Some(err.message.clone()),
                    error: Some(err.clone()),
                    updated_at: Utc::now(),
                    ..running_op
                };
                let _ = self.storage.upsert_operation(&failed);
                Err(err)
            }
        }
    }

    fn append_plugin_log(&self, plugin_id: &str, line: String) {
        if let Ok(mut logs) = self.plugin_logs.lock() {
            let entry = logs.entry(plugin_id.to_string()).or_default();
            entry.push(redact_log_line(&line));
            if entry.len() > 200 {
                let overflow = entry.len() - 200;
                entry.drain(0..overflow);
            }
        }
    }

    pub fn get_plugin_logs_redacted(&self, plugin_id: &str, limit: usize) -> Vec<String> {
        let Ok(logs) = self.plugin_logs.lock() else {
            return Vec::new();
        };
        let Some(lines) = logs.get(plugin_id) else {
            return Vec::new();
        };
        let start = lines.len().saturating_sub(limit);
        lines[start..].to_vec()
    }

    // --- Authoritative IPC Command Dispatcher with Global Privacy Enforcement (PRD §12.2) ---

    pub async fn dispatch_ipc_command(
        &self,
        authenticated_client_id: &str,
        meta: &RequestMeta,
        command: IpcCommand,
    ) -> DomainResult<IpcPayload> {
        let grants = self
            .storage
            .get_or_create_client_grants(authenticated_client_id)?;
        let ctx = MutationContext {
            client_id: authenticated_client_id,
            idempotency_key: meta.idempotency_key.as_deref(),
        };

        match command {
            IpcCommand::Ping => Ok(IpcPayload::Pong {
                host_version: HOST_VERSION.to_string(),
            }),
            IpcCommand::GetPluginSchema => Ok(IpcPayload::Schema {
                json_schema: PLUGIN_JSON_SCHEMA_2020_12.to_string(),
            }),
            IpcCommand::ListPlugins {
                runtime,
                status,
                keyword,
            } => {
                let plugins = self
                    .plugins
                    .list_plugins(runtime, status, keyword.as_deref())?;
                Ok(IpcPayload::Plugins { plugins })
            }
            IpcCommand::GetPlugin { plugin_id } => {
                let record = self.plugins.get_plugin(&plugin_id)?;
                // Enforce PRD §12.2: only expose plugin source/manifest when client holds grant
                // or is the original creator of this AI-created plugin.
                let can_read_source = grants.allow_plugin_source_read
                    || record.created_by_client.as_deref() == Some(authenticated_client_id);
                let (manifest, raw) = if can_read_source {
                    let m = self.plugins.current_manifest(&record)?;
                    let r = serde_json::to_string_pretty(&m).ok();
                    (Some(m), r)
                } else {
                    (None, None)
                };
                Ok(IpcPayload::PluginDetail {
                    record,
                    manifest,
                    raw_manifest_json: raw,
                })
            }
            IpcCommand::CreatePlugin {
                manifest_json,
                as_draft,
            } => {
                let payload = self.plugins.create_plugin(ctx, &manifest_json, as_draft)?;
                let _ = self.refresh_index_from_storage();
                Ok(payload)
            }
            IpcCommand::UpdatePlugin {
                plugin_id,
                manifest_json,
                expected_revision,
                draft_id,
            } => {
                let payload = self.plugins.update_plugin(
                    ctx,
                    &plugin_id,
                    &manifest_json,
                    expected_revision,
                    draft_id.as_deref(),
                )?;
                let _ = self.refresh_index_from_storage();
                Ok(payload)
            }
            IpcCommand::CommitDraft {
                draft_id,
                expected_draft_revision,
            } => {
                let payload = self
                    .plugins
                    .commit_draft(ctx, &draft_id, expected_draft_revision)?;
                let _ = self.refresh_index_from_storage();
                Ok(payload)
            }
            IpcCommand::TogglePlugin {
                plugin_id,
                enabled,
                expected_revision,
            } => {
                let payload =
                    self.plugins
                        .toggle_plugin(ctx, &plugin_id, enabled, expected_revision)?;
                let _ = self.refresh_index_from_storage();
                Ok(payload)
            }
            IpcCommand::DeletePlugin {
                plugin_id,
                expected_revision,
            } => {
                let payload = self
                    .plugins
                    .delete_plugin(ctx, &plugin_id, expected_revision)?;
                let _ = self.refresh_index_from_storage();
                Ok(payload)
            }
            IpcCommand::RestorePlugin {
                plugin_id,
                expected_revision,
                target_revision,
            } => {
                let payload = self.plugins.restore_plugin(
                    ctx,
                    &plugin_id,
                    expected_revision,
                    target_revision,
                )?;
                let _ = self.refresh_index_from_storage();
                Ok(payload)
            }
            IpcCommand::TestPlugin { target, mock_input } => {
                let result = self
                    .plugins
                    .test_plugin(authenticated_client_id, target, mock_input.as_deref())
                    .await?;
                Ok(IpcPayload::TestResult { result })
            }
            IpcCommand::RunPlugin { plugin_id, input } => {
                let (operation_id, outcome, message) = self
                    .run_plugin_by_id(
                        authenticated_client_id,
                        &plugin_id,
                        input.as_deref().unwrap_or(""),
                    )
                    .await?;
                Ok(IpcPayload::RunResult {
                    operation_id,
                    outcome,
                    message,
                })
            }
            IpcCommand::GetPluginLogs { plugin_id, limit } => {
                let lines = self.get_plugin_logs_redacted(&plugin_id, limit.unwrap_or(50));
                Ok(IpcPayload::Logs { lines })
            }
            IpcCommand::GetOperation { operation_id } => {
                let op = self.storage.get_operation(&operation_id)?.ok_or_else(|| {
                    DomainError::new(
                        ErrorCode::NotFound,
                        format!("operation `{operation_id}` not found"),
                    )
                })?;
                if op.client_id != authenticated_client_id {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "cannot inspect another client's operation",
                    ));
                }
                Ok(IpcPayload::Operation { operation: op })
            }
            IpcCommand::ListPendingOperations => {
                let operations = self
                    .storage
                    .list_pending_operations(Some(authenticated_client_id))?;
                Ok(IpcPayload::Operations { operations })
            }
            IpcCommand::CancelOperation { operation_id } => {
                // P0-02: Atomically cancel operation AND any pending approval in one IMMEDIATE transaction.
                let updated = self
                    .storage
                    .cancel_operation_and_approval(&operation_id, authenticated_client_id)?;
                if let Ok(mut map) = self.active_cancellations.lock()
                    && let Some(tx) = map.remove(&operation_id)
                {
                    let _ = tx.send(true);
                }
                Ok(IpcPayload::Operation { operation: updated })
            }
            IpcCommand::ListReminders { include_inactive } => {
                if !grants.allow_reminders_summary_read {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "client is not authorized to read reminders",
                    ));
                }
                let (mut reminders, occurrences, permission_status) =
                    self.reminders.list_reminders(include_inactive).await?;
                if !grants.allow_reminders_body_read {
                    for r in &mut reminders {
                        r.body = None;
                    }
                }
                Ok(IpcPayload::Reminders {
                    reminders,
                    occurrences,
                    permission_status,
                })
            }
            IpcCommand::CreateReminder {
                title,
                body,
                schedule,
                on_click_url,
            } => {
                if !grants.allow_reminders_write {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "client is not authorized to create reminders",
                    ));
                }
                let req_hash = sha256_hex(
                    serde_json::json!({
                        "op": "create_reminder",
                        "title": title,
                        "body": body,
                        "schedule": schedule,
                        "on_click_url": on_click_url,
                    })
                    .to_string()
                    .as_bytes(),
                );
                // P1-01: Atomic single-transaction idempotent create
                let (mut reminder, occurrence, permission_status) = self
                    .reminders
                    .create_reminder_idempotent(
                        Some(authenticated_client_id.to_string()),
                        meta.idempotency_key.as_deref(),
                        Some(&req_hash),
                        title,
                        body,
                        schedule,
                        on_click_url,
                    )
                    .await?;
                if !grants.allow_reminders_body_read {
                    reminder.body = None;
                }
                Ok(IpcPayload::ReminderMutated {
                    reminder,
                    occurrence,
                    permission_status,
                })
            }
            IpcCommand::UpdateReminder {
                reminder_id,
                expected_revision,
                title,
                body,
                schedule,
            } => {
                if !grants.allow_reminders_write {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "client is not authorized to update reminders",
                    ));
                }
                // P0-03: Enforce ownership before mutating another client's or user's reminder
                let existing = self.storage.get_reminder(&reminder_id)?.ok_or_else(|| {
                    DomainError::new(
                        ErrorCode::NotFound,
                        format!("reminder `{reminder_id}` not found"),
                    )
                })?;
                if existing.created_by_client.as_deref() != Some(authenticated_client_id) {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "cannot modify a reminder created by another client or user without approval",
                    ));
                }
                let (mut reminder, occurrence, permission_status) = self
                    .reminders
                    .update_reminder(&reminder_id, expected_revision, title, body, schedule)
                    .await?;
                if !grants.allow_reminders_body_read {
                    reminder.body = None;
                }
                Ok(IpcPayload::ReminderMutated {
                    reminder,
                    occurrence,
                    permission_status,
                })
            }
            IpcCommand::DeleteReminder {
                reminder_id,
                expected_revision,
            } => {
                if !grants.allow_reminders_write {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "client is not authorized to delete reminders",
                    ));
                }
                let existing = self.storage.get_reminder(&reminder_id)?.ok_or_else(|| {
                    DomainError::new(
                        ErrorCode::NotFound,
                        format!("reminder `{reminder_id}` not found"),
                    )
                })?;
                if existing.created_by_client.as_deref() != Some(authenticated_client_id) {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "cannot delete a reminder created by another client or user without approval",
                    ));
                }
                self.reminders
                    .delete_reminder(&reminder_id, expected_revision)?;
                Ok(IpcPayload::ReminderDeleted { reminder_id })
            }
            IpcCommand::SendNotification {
                title,
                body,
                on_click_url,
            } => {
                if !grants.allow_reminders_write {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "client is not authorized to send system notifications",
                    ));
                }
                if title.trim().is_empty() {
                    return Err(DomainError::new(
                        ErrorCode::ValidationFailed,
                        "notification title cannot be empty",
                    ));
                }
                if let Some(ref u) = on_click_url {
                    let parsed = url::Url::parse(u).map_err(|e| {
                        DomainError::new(ErrorCode::ValidationFailed, format!("invalid URL: {e}"))
                    })?;
                    if parsed.scheme() != "https" {
                        return Err(DomainError::new(
                            ErrorCode::PermissionDenied,
                            "notification on_click_url only allows https:// URLs",
                        ));
                    }
                }
                let receipt = self
                    .notifier
                    .send_now(&title, &body, on_click_url.as_deref())
                    .await?;
                Ok(IpcPayload::NotificationSent {
                    status: receipt.status,
                    permission_status: receipt.permission_status,
                })
            }
            IpcCommand::SearchItems { query, limit } => {
                // Prevent empty-query history leakage when allow_history_read is false (PRD §12.2)
                if query.trim().is_empty() && !grants.allow_history_read {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "empty search returns recent history which requires `allow_history_read` grant",
                    ));
                }
                let req_limit = limit.unwrap_or(20);
                // P0-07 & P1-07: Isolate history/pin weights at recall & ranking time AND over-fetch before filtering
                let raw = self.search_local_with_history(
                    &query,
                    req_limit.saturating_mul(4).max(100),
                    grants.allow_history_read,
                )?;
                let filtered = raw
                    .into_iter()
                    .filter(|item| match item.kind {
                        ItemKind::Application => grants.allow_search_apps,
                        ItemKind::File | ItemKind::Directory => grants.allow_search_files,
                        ItemKind::Clipboard => grants.allow_clipboard_read,
                        ItemKind::Reminder => grants.allow_reminders_summary_read,
                        _ => true,
                    })
                    .take(req_limit)
                    .collect();
                Ok(IpcPayload::SearchResults { items: filtered })
            }
            IpcCommand::ListRecentHistory { limit } => {
                if !grants.allow_history_read {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "client is not authorized to read recent history",
                    ));
                }
                let entries = self.storage.list_recent_history(limit.unwrap_or(20))?;
                Ok(IpcPayload::History { entries })
            }
            IpcCommand::ListPinnedItems => {
                if !grants.allow_history_read {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "client is not authorized to read pinned items",
                    ));
                }
                let items = self.storage.list_pinned_items()?;
                Ok(IpcPayload::Pinned { items })
            }
            IpcCommand::ClipboardRead { limit } => {
                if !grants.allow_clipboard_read {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "client is not authorized to read clipboard history",
                    ));
                }
                let entries = self.storage.list_clipboard(None, limit.unwrap_or(20))?;
                Ok(IpcPayload::ClipboardEntries { entries })
            }
            IpcCommand::ClipboardWrite { text } => {
                if !grants.allow_clipboard_write {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "client is not authorized to write clipboard",
                    ));
                }
                self.clipboard.write_text(&text)?;
                Ok(IpcPayload::ClipboardWritten)
            }
            IpcCommand::GetDiagnostics => {
                let report = self.diagnostics_report().await?;
                Ok(IpcPayload::Diagnostics { report })
            }
        }
    }

    pub async fn diagnostics_report(&self) -> DomainResult<DiagnosticReport> {
        let policy = self.clipboard_policy();
        let clipboard_stats = self.storage.clipboard_stats(&policy)?;
        let active_plugins = self
            .plugins
            .list_plugins(None, Some(PluginStatus::Active), None)?
            .len();
        let pending_approvals = self.storage.list_pending_approvals()?.len();
        let active_reminders = self.storage.list_reminders(false)?.len();
        let connected_mcp_clients = self.storage.list_mcp_clients()?;
        let notification_permission = self.notifier.permission_status().await;
        let indexed_files = self
            .search_index
            .read()
            .map(|i| i.indexed_files())
            .unwrap_or(0);
        let indexed_apps = self.indexed_apps_count.read().map(|c| *c).unwrap_or(0);
        let hotkey_registered = self.hotkey_registered.read().map(|b| *b).unwrap_or(false);

        Ok(DiagnosticReport {
            version: HOST_VERSION.to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            safe_mode: self.safe_mode,
            hotkey_registered,
            notification_permission,
            indexed_apps,
            indexed_files,
            active_plugins,
            pending_approvals,
            active_reminders,
            clipboard_stats,
            data_dir_bytes: self.storage.paths().total_bytes(),
            connected_mcp_clients,
        })
    }

    pub fn list_recent_history_ui(&self, limit: usize) -> DomainResult<Vec<HistoryEntry>> {
        self.storage.list_recent_history(limit)
    }

    pub fn list_pinned_ui(&self) -> DomainResult<Vec<PinnedItem>> {
        self.storage.list_pinned_items()
    }

    pub fn get_active_manifest_ui(&self, plugin_id: &str) -> DomainResult<PluginManifest> {
        let rec = self.plugins.get_plugin(plugin_id)?;
        self.plugins.current_manifest(&rec)
    }

    async fn execute_js_plugin(
        &self,
        manifest: &PluginManifest,
        bound_revision: u64,
        input: &str,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> DomainResult<dotools_protocol::ViewSpec> {
        let entry = manifest.entry.as_deref().ok_or_else(|| {
            DomainError::new(ErrorCode::ValidationFailed, "JS plugin missing `entry`")
        })?;
        // P0-03: Use the exact bound_revision from `execution_snapshot` — never re-query active_revision.
        let rev_dir = self
            .storage
            .paths()
            .revision_file(&manifest.id, bound_revision)
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| DomainError::new(ErrorCode::StorageError, "missing revision dir"))?;
        let script_path = rev_dir.join(entry);
        let source = std::fs::read_to_string(&script_path).map_err(|e| {
            DomainError::new(
                ErrorCode::NotFound,
                format!(
                    "JS entry `{}` not found in bound revision {bound_revision}: {e}",
                    entry
                ),
            )
        })?;

        // Strict subprocess isolation (PRD §9.2): NEVER execute plugin JS in-process inside the host.
        let worker_path = std::env::var_os("DOTOOLS_WORKER_BIN")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_file())
            .or_else(|| {
                let exe = std::env::current_exe().ok()?;
                let dir = exe.parent()?;
                let name = if cfg!(windows) {
                    "dotools-plugin-worker.exe"
                } else {
                    "dotools-plugin-worker"
                };
                let candidate = dir.join(name);
                candidate.is_file().then_some(candidate)
            })
            .ok_or_else(|| {
                DomainError::new(
                    ErrorCode::Internal,
                    "isolated `dotools-plugin-worker` binary not found; refusing in-process JS execution",
                )
            })?;

        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": WORKER_REQUEST_ID,
            "method": "render",
            "params": { "source": source, "input": input }
        })
        .to_string();
        let mut child = tokio::process::Command::new(worker_path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                DomainError::new(
                    ErrorCode::Internal,
                    format!("failed spawning dotools-plugin-worker: {e}"),
                )
            })?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| DomainError::new(ErrorCode::Internal, "missing worker stdin pipe"))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| DomainError::new(ErrorCode::Internal, "missing worker stdout pipe"))?;
        let max_bytes = dotools_protocol::MAX_PLUGIN_JSON_BYTES;
        let io_fut = async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            stdin
                .write_all(format!("{req}\n").as_bytes())
                .await
                .map_err(|e| {
                    DomainError::new(
                        ErrorCode::Internal,
                        format!("worker stdin write failed: {e}"),
                    )
                })?;
            stdin.shutdown().await.map_err(|e| {
                DomainError::new(
                    ErrorCode::Internal,
                    format!("worker stdin shutdown failed: {e}"),
                )
            })?;
            let mut buf = Vec::new();
            let mut limited = (&mut stdout).take(max_bytes as u64 + 1);
            limited.read_to_end(&mut buf).await.map_err(|e| {
                DomainError::new(ErrorCode::Internal, format!("worker read failed: {e}"))
            })?;
            if buf.len() > max_bytes {
                return Err(DomainError::new(
                    ErrorCode::PayloadTooLarge,
                    "JS plugin worker output exceeded 256 KiB limit",
                ));
            }
            let status = child.wait().await.map_err(|e| {
                DomainError::new(ErrorCode::Internal, format!("worker wait failed: {e}"))
            })?;
            if !status.success() {
                return Err(DomainError::new(
                    ErrorCode::Internal,
                    format!("worker exited with status {status}"),
                ));
            }
            Ok(buf)
        };

        let raw_stdout = tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                let _ = child.kill().await;
                return Err(DomainError::new(ErrorCode::OperationCancelled, "JS plugin execution cancelled"));
            }
            res = tokio::time::timeout(std::time::Duration::from_secs(3), io_fut) => {
                match res {
                    Ok(inner) => inner?,
                    Err(_) => {
                        let _ = child.kill().await;
                        return Err(DomainError::new(ErrorCode::Timeout, "JS plugin worker timed out (3s)"));
                    }
                }
            }
        };

        parse_worker_response(&raw_stdout)
    }
}

fn parse_worker_response(raw: &[u8]) -> DomainResult<dotools_protocol::ViewSpec> {
    #[derive(serde::Deserialize)]
    struct WorkerError {
        code: i32,
        message: String,
    }

    let mut frame: serde_json::Value = serde_json::from_slice(raw).map_err(|e| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            format!("invalid worker JSON output: {e}"),
        )
    })?;
    if frame["jsonrpc"] != dotools_protocol::JSONRPC_VERSION || frame["id"] != WORKER_REQUEST_ID {
        return Err(DomainError::new(
            ErrorCode::ProtocolMismatch,
            "unexpected worker version or request ID",
        ));
    }
    match (frame.get("result"), frame.get("error")) {
        (Some(_), None) => serde_json::from_value(frame["result"].take()).map_err(|e| {
            DomainError::new(
                ErrorCode::ValidationFailed,
                format!("invalid ViewSpec from worker: {e}"),
            )
        }),
        (None, Some(_)) => {
            let error: WorkerError =
                serde_json::from_value(frame["error"].take()).map_err(|e| {
                    DomainError::new(
                        ErrorCode::ProtocolMismatch,
                        format!("invalid worker error: {e}"),
                    )
                })?;
            let code = ErrorCode::from_jsonrpc_code(error.code).ok_or_else(|| {
                DomainError::new(
                    ErrorCode::ProtocolMismatch,
                    format!("unknown worker error code {}", error.code),
                )
            })?;
            Err(DomainError::new(code, error.message))
        }
        _ => Err(DomainError::new(
            ErrorCode::ProtocolMismatch,
            "worker response must contain exactly one result or error",
        )),
    }
}

fn redact_log_line(line: &str) -> String {
    let mut out = line.to_string();
    for secret_marker in ["api_key=", "token=", "Bearer ", "secret="] {
        if let Some(pos) = out.find(secret_marker) {
            let prefix = &out[..pos + secret_marker.len()];
            out = format!("{prefix}[REDACTED]");
        }
    }
    out
}

#[cfg(test)]
mod worker_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn worker_protocol_preserves_numeric_errors_and_messages() {
        for (number, code, message) in [
            (
                -32002,
                ErrorCode::PayloadTooLarge,
                "worker input exceeds limit",
            ),
            (
                -32051,
                ErrorCode::Timeout,
                "worker execution deadline exceeded",
            ),
            (
                -32602,
                ErrorCode::ValidationFailed,
                "worker rejected script or view",
            ),
            (-32020, ErrorCode::PermissionDenied, "denied"),
            (-32603, ErrorCode::Internal, "runtime failed"),
        ] {
            let frame = json!({"jsonrpc":"2.0","id":WORKER_REQUEST_ID,"error":{"code":number,"message":message}});
            assert_eq!(
                parse_worker_response(frame.to_string().as_bytes()).unwrap_err(),
                DomainError::new(code, message)
            );
        }
    }

    #[test]
    fn worker_frames_round_trip_success_and_rejected_views() {
        let render = |source: &str| {
            let req = json!({"jsonrpc":"2.0", "id":WORKER_REQUEST_ID, "method":"render", "params":{"source":source,"input":"hello"}});
            let mut reply = Vec::new();
            dotools_plugin::quickjs_worker::run_once(format!("{req}\n").as_bytes(), &mut reply)
                .unwrap();
            parse_worker_response(&reply)
        };
        assert!(matches!(
            render("function main(input){return {view:'detail',title:'x',body:input}}").unwrap(),
            dotools_protocol::ViewSpec::Detail {body,..} if body == "hello"
        ));
        assert_eq!(
            render("function main(){return {view:'detail',title:'x',body:'a'.repeat(300000)}}")
                .unwrap_err(),
            DomainError::new(ErrorCode::PayloadTooLarge, "worker view exceeds limit")
        );
        assert_eq!(
            render("function main(){return {view:'unknown'}}")
                .unwrap_err()
                .code,
            ErrorCode::ValidationFailed
        );
    }

    #[test]
    fn worker_protocol_rejects_ambiguous_or_unmatched_errors() {
        let frame = json!({"jsonrpc":"2.0","id":WORKER_REQUEST_ID,"error":{"code":-32051,"message":"timeout"}});
        for (key, value) in [
            ("id", json!("different")),
            ("jsonrpc", json!("1.0")),
            ("result", json!(null)),
            ("error", json!({"code":1,"message":"unknown"})),
            ("error", json!({"code":-32051})),
            (
                "error",
                json!({"code":4294935245_i64,"message":"out of range"}),
            ),
        ] {
            let mut invalid = frame.clone();
            invalid[key] = value;
            assert_eq!(
                parse_worker_response(invalid.to_string().as_bytes())
                    .unwrap_err()
                    .code,
                ErrorCode::ProtocolMismatch
            );
        }
    }
}
