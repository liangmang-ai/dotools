use crate::builtins::evaluate_instant_builtins;
use crate::reminders::ReminderService;
use chrono::Utc;
use dotools_platform::{
    ClipboardBackend, DiscoveredApp, McpClientStatus, McpClientTarget, McpInstallOutcome,
    NoopPlatformSearch, NotificationBackend, OsClipboardBackend, OsNotificationBackend,
    OsPlatformActions, PlatformActions, PlatformSearch, detect_all_clients,
    discover_installed_apps, install_client_config, resolve_custom_profile_data_dir,
    resolve_dotools_binary, uninstall_client_config,
};
use dotools_plugin::{
    ApprovalPreview, MutationContext, PlatformActionSink, PluginManager, TriggerBindings,
    WorkflowExecutor,
};
use dotools_protocol::{
    ActionExecutionResult, ActionSpec, ApprovalRecord, ClientPrivacyGrants, DiagnosticReport,
    DomainError, DomainResult, ErrorCode, ExecutionOutcome, HistoryEntry, IpcCommand, IpcPayload,
    ItemKind, ItemTarget, OperationRecord, OperationStatus, PLUGIN_JSON_SCHEMA_2020_12, PinnedItem,
    PlatformTarget, PluginManifest, PluginRecord, PluginStatus, RequestMeta, SearchItem,
    sha256_hex,
};
use dotools_search::{IndexConfig, SearchIndex, SearchSession};
use dotools_storage::{PluginStore, Storage};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::watch;
use uuid::Uuid;

mod clipboard;
mod indexing;
mod launcher;

pub const HOST_VERSION: &str = env!("CARGO_PKG_VERSION");
const HOST_SETTING_MCP_READ_ONLY: &str = "mcp_read_only";
#[cfg(test)]
const WORKER_REQUEST_ID: &str = "host-js-1";

/// Global MCP write-protection state exposed to the native host UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpWriteGuardStatus {
    pub read_only: bool,
    pub enforced_by_env: bool,
}

/// Individual privacy grant fields toggleable atomically from the native host UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClientGrantField {
    HistoryRead,
    ClipboardRead,
    ClipboardWrite,
    RemindersBodyRead,
    RemindersWrite,
    SearchFiles,
}

impl ClientGrantField {
    pub fn display_label(self) -> &'static str {
        match self {
            Self::HistoryRead => "最近历史/置顶读取",
            Self::ClipboardRead => "剪贴板读取",
            Self::ClipboardWrite => "剪贴板写入",
            Self::RemindersBodyRead => "全部提醒正文读取",
            Self::RemindersWrite => "提醒写入/通知",
            Self::SearchFiles => "文件搜索",
        }
    }

    pub fn set(self, grants: &mut ClientPrivacyGrants, enabled: bool) {
        match self {
            Self::HistoryRead => grants.allow_history_read = enabled,
            Self::ClipboardRead => grants.allow_clipboard_read = enabled,
            Self::ClipboardWrite => grants.allow_clipboard_write = enabled,
            Self::RemindersBodyRead => grants.allow_reminders_body_read = enabled,
            Self::RemindersWrite => grants.allow_reminders_write = enabled,
            Self::SearchFiles => grants.allow_search_files = enabled,
        }
    }
}

fn mcp_read_only_enforced_by_env() -> bool {
    let ro = std::env::var("DOTOOLS_MCP_READ_ONLY")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let deny_writes = std::env::var("DOTOOLS_MCP_ALLOW_WRITES")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no"));
    ro || deny_writes
}

/// Single authoritative DoTools host service (PRD §11.1 & §13.1).
/// All UI, MCP IPC, and CLI state mutations go through `AppService`.
pub struct AppService {
    pub(crate) storage: Storage,
    pub(crate) safe_mode: bool,
    pub(crate) plugins: PluginManager,
    pub(crate) executor: WorkflowExecutor,
    pub(crate) reminders: ReminderService,
    pub(crate) search_index: Arc<RwLock<SearchIndex>>,
    file_scanner: Mutex<()>,
    pub(crate) platform_actions: Arc<dyn PlatformActions>,
    pub(crate) platform_search: Arc<dyn PlatformSearch>,
    pub(crate) notifier: Arc<dyn NotificationBackend>,
    pub(crate) clipboard: Arc<dyn ClipboardBackend>,
    clipboard_capture: Mutex<clipboard::Capture>,
    pub(crate) ipc_online: AtomicBool,
    mcp_read_only: AtomicBool,
    launcher_requests: watch::Sender<()>,
    active_cancellations: Mutex<HashMap<String, watch::Sender<bool>>>,
    plugin_logs: Mutex<HashMap<String, Vec<String>>>,
    hotkey_registered: RwLock<bool>,
    indexed_apps_count: RwLock<usize>,
}

impl AppService {
    /// Subscribe before binding IPC so requests during GUI startup are retained.
    pub fn subscribe_launcher_requests(&self) -> watch::Receiver<()> {
        self.launcher_requests.subscribe()
    }

    pub fn request_launcher(&self) -> DomainResult<()> {
        self.launcher_requests.send(()).map_err(|_| {
            DomainError::new(
                ErrorCode::PlatformUnsupported,
                "DoTools 正以无界面模式运行。请先退出无界面宿主，再打开桌面版。",
            )
        })
    }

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
        if let Err(err) = plugins.reconcile_approvals_internal() {
            tracing::warn!("startup approval reconciliation failed: {err}");
        }
        if let Err(err) = storage.recover_interrupted_operations() {
            tracing::warn!("startup interrupted-operation recovery failed: {err}");
        }
        let capture = clipboard::Capture::restore(&storage, clipboard.as_ref())?;

        let mut sink = PlatformActionSink::new(
            platform_actions.clone(),
            notifier.clone(),
            clipboard.clone(),
        )
        .with_app_catalog(plugins.app_catalog().clone());
        if let Some(control) = platform_actions.clone().running_app_control() {
            sink = sink.with_running_app_control(control);
        }
        let platform_target = PlatformTarget::current().unwrap_or(PlatformTarget::Macos);
        let executor = WorkflowExecutor::new(Arc::new(sink), platform_target);
        let reminders = ReminderService::new(storage.clone(), notifier.clone());

        let search_index = Arc::new(RwLock::new(SearchIndex::new(IndexConfig::default())));

        // Fail closed on storage errors or malformed persisted read-only setting values.
        let persisted_read_only = match storage.get_host_setting(HOST_SETTING_MCP_READ_ONLY)? {
            None => false,
            Some(ref v) if v == "false" => false,
            Some(ref v) if v == "true" => true,
            Some(other) => {
                return Err(DomainError::new(
                    ErrorCode::StorageError,
                    format!("corrupt host setting `{HOST_SETTING_MCP_READ_ONLY}`: {other:?}"),
                ));
            }
        };

        let svc = Arc::new(Self {
            storage,
            safe_mode,
            plugins,
            executor,
            reminders,
            search_index,
            file_scanner: Mutex::new(()),
            platform_actions,
            platform_search,
            notifier,
            clipboard,
            clipboard_capture: Mutex::new(capture),
            ipc_online: AtomicBool::new(false),
            mcp_read_only: AtomicBool::new(persisted_read_only),
            launcher_requests: watch::channel(()).0,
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
    pub(crate) fn refresh_index_from_storage(&self) -> DomainResult<()> {
        let mut history = self.storage.list_recent_history(200)?;
        let mut pins = self.storage.list_pinned_items()?;

        let active_plugins = if self.safe_mode {
            Vec::new()
        } else {
            self.plugins
                .list_plugins(None, Some(PluginStatus::Active), None)?
        };
        let mut manifests = Vec::new();
        for rec in active_plugins {
            if let Ok(manifest) = self.plugins.current_manifest(&rec) {
                if manifest.require_current_platform().is_err() {
                    continue;
                }
                // An application may have appeared after activation, including
                // when OS discovery completes after the initial database load.
                if rec.origin == dotools_protocol::PluginOrigin::AiCreated
                    && self.plugins.app_catalog().conflicts(&manifest)?
                {
                    continue;
                }
                manifests.push((manifest, rec.origin));
            }
        }
        let active_ids: std::collections::HashSet<_> =
            manifests.iter().map(|(p, _)| p.id.as_str()).collect();

        let keep_target = |kind: ItemKind, target: &ItemTarget| -> bool {
            let is_plugin_item = matches!(
                kind,
                ItemKind::Plugin | ItemKind::Shortcut | ItemKind::Workflow
            );
            if self.safe_mode && is_plugin_item {
                return false;
            }
            if let ItemTarget::Plugin { plugin_id } = target {
                return active_ids.contains(plugin_id.as_str());
            }
            true
        };
        history.retain(|h| keep_target(h.kind, &h.target));
        // Older versions let users pin transient outputs that cannot be executed again.
        pins.retain(|p| Self::can_pin_item(p.kind) && keep_target(p.kind, &p.target));

        let mut idx = self
            .search_index
            .write()
            .map_err(|_| DomainError::new(ErrorCode::Internal, "search index lock poisoned"))?;
        idx.clear_plugins();
        idx.set_recent(&history, &pins);

        for (manifest, origin) in manifests {
            idx.index_plugin_with_origin(&manifest, origin);
        }
        Ok(())
    }

    /// Indexes discovered OS applications into Tier-1 search index (run off UI thread).
    pub fn index_discovered_apps(&self, apps: &[DiscoveredApp]) -> DomainResult<usize> {
        let mut snapshot = SearchIndex::default();
        for app in apps {
            snapshot.index_app(app);
        }
        self.plugins.app_catalog().replace(apps)?;
        let mut idx = self
            .search_index
            .write()
            .map_err(|_| DomainError::new(ErrorCode::Internal, "search index lock poisoned"))?;
        idx.replace_apps(snapshot);
        drop(idx);
        self.refresh_index_from_storage()?;
        if let Ok(mut cnt) = self.indexed_apps_count.write() {
            *cnt = apps.len();
        }
        Ok(apps.len())
    }

    pub fn scan_os_apps(&self) -> DomainResult<usize> {
        let apps = discover_installed_apps();
        self.index_discovered_apps(&apps)
    }

    pub fn undo_auto_shortcut_ui(&self, id: &str, revision: u64) -> DomainResult<()> {
        self.plugins
            .disable_created_shortcut_internal(id, revision)?;
        self.refresh_index_from_storage()
    }

    pub fn set_hotkey_registered(&self, ok: bool) {
        if let Ok(mut flag) = self.hotkey_registered.write() {
            *flag = ok;
        }
    }

    /// M2 backend integration hook. The shipping launcher uses search_local
    /// and does not enable OS search providers or a persistent disk cache.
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
        self.search_filtered(query, limit, include_history, |_| true)
    }

    fn search_filtered(
        &self,
        query: &str,
        limit: usize,
        include_history: bool,
        allow: impl Fn(ItemKind) -> bool,
    ) -> DomainResult<Vec<SearchItem>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut results = evaluate_instant_builtins(query);
        results.retain(|item| allow(item.kind));
        results.truncate(limit);
        let idx = self
            .search_index
            .read()
            .map_err(|_| DomainError::new(ErrorCode::Internal, "search index lock poisoned"))?;
        let remaining = limit.saturating_sub(results.len());
        if remaining > 0 {
            results.extend(idx.search_filtered(query, remaining, include_history, allow));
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
                if let Err(error) = self.platform_actions.open_path(path) {
                    // A failed launch must not create history or increment its
                    // count. Only mark a confirmed missing path, never a denial.
                    if !privacy_mode
                        && matches!(item.kind, ItemKind::File | ItemKind::Directory)
                        && error.code == ErrorCode::NotFound
                        && matches!(Path::new(path).try_exists(), Ok(false))
                    {
                        self.storage.mark_history_stale(&item.id.0, true)?;
                        if let Ok(mut index) = self.search_index.write() {
                            index.mark_stale(&item.id, true);
                        }
                    }
                    return Err(error);
                }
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

    /// One bounded page of native clipboard history and the total matching count.
    pub fn clipboard_page_ui(
        &self,
        query: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> DomainResult<(Vec<crate::ClipboardPreview>, usize)> {
        self.storage.clipboard_page(query, offset, limit)
    }

    pub fn clipboard_text_ui(&self, id: &str) -> DomainResult<Option<String>> {
        let entry = self.storage.clipboard_entry(id)?.ok_or_else(|| {
            DomainError::new(ErrorCode::NotFound, "clipboard item no longer exists")
        })?;
        Ok(entry.text_content)
    }

    // --- Host-UI-only Approval & Governance APIs (NEVER exposed to public IPC) ---

    /// Change signal only. Approval details must be reloaded by the native host.
    pub fn subscribe_approval_changes_ui(&self) -> watch::Receiver<()> {
        self.plugins.subscribe_approval_changes()
    }

    pub fn list_pending_approvals_ui(&self) -> DomainResult<Vec<ApprovalRecord>> {
        self.expire_approvals()?;
        self.storage.list_pending_approvals()
    }

    pub fn expire_approvals(&self) -> DomainResult<()> {
        self.plugins.expire_approvals_internal()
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
        if let Err(err) = self.refresh_index_from_storage() {
            tracing::warn!("search index refresh after approval decision failed: {err}");
        }
        Ok(op)
    }

    /// Applies only an explicitly reviewed native change. Locked records and
    /// revisions superseded since the preview are rejected by the writer.
    pub fn manage_shortcut_ui(
        &self,
        reviewed: &PluginRecord,
        change: crate::ShortcutChange,
    ) -> DomainResult<PluginRecord> {
        let record = self.plugins.manage_shortcut_internal(reviewed, change)?;
        if let Err(err) = self.refresh_index_from_storage() {
            tracing::warn!("search index refresh after shortcut management failed: {err}");
        }
        Ok(record)
    }

    pub fn set_client_grants_ui(&self, grants: &ClientPrivacyGrants) -> DomainResult<()> {
        self.storage.save_client_grants(grants)
    }

    pub fn recent_audit_entries_ui(&self) -> DomainResult<Vec<String>> {
        self.storage.recent_audit_entries()
    }

    // The OS cannot participate in SQLite transactions. Record intent before the
    // call, then preserve the actual outcome even if recording the receipt fails.
    fn audit_receipt(&self, actor: &str, action: &str, id: &str, status: &str) {
        if let Err(err) = self.storage.append_audit_log(
            actor,
            action,
            Some(id),
            &serde_json::json!({"status":status}),
        ) {
            tracing::warn!(request_id = id, "audit receipt unavailable: {err}");
        }
    }

    /// Atomically updates a single privacy grant field for a registered MCP client and records
    /// the audit entry in the same SQLite transaction (immune to stale full-record overwrites).
    pub fn update_client_grant_field_ui(
        &self,
        client_id: &str,
        field: ClientGrantField,
        enabled: bool,
    ) -> DomainResult<ClientPrivacyGrants> {
        self.storage.mutate_client_grants_with_audit(
            client_id,
            "host_ui",
            "update_client_grant_field",
            |grants| field.set(grants, enabled),
        )
    }

    pub fn list_mcp_client_grants_ui(&self) -> DomainResult<Vec<ClientPrivacyGrants>> {
        self.storage.list_all_client_grants()
    }

    /// Only the native permission panel can associate a new proxy with an existing identity.
    pub fn set_mcp_pairing_ui(
        &self,
        session: &str,
        identity: &str,
        linked: bool,
    ) -> DomainResult<()> {
        self.storage.set_mcp_pairing(session, identity, linked)
    }

    pub fn list_mcp_client_access_ui(&self) -> DomainResult<Vec<crate::McpClientAccess>> {
        self.storage.list_mcp_client_access()
    }

    pub fn custom_profile_data_dir(&self) -> Option<std::path::PathBuf> {
        resolve_custom_profile_data_dir(self.storage.paths().root.as_path())
    }

    pub fn detect_mcp_clients_ui(&self) -> DomainResult<Vec<McpClientStatus>> {
        let bin = resolve_dotools_binary()?;
        let custom = self.custom_profile_data_dir();
        Ok(detect_all_clients(&bin, custom.as_deref()))
    }

    pub fn install_mcp_client_ui(
        &self,
        target: McpClientTarget,
    ) -> DomainResult<McpInstallOutcome> {
        let bin = resolve_dotools_binary()?;
        let custom = self.custom_profile_data_dir();
        let outcome = install_client_config(target, &bin, custom.as_deref(), false)?;
        self.storage.append_audit_log(
            "host_ui",
            "mcp_client_install",
            Some(target.id()),
            &serde_json::json!({
                "config_path": outcome.config_path,
                "changed": outcome.changed,
            }),
        )?;
        Ok(outcome)
    }

    pub fn uninstall_mcp_client_ui(
        &self,
        target: McpClientTarget,
    ) -> DomainResult<McpInstallOutcome> {
        let bin = resolve_dotools_binary()?;
        let custom = self.custom_profile_data_dir();
        let outcome = uninstall_client_config(target, &bin, custom.as_deref(), false)?;
        self.storage.append_audit_log(
            "host_ui",
            "mcp_client_uninstall",
            Some(target.id()),
            &serde_json::json!({
                "config_path": outcome.config_path,
                "changed": outcome.changed,
            }),
        )?;
        Ok(outcome)
    }

    pub fn copy_text_to_clipboard_ui(&self, text: &str) -> DomainResult<()> {
        self.clipboard.write_text(text)
    }

    pub fn mcp_write_guard(&self) -> McpWriteGuardStatus {
        let enforced_by_env = mcp_read_only_enforced_by_env();
        let read_only = enforced_by_env || self.mcp_read_only.load(Ordering::Relaxed);
        McpWriteGuardStatus {
            read_only,
            enforced_by_env,
        }
    }

    pub fn persisted_mcp_read_only(&self) -> bool {
        self.mcp_read_only.load(Ordering::Relaxed)
    }

    pub fn set_mcp_read_only_ui(&self, read_only: bool) -> DomainResult<McpWriteGuardStatus> {
        self.storage.set_host_setting_with_audit(
            HOST_SETTING_MCP_READ_ONLY,
            if read_only { "true" } else { "false" },
            "host_ui",
            "set_mcp_read_only",
            &serde_json::json!({ "read_only": read_only }),
        )?;
        self.mcp_read_only.store(read_only, Ordering::Relaxed);
        Ok(self.mcp_write_guard())
    }

    /// Native host-UI entrypoint for creating a brand-new low-risk local User shortcut
    /// (refuses overwriting existing plugin IDs and enforces reserved/active keyword conflict checks).
    pub fn create_local_shortcut_ui(&self, manifest_json: &str) -> DomainResult<PluginRecord> {
        let record = self.plugins.create_local_shortcut_internal(manifest_json)?;
        if let Err(err) = self.refresh_index_from_storage() {
            tracing::warn!("search index refresh after local shortcut creation failed: {err}");
        }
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
        // Bind one immutable `(record, manifest)` snapshot before risk check and execution.
        let (record, manifest) = self.plugins.execution_snapshot(plugin_id)?;
        if actor_client_id != "host_ui"
            && !self
                .plugins
                .run_authorized(actor_client_id, &record, &manifest)?
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "this revision requires native URL approval",
            ));
        }
        if manifest.runtime == dotools_protocol::PluginRuntime::Js {
            return Err(DomainError::new(
                ErrorCode::PlatformUnsupported,
                "L2 JS plugin execution is disabled in v0.1.0 until source-bound code approval ships in M2",
            ));
        }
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
        // Register cancellation channel before persisting Running status so immediate cancel works.
        let (cancel_tx, cancel_rx) = watch::channel(false);
        if let Ok(mut map) = self.active_cancellations.lock() {
            map.insert(op_id.clone(), cancel_tx);
        }

        let running_op = OperationRecord {
            operation_id: op_id.clone(),
            client_id: actor_client_id.to_string(),
            kind: format!("run_plugin:{plugin_id}"),
            status: OperationStatus::Running,
            steps: vec![],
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

        let exec_res = self
            .executor
            .execute(&manifest, &manifest.permissions, input, cancel_rx)
            .await;

        if let Ok(mut map) = self.active_cancellations.lock() {
            map.remove(&op_id);
        }

        match exec_res {
            Ok(report) => {
                let steps: Vec<_> = report
                    .steps
                    .iter()
                    .map(|step| dotools_protocol::WorkflowStepResult {
                        step_id: step.step_id.clone(),
                        attempts: step.attempts,
                        outcome: match step.result {
                            dotools_plugin::StepResult::Skipped => None,
                            dotools_plugin::StepResult::Finished(outcome) => Some(outcome),
                        },
                        error_code: step.error_code,
                    })
                    .collect();
                let summary = format!(
                    "workflow finished with outcome {:?} ({} steps)",
                    report.outcome,
                    steps.len()
                );
                // Handover prompts are for the immediate local caller only.
                let summary_msg = report.handover_message.unwrap_or_else(|| summary.clone());
                self.append_plugin_log(
                    plugin_id,
                    format!(
                        "[{}] outcome={:?} steps={} msg={}",
                        Utc::now().to_rfc3339(),
                        report.outcome,
                        report.steps.len(),
                        summary
                    ),
                );
                let final_status = match report.outcome {
                    ExecutionOutcome::Succeeded => OperationStatus::Succeeded,
                    ExecutionOutcome::HandoverRequired => OperationStatus::HandoverRequired,
                    ExecutionOutcome::Cancelled => OperationStatus::Cancelled,
                    ExecutionOutcome::OutcomeUnknown => OperationStatus::OutcomeUnknown,
                    ExecutionOutcome::Failed => OperationStatus::Failed,
                };
                let finished = OperationRecord {
                    status: final_status,
                    summary: Some(summary),
                    result_json: Some(
                        serde_json::json!({
                            "outcome": report.outcome,
                            "steps_count": report.steps.len(),
                            "steps": steps,
                        })
                        .to_string(),
                    ),
                    updated_at: Utc::now(),
                    ..running_op
                };
                if let Err(persist_err) = self.storage.upsert_operation(&finished) {
                    tracing::error!(
                        operation_id = %op_id,
                        plugin_id = %plugin_id,
                        "failed to persist final plugin execution status: {persist_err}"
                    );
                    return Ok((
                        op_id,
                        ExecutionOutcome::OutcomeUnknown,
                        format!(
                            "{summary_msg} (warning: failed to persist terminal operation status)"
                        ),
                    ));
                }
                Ok((op_id, report.outcome, summary_msg))
            }
            Err(err) => {
                self.append_plugin_log(
                    plugin_id,
                    format!("[{}] error={:?}", Utc::now().to_rfc3339(), err.code),
                );
                let failed = OperationRecord {
                    status: OperationStatus::Failed,
                    summary: Some(format!("Workflow failed: {:?}", err.code)),
                    error: Some(DomainError::new(err.code, "Workflow failed")),
                    updated_at: Utc::now(),
                    ..running_op
                };
                if let Err(persist_err) = self.storage.upsert_operation(&failed) {
                    tracing::error!(
                        operation_id = %op_id,
                        plugin_id = %plugin_id,
                        "failed to persist failed plugin operation status: {persist_err}"
                    );
                }
                Err(err)
            }
        }
    }

    fn require_reminder_owner(&self, id: &str, client: &str) -> DomainResult<()> {
        if self
            .storage
            .get_reminder(id)?
            .is_some_and(|r| r.created_by_client.as_deref() == Some(client))
        {
            return Ok(());
        }
        // Don't disclose whether a reminder owned by another client exists.
        Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "cannot change another owner's reminder",
        ))
    }

    pub fn recent_plugin_runs_ui(&self) -> DomainResult<Vec<String>> {
        Ok(self
            .storage
            .recent_plugin_runs()?
            .into_iter()
            .map(|op| {
                let mut line = format!(
                    "{}  {}  {:?}",
                    op.updated_at
                        .with_timezone(&chrono::Local)
                        .format("%m-%d %H:%M:%S"),
                    op.kind.trim_start_matches("run_plugin:"),
                    op.status
                );
                for step in op.steps {
                    let status = match (step.error_code, step.outcome) {
                        (Some(code), _) => format!("{code:?}"),
                        (_, Some(outcome)) => format!("{outcome:?}"),
                        _ => "已跳过".into(),
                    };
                    line.push_str(&format!(
                        "\n  {} · {} 次 · {status}",
                        step.step_id, step.attempts
                    ));
                }
                line
            })
            .collect())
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
        if !command.is_read_only() && self.mcp_write_guard().read_only {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "MCP writes are paused by host global read-only mode",
            ));
        }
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
                let can_read_source =
                    crate::ipc::may_read_plugin_source(&record, authenticated_client_id, &grants);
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
                if !self.safe_mode
                    && let Some(pending) = self
                        .plugins
                        .request_url_run(authenticated_client_id, &plugin_id)?
                {
                    return Ok(pending);
                }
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
                self.expire_approvals()?;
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
                self.expire_approvals()?;
                let operations = self
                    .storage
                    .list_pending_operations(Some(authenticated_client_id))?;
                Ok(IpcPayload::Operations { operations })
            }
            IpcCommand::CancelOperation { operation_id } => {
                // Atomically cancel operation and any pending approval in one IMMEDIATE transaction.
                let updated = self
                    .storage
                    .cancel_operation_and_approval(&operation_id, authenticated_client_id)?;
                self.plugins.notify_approval_change();
                let candidate = self.storage.paths().candidate_file(&operation_id);
                if candidate.is_file()
                    && let Err(err) = std::fs::remove_file(&candidate)
                {
                    tracing::warn!(
                        operation_id = %operation_id,
                        "failed removing cancelled candidate file: {err}"
                    );
                }
                if let Ok(mut map) = self.active_cancellations.lock()
                    && let Some(tx) = map.remove(&operation_id)
                {
                    let _ = tx.send(true);
                }
                Ok(IpcPayload::Operation { operation: updated })
            }
            IpcCommand::ListReminders {
                include_inactive,
                limit,
                offset,
            } => {
                if !grants.allow_reminders_summary_read {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "client is not authorized to read reminders",
                    ));
                }
                let (mut reminders, mut occurrences, permission_status) =
                    self.reminders.list_reminders(include_inactive).await?;
                if !grants.allow_reminders_body_read {
                    reminders.retain(|r| {
                        r.created_by_client.as_deref() == Some(authenticated_client_id)
                    });
                    for r in &mut reminders {
                        r.body = None;
                    }
                }
                // Filter first so page size and next_offset do not reveal
                // other clients' reminders. Bound escaped JSON and history.
                let limit = limit.unwrap_or(50);
                if !(1..=50).contains(&limit) {
                    return Err(DomainError::new(
                        ErrorCode::ValidationFailed,
                        "reminder limit must be 1–50",
                    ));
                }
                let end = offset.saturating_add(limit);
                let next_offset = (end < reminders.len()).then_some(end);
                let mut reminders: Vec<_> =
                    reminders.into_iter().skip(offset).take(limit).collect();
                for reminder in &mut reminders {
                    // Oversized records from earlier versions remain reachable
                    // by ID for editing or deletion.
                    let title_end = reminder.title.char_indices().nth(200).map(|(pos, _)| pos);
                    if let Some(pos) = title_end {
                        reminder.title.truncate(pos);
                    }
                    if let Some(body) = &mut reminder.body {
                        body.truncate(body.floor_char_boundary(4096));
                    }
                }
                let mut counts: HashMap<_, _> = reminders
                    .iter()
                    .map(|r| (r.id.as_str(), (r.revision, 0usize)))
                    .collect();
                occurrences.reverse();
                occurrences.retain_mut(|o| {
                    o.error_message = None;
                    counts
                        .get_mut(o.reminder_id.as_str())
                        .filter(|(revision, _)| *revision == o.definition_revision)
                        .is_some_and(|(_, count)| {
                            *count += 1;
                            *count <= 8
                        })
                });
                occurrences.reverse();
                Ok(IpcPayload::Reminders {
                    reminders,
                    occurrences,
                    next_offset,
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
                self.require_reminder_owner(&reminder_id, authenticated_client_id)?;
                let (mut reminder, occurrence, permission_status) = self
                    .reminders
                    .update_reminder_as(
                        dotools_storage::reminders::ReminderMutation {
                            actor: authenticated_client_id,
                            id: &reminder_id,
                            expected_revision,
                        },
                        title,
                        body,
                        schedule,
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
                self.require_reminder_owner(&reminder_id, authenticated_client_id)?;
                self.storage
                    .cancel_reminder_as(dotools_storage::reminders::ReminderMutation {
                        actor: authenticated_client_id,
                        id: &reminder_id,
                        expected_revision,
                    })?;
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
                if on_click_url.is_some() {
                    return Err(DomainError::new(
                        ErrorCode::PlatformUnsupported,
                        "notification on_click_url is unavailable",
                    ));
                }
                let id = Uuid::new_v4().to_string();
                self.storage.append_audit_log(
                    authenticated_client_id,
                    "send_notification",
                    Some(&id),
                    &serde_json::json!({}),
                )?;
                let result = self
                    .notifier
                    .send_now(&title, &body, on_click_url.as_deref())
                    .await;
                let status = match &result {
                    Ok(receipt) => format!("{:?}", receipt.status),
                    Err(err) => format!("{:?}", err.code),
                };
                self.audit_receipt(authenticated_client_id, "notification_result", &id, &status);
                let receipt = result?;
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
                let items = self.search_filtered(
                    &query,
                    limit.unwrap_or(20),
                    grants.allow_history_read,
                    |kind| match kind {
                        ItemKind::Application => grants.allow_search_apps,
                        ItemKind::File | ItemKind::Directory => grants.allow_search_files,
                        ItemKind::Clipboard => grants.allow_clipboard_read,
                        ItemKind::Reminder => grants.allow_reminders_summary_read,
                        _ => true,
                    },
                )?;
                Ok(IpcPayload::SearchResults { items })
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
                const MAX_IPC_CLIPBOARD_LIMIT: usize = 50;
                const MAX_IPC_CLIPBOARD_BYTES: usize = 512 * 1024;
                const MAX_ENTRY_PREVIEW_BYTES: usize = 16 * 1024;
                let bounded_limit = limit.unwrap_or(20).min(MAX_IPC_CLIPBOARD_LIMIT);
                let raw_entries = self.storage.list_clipboard(None, bounded_limit)?;
                let mut total_bytes = 0usize;
                let mut entries = Vec::with_capacity(raw_entries.len());
                for mut entry in raw_entries {
                    if let Some(ref mut text) = entry.text_content
                        && text.len() > MAX_ENTRY_PREVIEW_BYTES
                    {
                        let mut cut = MAX_ENTRY_PREVIEW_BYTES;
                        while !text.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        text.truncate(cut);
                        text.push('…');
                    }
                    let entry_bytes = serde_json::to_vec(&entry)
                        .map_or(MAX_ENTRY_PREVIEW_BYTES, |v| v.len())
                        .saturating_add(1);
                    if !entries.is_empty()
                        && total_bytes.saturating_add(entry_bytes) > MAX_IPC_CLIPBOARD_BYTES
                    {
                        break;
                    }
                    total_bytes = total_bytes.saturating_add(entry_bytes);
                    entries.push(entry);
                }
                Ok(IpcPayload::ClipboardEntries { entries })
            }
            IpcCommand::ClipboardWrite { text } => {
                if !grants.allow_clipboard_write {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "client is not authorized to write clipboard",
                    ));
                }
                let id = Uuid::new_v4().to_string();
                self.storage.append_audit_log(
                    authenticated_client_id,
                    "clipboard_write",
                    Some(&id),
                    &serde_json::json!({}),
                )?;
                let written = self.clipboard.write_text(&text);
                self.audit_receipt(
                    authenticated_client_id,
                    "clipboard_write_result",
                    &id,
                    if written.is_ok() { "ok" } else { "failed" },
                );
                written?;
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
        let pending_approvals = self.list_pending_approvals_ui()?.len();
        let active_reminders = self.storage.list_reminders(false)?.len();
        let connected_mcp_clients = self.storage.list_mcp_clients()?;
        let notification_permission = self.notifier.permission_status().await;
        let (indexed_files, file_index_truncated) = self
            .search_index
            .read()
            .map(|i| (i.indexed_files(), i.file_index_truncated()))
            .unwrap_or_default();
        let indexed_apps = self.indexed_apps_count.read().map(|c| *c).unwrap_or(0);
        let hotkey_registered = self.hotkey_registered.read().map(|b| *b).unwrap_or(false);

        Ok(DiagnosticReport {
            version: HOST_VERSION.to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            safe_mode: self.safe_mode,
            hotkey_registered,
            ipc_online: self.ipc_online.load(Ordering::Relaxed),
            notification_permission,
            indexed_apps,
            indexed_files,
            file_index_truncated,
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
}

#[cfg(test)]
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
    for secret_marker in [
        "api_key=",
        "token=",
        "bearer ",
        "secret=",
        "password=",
        "authorization:",
    ] {
        let lower = out.to_ascii_lowercase();
        if let Some(pos) = lower.find(secret_marker) {
            let cut = pos + secret_marker.len();
            if out.is_char_boundary(cut) {
                out = format!("{}[REDACTED]", &out[..cut]);
            }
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
