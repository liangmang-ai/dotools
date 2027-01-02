use crate::builtins::{LauncherSearch, evaluate_search_builtins};
use crate::reminders::ReminderService;
use chrono::Utc;
use dotools_platform::{
    ClipboardBackend, DiscoveredApp, McpClientStatus, McpClientTarget, McpInstallOutcome,
    McpRemovalOptions, NotificationBackend, OsClipboardBackend, OsNotificationBackend,
    OsPlatformActions, PlatformActions, detect_all_clients, discover_installed_apps,
    install_client_config, resolve_custom_profile_data_dir, resolve_dotools_binary,
    uninstall_client_config_with_options,
};
use dotools_plugin::{PlatformActionSink, PluginManager, TriggerBindings, WorkflowExecutor};
use dotools_protocol::{
    ActionExecutionResult, ActionSpec, ClientPrivacyGrants, DiagnosticReport, DomainError,
    DomainResult, ErrorCode, ExecutionOutcome, HistoryEntry, ItemKind, ItemTarget, OperationRecord,
    OperationStatus, PlatformTarget, PluginManifest, PluginRecord, PluginStatus, SearchItem,
};
use dotools_search::{IndexConfig, SearchIndex};
use dotools_storage::{PluginStore, Storage};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::watch;
use uuid::Uuid;

mod clipboard;
mod direct_input;
mod dispatch;
mod file_actions;
pub use file_actions::FileAction;
mod file_aliases;
pub use file_aliases::FileAlias;
mod file_settings;
pub use file_settings::FileReference;
mod indexing;
mod item_hotkeys;
pub use item_hotkeys::ItemHotkey;
mod launcher;
mod notifications;
mod retention;
mod workers;

/// Host build version reported during IPC negotiation and in diagnostics.
pub const HOST_VERSION: &str = env!("CARGO_PKG_VERSION");
const HOST_SETTING_MCP_READ_ONLY: &str = "mcp_read_only";
#[cfg(test)]
const WORKER_REQUEST_ID: &str = "host-js-1";

/// Global MCP write-protection state exposed to the native host UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpWriteGuardStatus {
    /// Whether writes are currently blocked by either policy source.
    pub read_only: bool,
    /// Whether environment settings force read-only mode independently of the UI preference.
    pub enforced_by_env: bool,
}

/// Individual privacy grant fields toggleable atomically from the native host UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClientGrantField {
    /// Access to launch history and usage-based ranking.
    HistoryRead,
    /// Read access to stored clipboard entries.
    ClipboardRead,
    /// Permission to change the system clipboard.
    ClipboardWrite,
    /// Access to the contents of reminders created by other clients.
    RemindersBodyRead,
    /// Permission to modify reminders and request notifications.
    RemindersWrite,
    /// Permission to include file matches in search results.
    SearchFiles,
    /// Permission to edit user-created shortcuts without granting source access.
    ManualPluginWrite,
}

impl ClientGrantField {
    /// Updates one field in memory. Use [AppService::update_client_grant_field_ui]
    /// to save and audit a change.
    pub fn set(self, grants: &mut ClientPrivacyGrants, enabled: bool) {
        match self {
            Self::HistoryRead => grants.allow_history_read = enabled,
            Self::ClipboardRead => grants.allow_clipboard_read = enabled,
            Self::ClipboardWrite => grants.allow_clipboard_write = enabled,
            Self::RemindersBodyRead => grants.allow_reminders_body_read = enabled,
            Self::RemindersWrite => grants.allow_reminders_write = enabled,
            Self::SearchFiles => grants.allow_search_files = enabled,
            Self::ManualPluginWrite => grants.allow_manual_plugin_write = enabled,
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
/// Share one instance between the launcher and the IPC server. Methods ending
/// in `_ui` are for trusted local actions. Route client commands through
/// [Self::dispatch_ipc_command] with the identity verified by the transport.
///
/// Storage and filesystem calls block, including those inside async methods.
/// Schedule slow work away from the UI thread. When an edit returns
/// `RevisionConflict`, reload the record before asking the user to retry.
///
/// # Examples
///
/// Subscribe before accepting requests. A host with no GUI reports the missing
/// receiver so a command cannot claim that an invisible launcher opened.
///
/// ```
/// use dotools_core::AppService;
/// use dotools_protocol::ErrorCode;
/// let dir = tempfile::tempdir().unwrap();
/// let host = AppService::open_default(dir.path(), true).unwrap();
/// let error = host.request_launcher().unwrap_err();
/// assert_eq!(error.code, ErrorCode::PlatformUnsupported);
/// let requests = host.subscribe_launcher_requests();
/// host.request_launcher().unwrap();
/// assert!(requests.has_changed().unwrap());
/// ```
pub struct AppService {
    pub(crate) storage: Storage,
    pub(crate) safe_mode: bool,
    pub(crate) plugins: PluginManager,
    pub(crate) executor: WorkflowExecutor,
    pub(crate) reminders: ReminderService,
    pub(crate) search_index: Arc<RwLock<SearchIndex>>,
    index_refresh: Mutex<()>,
    file_scanner: Mutex<()>,
    file_aliases: file_aliases::AliasTable,
    // A failed publication must be retried even when discovery returns the same IDs.
    apps_published: Mutex<bool>,
    pub(crate) platform_actions: Arc<dyn PlatformActions>,
    pub(crate) notifier: Arc<dyn NotificationBackend>,
    pub(crate) clipboard: Arc<dyn ClipboardBackend>,
    clipboard_capture: Mutex<clipboard::Capture>,
    clipboard_changes: watch::Sender<()>,
    pub(crate) ipc_online: AtomicBool,
    pub(crate) proxy_processes: crate::ipc::processes::Registry,
    index_degraded: AtomicBool,
    reminder_worker: workers::Health,
    clipboard_worker: workers::Health,
    mcp_read_only: AtomicBool,
    launcher_requests: watch::Sender<()>,
    plugin_changes: watch::Sender<()>,
    index_changes: watch::Sender<u64>,
    app_roots_check: tokio::sync::Notify,
    active_cancellations: Mutex<HashMap<String, watch::Sender<bool>>>,
    plugin_logs: Mutex<HashMap<String, Vec<String>>>,
    hotkey_registered: RwLock<bool>,
    indexed_apps_count: RwLock<usize>,
}

impl AppService {
    /// Local diagnostics only. Do not attach PID, memory or owner information
    /// to the general diagnostics report exposed over IPC.
    pub fn process_snapshot_ui(&self) -> crate::ipc::ProcessSnapshot {
        let active = self
            .active_cancellations
            .lock()
            .map_or(0, |running| running.len());
        self.proxy_processes.snapshot(active)
    }

    /// Subscribe before binding IPC so requests during GUI startup are retained.
    pub fn subscribe_launcher_requests(&self) -> watch::Receiver<()> {
        self.launcher_requests.subscribe()
    }

    /// Subscribes to app and file index changes so open UI views drop stale items.
    pub fn subscribe_index_changes_ui(&self) -> watch::Receiver<u64> {
        self.index_changes.subscribe()
    }

    /// Signals the local GUI to show the launcher. Returns `PlatformUnsupported`
    /// when the host has no subscribed UI.
    pub fn request_launcher(&self) -> DomainResult<()> {
        self.launcher_requests.send(()).map_err(|_| {
            DomainError::new(
                ErrorCode::PlatformUnsupported,
                "DoTools 正以无界面模式运行。请先退出无界面宿主，再打开桌面版。",
            )
        })
    }

    /// Opens the local data directory with OS backends and performs startup recovery.
    /// This blocks on database migrations and filesystem access.
    pub fn open_default(data_root: impl AsRef<Path>, safe_mode: bool) -> DomainResult<Arc<Self>> {
        let storage = Storage::open(data_root)?;
        Self::with_backends(
            storage,
            safe_mode,
            Arc::new(OsPlatformActions),
            Arc::new(OsNotificationBackend),
            Arc::new(OsClipboardBackend),
        )
    }

    /// Constructs a shared host with the supplied storage and platform adapters.
    /// Restores settings, reconciles interrupted work and populates the search index.
    /// Call once at startup, before accepting commands.
    pub fn with_backends(
        storage: Storage,
        safe_mode: bool,
        platform_actions: Arc<dyn PlatformActions>,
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
            file_aliases: file_aliases::AliasTable::load(&storage),
            storage,
            safe_mode,
            plugins,
            executor,
            reminders,
            search_index,
            index_refresh: Mutex::new(()),
            file_scanner: Mutex::new(()),
            apps_published: Mutex::new(false),
            platform_actions,
            notifier,
            clipboard,
            clipboard_capture: Mutex::new(capture),
            clipboard_changes: watch::channel(()).0,
            ipc_online: AtomicBool::new(false),
            proxy_processes: Default::default(),
            index_degraded: AtomicBool::new(false),
            reminder_worker: workers::Health::default(),
            clipboard_worker: workers::Health::default(),
            mcp_read_only: AtomicBool::new(persisted_read_only),
            launcher_requests: watch::channel(()).0,
            plugin_changes: watch::channel(()).0,
            index_changes: watch::channel(0).0,
            app_roots_check: tokio::sync::Notify::new(),
            active_cancellations: Mutex::new(HashMap::new()),
            plugin_logs: Mutex::new(HashMap::new()),
            hotkey_registered: RwLock::new(false),
            indexed_apps_count: RwLock::new(0),
        });

        if svc.refresh_index_from_storage().is_err() {
            svc.index_degraded.store(true, Ordering::Relaxed);
            tracing::warn!("initial local search index is unavailable");
        }
        Ok(svc)
    }

    /// Returns active plugin manifests passing Safe Mode and platform checks. Shared by Tier-1 search indexing and Home Grid snapshot construction.
    pub(crate) fn eligible_active_plugin_manifests(
        &self,
        mut disabled: Option<&mut Vec<String>>,
    ) -> DomainResult<Vec<(PluginManifest, dotools_protocol::PluginOrigin)>> {
        if self.safe_mode {
            return Ok(Vec::new());
        }
        let inventory = self.storage.plugin_inventory()?;
        let mut manifests = Vec::new();
        for (rec, json) in inventory.bound_manifests() {
            if (rec.status == PluginStatus::Active
                || (rec.status == PluginStatus::Disabled && disabled.is_some()))
                && let Ok(manifest) = dotools_protocol::parse_strict_plugin_str(json)
            {
                if manifest.require_current_platform().is_err() {
                    continue;
                }
                if rec.status == PluginStatus::Disabled {
                    if let Some(words) = &mut disabled {
                        words.extend(manifest.keyword_triggers().map(str::to_owned));
                    }
                    continue;
                }
                // Display and rank the last writer without transferring ownership.
                let display_origin = if rec.origin == dotools_protocol::PluginOrigin::UserManual
                    && rec.modified_by_ai
                {
                    dotools_protocol::PluginOrigin::AiCreated
                } else {
                    rec.origin
                };
                manifests.push((manifest, display_origin));
            }
        }
        Ok(manifests)
    }

    /// Rebuilds in-memory Tier-1 index from history and active plugins (skipped in safe mode).
    /// Also filters out history referencing deleted or disabled plugins.
    pub(crate) fn refresh_index_from_storage(&self) -> DomainResult<()> {
        // Serialize snapshot construction through publication so a slower
        // refresh cannot overwrite a newer revision. Searches may still read
        // the current index while the database snapshot is being assembled.
        let _refresh = self.index_refresh.lock().map_err(|_| {
            DomainError::new(ErrorCode::Internal, "search index refresh lock poisoned")
        })?;
        let mut history = self.storage.list_recent_history(200)?;

        let mut disabled = Vec::new();
        let manifests = self.eligible_active_plugin_manifests(Some(&mut disabled))?;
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

        let mut idx = self
            .search_index
            .write()
            .map_err(|_| DomainError::new(ErrorCode::Internal, "search index lock poisoned"))?;
        idx.clear_plugins();
        idx.register_disabled_keywords(disabled);
        idx.set_recent(&history);

        for (manifest, origin) in manifests {
            idx.index_plugin_with_origin(&manifest, origin);
        }
        self.index_degraded.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// Indexes discovered OS applications into Tier-1 search index (run off UI thread).
    pub fn index_discovered_apps(&self, apps: &[DiscoveredApp]) -> DomainResult<usize> {
        self.publish_apps(apps)?;
        Ok(apps.len())
    }

    fn publish_apps(&self, apps: &[DiscoveredApp]) -> DomainResult<usize> {
        // Serialize catalog and search updates without holding the live index
        // lock during OS discovery, comparison or alias construction.
        let mut published = self.apps_published.lock().map_err(|_| {
            DomainError::new(ErrorCode::Internal, "application update lock poisoned")
        })?;
        let changed = self.plugins.app_catalog().replace_counted(apps)?;
        if changed == 0 && *published {
            return Ok(0);
        }
        *published = false;
        let mut snapshot = SearchIndex::default();
        for app in apps {
            snapshot.index_app(app);
        }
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
        self.index_changes.send_modify(|n| *n = n.wrapping_add(1));
        *published = true;
        Ok(changed)
    }

    /// Discovers installed applications synchronously and indexes their launch targets.
    pub fn scan_os_apps(&self) -> DomainResult<usize> {
        self.refresh_os_apps(discover_installed_apps)
    }

    fn refresh_os_apps(
        &self,
        discover: impl FnOnce() -> Vec<DiscoveredApp>,
    ) -> DomainResult<usize> {
        #[cfg(debug_assertions)]
        let started = std::time::Instant::now();
        let apps = discover();
        #[cfg(debug_assertions)]
        let discovery_us = started.elapsed().as_micros() as u64;
        let _changed = self.publish_apps(&apps)?;
        #[cfg(debug_assertions)]
        tracing::debug!(
            target: "dotools_index",
            scanned = apps.len(),
            changed = _changed,
            discovery_us,
            elapsed_us = started.elapsed().as_micros() as u64,
            "apps"
        );
        Ok(apps.len())
    }

    /// Undoes the advertised AI change only at the displayed revision.
    /// New AI items are disabled. Manual items return to their prior state.
    pub fn undo_auto_shortcut_ui(&self, id: &str, revision: u64) -> DomainResult<()> {
        self.plugins.undo_ai_change_internal(id, revision)?;
        self.refresh_plugin_index()
    }

    /// Updates the diagnostic flag after a hotkey registration attempt.
    pub fn set_hotkey_registered(&self, ok: bool) {
        if let Ok(mut flag) = self.hotkey_registered.write() {
            *flag = ok;
        }
    }

    /// Synchronous Tier-1 search combining built-in instant calculators/DevTools with indexed results.
    pub fn search_local(&self, query: &str, limit: usize) -> DomainResult<Vec<SearchItem>> {
        self.search_local_with_history(query, limit, true)
    }

    /// Tier-1 search with explicit history isolation (`include_history = false` prevents
    /// usage weighting and results sourced only from history).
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
        self.search_with_context(query, limit, include_history, allow, false)
            .map(|(search, _)| search.items)
    }

    /// Only native launcher queries get the disabled-keyword signal. IPC
    /// never gains a way to probe for private keywords via result order.
    pub fn search_launcher_ui(
        &self,
        query: &str,
        limit: usize,
    ) -> DomainResult<(LauncherSearch, bool)> {
        let (mut result, guard) = self.search_with_context(query, limit, true, |_| true, true)?;
        if !guard && limit > 0 && result.calculation.is_none() {
            self.include_file_alias(query, &mut result.items, limit);
            match direct_input::candidate(query) {
                Ok(Some(item)) => {
                    // Enter acts on the first row. A fuzzy path must not take
                    // precedence over an explicit destination. Keep higher
                    // ranked apps, shortcuts and local aliases in place.
                    let fuzzy_path = |other: &SearchItem| {
                        matches!(other.kind, ItemKind::Directory | ItemKind::File)
                            && other.badge.as_deref() != Some("file-alias")
                    };
                    // Promote an indexed directory to the validated direct
                    // row so activation repeats the local path checks.
                    result
                        .items
                        .retain(|other| !fuzzy_path(other) || other.target != item.target);
                    if !result.items.iter().any(|other| other.target == item.target) {
                        let at = result
                            .items
                            .iter()
                            .position(fuzzy_path)
                            .unwrap_or(result.items.len());
                        result.items.insert(at, item);
                        result.items.truncate(limit);
                    }
                }
                Err(hint) if result.items.is_empty() => result.direct_hint = Some(hint),
                _ => {}
            }
        }
        Ok((result, guard))
    }

    fn search_with_context(
        &self,
        query: &str,
        limit: usize,
        include_history: bool,
        allow: impl Fn(ItemKind) -> bool,
        launcher: bool,
    ) -> DomainResult<(LauncherSearch, bool)> {
        if limit == 0 {
            return Ok((LauncherSearch::default(), false));
        }
        let (
            LauncherSearch {
                items: mut results,
                calculation,
                ..
            },
            files_first,
        ) = evaluate_search_builtins(query);
        results.retain(|item| allow(item.kind));
        results.truncate(limit);
        let idx = self
            .search_index
            .read()
            .map_err(|_| DomainError::new(ErrorCode::Internal, "search index lock poisoned"))?;
        if !results.is_empty() && files_first {
            let mut indexed = idx.search_filtered(query, limit, include_history, allow);
            indexed.extend(
                results
                    .into_iter()
                    .take(limit.saturating_sub(indexed.len())),
            );
            return Ok((
                LauncherSearch {
                    items: indexed,
                    calculation,
                    direct_hint: None,
                },
                false,
            ));
        }
        let remaining = limit.saturating_sub(results.len());
        if remaining > 0 {
            results.extend(idx.search_filtered(query, remaining, include_history, allow));
        }
        let guard =
            launcher && remaining == limit && idx.guard_disabled_keyword(query, &mut results);
        Ok((
            LauncherSearch {
                items: results,
                calculation,
                direct_hint: None,
            },
            guard,
        ))
    }

    /// Activates a selected launcher item from the native UI and records history ONLY on success (PRD §7.2).
    pub async fn activate_ui_item(
        &self,
        item: &SearchItem,
        input: &str,
        privacy_mode: bool,
    ) -> DomainResult<ActionExecutionResult> {
        if direct_input::is_direct(item) {
            return self.activate_direct(item, input);
        }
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
                if let Err(error) = self
                    .check_open_path(item, input, path)
                    .and_then(|()| self.platform_actions.open_path(path))
                {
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
                    message: format!("Submitted open request for {path}"),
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
                let (op_id, outcome, message, _) = self
                    .run_plugin("host_ui", plugin_id, effective_input, Some(item))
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

        // Never persist dynamic built-in command outputs (UUID/timestamp/calculator) into history.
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
                if item.badge.as_deref() == Some("file-alias") {
                    // A normal Recent row has no alias text in the search box.
                    let mut recent = item.clone();
                    recent.badge = None;
                    idx.record_execution(&recent, ExecutionOutcome::Succeeded, false);
                } else {
                    idx.record_execution(item, ExecutionOutcome::Succeeded, false);
                }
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

    /// Read a page with current pin rank and cleanup availability for the launcher.
    pub fn clipboard_window_ui(
        &self,
        query: &str,
        offset: usize,
        limit: usize,
        pin: Option<&str>,
    ) -> DomainResult<crate::ClipboardWindow> {
        self.storage
            .clipboard_window(Some(query), offset, limit, pin)
    }

    /// Loads full text on demand. Non-text entries yield `None` and missing IDs yield `NotFound`.
    pub fn clipboard_text_ui(&self, id: &str) -> DomainResult<Option<String>> {
        let entry = self.storage.clipboard_entry(id)?.ok_or_else(|| {
            DomainError::new(ErrorCode::NotFound, "clipboard item no longer exists")
        })?;
        Ok(entry.text_content)
    }

    /// Signals IPC changes and shortcut undo once their search results are
    /// visible. Native editors refresh directly on completion.
    pub fn subscribe_plugin_changes_ui(&self) -> watch::Receiver<()> {
        self.plugin_changes.subscribe()
    }

    fn refresh_plugin_index(&self) -> DomainResult<()> {
        self.refresh_index_from_storage().inspect_err(|err| {
            self.index_degraded.store(true, Ordering::Relaxed);
            tracing::warn!("search index refresh after plugin change failed: {err}");
        })?;
        self.plugin_changes.send_replace(());
        Ok(())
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

    /// Replaces and audits a complete grant set. For independent toggles, prefer
    /// [Self::update_client_grant_field_ui] to avoid overwriting concurrent edits.
    pub fn set_client_grants_ui(&self, grants: &ClientPrivacyGrants) -> DomainResult<()> {
        self.storage.save_client_grants(grants)
    }

    /// Loads recent audit summaries for local review, omitting raw event details.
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

    /// Returns all locally stored client privacy settings.
    pub fn list_mcp_client_grants_ui(&self) -> DomainResult<Vec<ClientPrivacyGrants>> {
        Ok(self
            .storage
            .list_mcp_client_access()?
            .into_iter()
            .map(|client| client.grants)
            .collect())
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

    /// Loads client labels, last connection times, pairing state and grants for review.
    pub fn list_mcp_client_access_ui(&self) -> DomainResult<Vec<crate::McpClientAccess>> {
        self.storage.list_mcp_client_access()
    }

    /// Returns an explicit profile path when the host uses a non-default data directory.
    pub fn custom_profile_data_dir(&self) -> Option<std::path::PathBuf> {
        resolve_custom_profile_data_dir(self.storage.paths().root.as_path())
    }

    /// Inspects local MCP client configuration files for this host and profile.
    pub fn detect_mcp_clients_ui(&self) -> DomainResult<Vec<McpClientStatus>> {
        let bin = resolve_dotools_binary()?;
        let custom = self.custom_profile_data_dir();
        let mut clients = detect_all_clients(&bin, custom.as_deref());
        for client in &mut clients {
            if !client.client_found && client.target != McpClientTarget::ClaudeCode {
                let name = if client.target == McpClientTarget::ClaudeDesktop {
                    "Claude"
                } else {
                    client.target.display_name()
                };
                client.client_found = self
                    .search_filtered(name, 20, false, |kind| kind == ItemKind::Application)?
                    .iter()
                    .any(|app| {
                        app.title.eq_ignore_ascii_case(name)
                            || app.title.eq_ignore_ascii_case(client.target.display_name())
                    });
            }
        }
        Ok(clients)
    }

    /// Writes this host's configuration to the selected client, then audits the change.
    /// The file may already have changed if audit logging fails.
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

    /// Removes the selected client's matching DoTools configuration, then audits it.
    /// The file may already have changed if audit logging fails.
    pub fn uninstall_mcp_client_ui(
        &self,
        target: McpClientTarget,
        options: McpRemovalOptions,
    ) -> DomainResult<McpInstallOutcome> {
        let bin = resolve_dotools_binary()?;
        let custom = self.custom_profile_data_dir();
        let outcome =
            uninstall_client_config_with_options(target, &bin, custom.as_deref(), false, options)?;
        self.storage.append_audit_log(
            "host_ui",
            "mcp_client_uninstall",
            Some(target.id()),
            &serde_json::json!({
                "config_path": outcome.config_path,
                "delete_backups": options.delete_backups,
                "forget_identity": options.forget_identity,
                "changed": outcome.changed,
            }),
        )?;
        Ok(outcome)
    }

    /// Writes text to the system clipboard for a local user action.
    pub fn copy_text_to_clipboard_ui(&self, text: &str) -> DomainResult<()> {
        self.clipboard.write_text(text)
    }

    /// Combines the saved preference and current environment restrictions.
    pub fn mcp_write_guard(&self) -> McpWriteGuardStatus {
        let enforced_by_env = mcp_read_only_enforced_by_env();
        let read_only = enforced_by_env || self.mcp_read_only.load(Ordering::Relaxed);
        McpWriteGuardStatus {
            read_only,
            enforced_by_env,
        }
    }

    /// Returns the saved read-only preference before applying environment restrictions.
    pub fn persisted_mcp_read_only(&self) -> bool {
        self.mcp_read_only.load(Ordering::Relaxed)
    }

    /// Persists and audits the preference, then returns the effective write policy.
    /// An environment restriction remains in force when the preference is cleared.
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

    /// Executes one immutable plugin revision and returns operation ID, outcome and summary.
    /// Supply the authenticated actor. The `host_ui` identity is reserved for the native
    /// host. Safe mode disables execution and remote actors face extra permission checks.
    pub async fn run_plugin_by_id(
        &self,
        actor_client_id: &str,
        plugin_id: &str,
        input: &str,
    ) -> DomainResult<(String, ExecutionOutcome, String)> {
        self.run_plugin(actor_client_id, plugin_id, input, None)
            .await
            .map(|(id, outcome, message, _)| (id, outcome, message))
    }

    async fn run_plugin(
        &self,
        actor_client_id: &str,
        plugin_id: &str,
        input: &str,
        selected: Option<&SearchItem>,
    ) -> DomainResult<(
        String,
        ExecutionOutcome,
        String,
        Option<dotools_protocol::HandoverProgress>,
    )> {
        if self.safe_mode {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "third-party plugins are disabled in Safe Mode",
            ));
        }
        // Compare against the exact snapshot sent to the executor. Checking
        // the cache before loading by ID would leave a second race window.
        let (record, manifest) = self.plugins.execution_snapshot(plugin_id)?;
        if let Some(selected) = selected {
            let mut templates = manifest.search_templates().peekable();
            let sends_query = templates.peek().is_some();
            let previewed = selected.launch_preview.is_some();
            let changed = selected.launch_manifest_digest.as_ref() != Some(&record.content_hash);
            if (sends_query && !previewed)
                || (changed
                    && (selected.launch_manifest_digest.is_some()
                        || previewed
                        || manifest.has_high_risk_permissions()))
            {
                return Err(DomainError::new(
                    ErrorCode::RevisionConflict,
                    "The displayed plugin changed. Refresh and review the new target before launching.",
                ));
            }
            if templates.any(|raw| dotools_protocol::template_destination(raw).is_none()) {
                return Err(DomainError::new(
                    ErrorCode::PermissionDenied,
                    "The launcher requires a fixed search template destination.",
                ));
            }
        }
        if actor_client_id != "host_ui"
            && manifest
                .permissions
                .iter()
                .any(dotools_protocol::Permission::is_high_risk)
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "run high-risk actions from the local launcher",
            ));
        }

        let notifier = notifications::CallerNotifier::new(self, actor_client_id);
        if manifest
            .permissions
            .contains(&dotools_protocol::Permission::Notify)
        {
            notifier.authorize()?;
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
            .execute_with_notifier(
                &manifest,
                &manifest.permissions,
                input,
                cancel_rx,
                Some(&notifier),
            )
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
                // Keep the full instructions only for launcher-initiated runs.
                // IPC projections strip the private result, and logs use summary.
                let mut details = serde_json::json!({
                    "outcome": report.outcome,
                    "steps_count": report.steps.len(),
                    "steps": steps,
                });
                if actor_client_id == "host_ui"
                    && let Some(message) = &report.handover_message
                {
                    details["handover_message"] = serde_json::Value::String(message.clone());
                }
                let handover = (report.outcome == ExecutionOutcome::HandoverRequired).then(|| {
                    let total = manifest
                        .workflow
                        .as_ref()
                        .map_or(1, |workflow| workflow.steps.len());
                    dotools_protocol::HandoverProgress {
                        step: (!steps.is_empty()).then_some(steps.len()),
                        remaining_steps: total.saturating_sub(steps.len()),
                        can_resume: false,
                    }
                });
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
                    result_json: Some(details.to_string()),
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
                        None,
                    ));
                }
                Ok((op_id, report.outcome, summary_msg, handover))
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

    /// Formats recent execution statuses, step outcomes and attempt counts for the UI.
    pub fn recent_plugin_runs_ui(&self) -> DomainResult<Vec<dotools_protocol::OperationRecord>> {
        self.storage.recent_plugin_runs()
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

    /// Returns at most `limit` recent redacted lines from this host's in-memory log.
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

    /// Collects host health, permissions and counts. The directory size scan and
    /// SQLite queries block, so collect this report away from the UI thread.
    pub async fn diagnostics_report(&self) -> DomainResult<DiagnosticReport> {
        let policy = self.clipboard_policy();
        let clipboard_stats = self.storage.clipboard_stats(&policy)?;
        let active_plugins =
            self.storage
                .list_display_plugins(None, Some(PluginStatus::Active), None);
        let plugin_query_failed = active_plugins.is_err();
        let active_plugins = active_plugins.unwrap_or_default().len();
        let active_reminders = self.storage.list_reminders(false)?.len();
        let connected_mcp_clients = self
            .storage
            .list_mcp_client_access()?
            .into_iter()
            .map(|client| client.grants.client_id)
            .collect();
        let notification_permission = self.notifier.permission_status().await;
        let (indexed_files, file_index_truncated) = self
            .search_index
            .read()
            .map(|i| (i.indexed_files(), i.file_index_truncated()))
            .unwrap_or_default();
        let indexed_apps = self.indexed_apps_count.read().map(|c| *c).unwrap_or(0);
        let hotkey_registered = self.hotkey_registered.read().map(|b| *b).unwrap_or(false);

        Ok(DiagnosticReport {
            reminder_worker: self.reminder_worker.status(),
            clipboard_worker: self.clipboard_worker.status(),
            storage_degraded: self.storage.skipped_records()
                || self.index_degraded.load(Ordering::Relaxed)
                || plugin_query_failed,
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
            pending_approvals: 0, // Compatibility with older diagnostics clients.
            active_reminders,
            clipboard_stats,
            data_dir_bytes: self.storage.paths().total_bytes(),
            connected_mcp_clients,
        })
    }

    /// Loads up to `limit` recent successful launches for the local user.
    pub fn list_recent_history_ui(&self, limit: usize) -> DomainResult<Vec<HistoryEntry>> {
        self.storage.list_recent_history(limit)
    }

    /// Looks up the plugin and loads its active revision's manifest.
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
