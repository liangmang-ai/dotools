//! Operations available to the local launcher. Keep persistence, policy and
//! in-memory index invalidation together instead of exposing database handles.
use super::*;
use dotools_protocol::{
    IfRunningPolicy, ItemId, NotificationPermissionStatus, PluginRevisionRecord,
    ReminderDefinition, ReminderOccurrence, ScheduleSpec,
};

const HOTKEY_SETTING: &str = "launcher.hotkey";
const LOGIN_PROMPT_DISMISSED: &str = "launcher.dismissed-login-prompt";
const LANGUAGE_SETTING: &str = "launcher.language";
const THEME_MODE_SETTING: &str = "launcher.theme-mode";

fn synthesize_home_item(
    id: ItemId,
    kind: ItemKind,
    title: String,
    subtitle: Option<String>,
    target: ItemTarget,
    stale: bool,
) -> SearchItem {
    let primary_action = match &target {
        ItemTarget::Application { app_id, path } => ActionSpec::LaunchApp {
            app_id: if path.is_empty() {
                app_id.clone()
            } else {
                path.clone()
            },
            args: Vec::new(),
            if_running: IfRunningPolicy::default(),
        },
        ItemTarget::File { path } | ItemTarget::Directory { path } => {
            ActionSpec::OpenPath { path: path.clone() }
        }
        ItemTarget::Url { url } => ActionSpec::OpenUrl { url: url.clone() },
        ItemTarget::Plugin { plugin_id } => ActionSpec::RunPlugin {
            plugin_id: plugin_id.clone(),
            input: None,
        },
        ItemTarget::Builtin { .. } => ActionSpec::ClipboardSet {
            text: title.clone(),
        },
    };
    SearchItem {
        id,
        kind,
        title,
        subtitle,
        icon: None,
        target,
        primary_action,
        secondary_actions: Vec::new(),
        launch_preview: None,
        launch_manifest_digest: None,
        shortcut_label: None,
        source_hint: None,
        badge: None,
        stale,
    }
}

impl AppService {
    /// An explicitly pasted file is not indexed or recorded in history.
    /// Build a transient copy/reveal target without reading file metadata
    /// on the render thread. The shell action resolves its actual type.
    pub fn pasted_file_ui(&self, path: &str) -> Option<SearchItem> {
        let local = Path::new(path);
        if !local.is_absolute() || path.chars().any(dotools_protocol::is_unsafe_display_char) {
            return None;
        }
        #[cfg(windows)]
        if !matches!(local.components().next(), Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
        {
            return None;
        }
        let mut item = synthesize_home_item(
            ItemId::new(format!("path:{path}")),
            ItemKind::File,
            local.file_name()?.to_str()?.to_owned(),
            Some(path.to_owned()),
            ItemTarget::File {
                path: path.to_owned(),
            },
            false,
        );
        item.badge = Some("pasted-path".into());
        Some(item)
    }

    /// Reports whether the host started with third-party plugin execution disabled.
    pub fn safe_mode(&self) -> bool {
        self.safe_mode
    }

    /// Returns the local cache directory path under the profile data root.
    pub fn cache_dir_ui(&self) -> std::path::PathBuf {
        self.storage.paths().root.join("cache")
    }

    /// Returns the saved locale or None before the first language change.
    pub fn launcher_language_ui(&self) -> DomainResult<Option<String>> {
        self.storage.get_host_setting(LANGUAGE_SETTING)
    }

    /// Save a supported language preference for subsequent desktop launches.
    pub fn set_launcher_language_ui(&self, mode: &str) -> DomainResult<()> {
        if !matches!(mode, "system" | "zh-CN" | "en-US") {
            return Err(dotools_protocol::DomainError::new(
                dotools_protocol::ErrorCode::ValidationFailed,
                "unsupported launcher language",
            ));
        }
        self.storage.set_host_setting(LANGUAGE_SETTING, mode)
    }

    /// Reads the saved launcher theme mode preference (`"system"`, `"light"`, or `"dark"`).
    pub fn launcher_theme_mode_ui(&self) -> DomainResult<Option<String>> {
        self.storage.get_host_setting(THEME_MODE_SETTING)
    }

    /// Persists the launcher theme mode preference.
    pub fn set_launcher_theme_mode_ui(&self, mode: &str) -> DomainResult<()> {
        self.storage.set_host_setting(THEME_MODE_SETTING, mode)
    }

    /// Return successful launches in recency order. Resolve current titles and actions
    /// from the catalog while retaining the stored target for unavailable entries.
    pub fn home_grid_snapshot_ui(&self, recent_limit: usize) -> DomainResult<Vec<SearchItem>> {
        let recent_rows = self.storage.list_recent_history(recent_limit)?;
        let catalog = self.search_local("", recent_rows.len())?;
        let by_id: std::collections::HashMap<String, SearchItem> = catalog
            .into_iter()
            .map(|item| (item.id.0.clone(), item))
            .collect();

        let active_plugin_ids: std::collections::HashSet<String> = self
            .eligible_active_plugin_manifests(None)?
            .into_iter()
            .map(|(manifest, _)| manifest.id)
            .collect();

        let keep_policy = |kind: ItemKind, target: &ItemTarget| -> bool {
            if matches!(kind, ItemKind::Clipboard | ItemKind::Reminder) {
                return false;
            }
            let is_plugin_item = matches!(
                kind,
                ItemKind::Plugin | ItemKind::Shortcut | ItemKind::Workflow
            );
            if self.safe_mode && is_plugin_item {
                return false;
            }
            if let ItemTarget::Plugin { plugin_id } = target {
                return active_plugin_ids.contains(plugin_id);
            }
            true
        };

        let mut recent_items = Vec::with_capacity(recent_rows.len());
        for row in recent_rows {
            if row.use_count == 0 || !keep_policy(row.kind, &row.target) {
                continue;
            }
            let item = by_id.get(&row.item_id.0).cloned().unwrap_or_else(|| {
                synthesize_home_item(
                    row.item_id,
                    row.kind,
                    row.title,
                    row.subtitle,
                    row.target,
                    row.stale,
                )
            });
            recent_items.push(item);
        }

        // A directly loaded history row may have missed the ranked
        // catalog (including an older, noncanonical item ID).
        let index = self
            .search_index
            .read()
            .map_err(|_| DomainError::new(ErrorCode::Internal, "search index lock poisoned"))?;
        for item in &mut recent_items {
            if item.launch_manifest_digest.is_none() {
                index.bind_plugin_launch(item);
            }
        }
        Ok(recent_items)
    }

    /// Changes whether a clipboard entry is retained during ordinary clearing.
    pub fn set_clipboard_pinned_ui(&self, id: &str, pinned: bool) -> DomainResult<()> {
        self.storage.set_clipboard_pinned(id, pinned)
    }

    /// Deletes a specific entry even when the user had pinned it.
    pub fn delete_clipboard_entry_ui(&self, id: &str) -> DomainResult<()> {
        self.storage.delete_clipboard_entry(id)
    }

    /// Removes only unpinned entries and returns the number deleted.
    pub fn clear_unpinned_clipboard_ui(&self) -> DomainResult<usize> {
        self.storage.clear_clipboard(false)
    }

    /// Reads the saved launcher hotkey name, if the user chose one.
    pub fn launcher_hotkey_ui(&self) -> DomainResult<Option<String>> {
        self.storage.get_host_setting(HOTKEY_SETTING)
    }

    /// Saves the selected hotkey name. OS registration is handled by the caller.
    pub fn set_launcher_hotkey_ui(&self, name: &str) -> DomainResult<()> {
        self.storage.set_host_setting(HOTKEY_SETTING, name)
    }

    /// Checks whether the local user already dismissed the login-item prompt.
    pub fn login_prompt_dismissed_ui(&self) -> DomainResult<bool> {
        Ok(self
            .storage
            .get_host_setting(LOGIN_PROMPT_DISMISSED)?
            .is_some())
    }

    /// Remembers dismissal without changing the operating system's login settings.
    pub fn dismiss_login_prompt_ui(&self) -> DomainResult<()> {
        self.storage.set_host_setting(LOGIN_PROMPT_DISMISSED, "1")
    }

    /// Consumes a pending AI change notice for the launcher's undo action.
    pub fn take_new_shortcut_ui(&self) -> Option<PluginRecord> {
        self.plugins.take_new_shortcut_internal()
    }

    /// Lists every locally managed shortcut, plugin and workflow, or their deleted records.
    pub fn list_shortcuts_ui(&self, deleted: bool) -> DomainResult<Vec<PluginRecord>> {
        self.storage
            .list_display_plugins(None, deleted.then_some(PluginStatus::Deleted), None)
    }

    /// Lists damaged IDs for the local management screen only.
    pub fn unreadable_shortcuts_ui(&self) -> DomainResult<Vec<String>> {
        use dotools_storage::PluginStore;
        Ok(self.storage.plugin_inventory()?.unreadable)
    }

    /// Explicit local confirmation is required. No MCP command exposes this operation.
    pub fn discard_shortcut_ui(&self, id: &str) -> DomainResult<()> {
        self.storage.discard_unreadable_plugin(id)?;
        self.refresh_index_from_storage()
    }

    /// Looks up the latest plugin record for local inspection.
    pub fn plugin_record_ui(&self, id: &str) -> DomainResult<PluginRecord> {
        self.plugins.get_plugin(id)
    }

    /// Loads the manifest associated with the supplied plugin record.
    pub fn current_manifest_ui(&self, record: &PluginRecord) -> DomainResult<PluginManifest> {
        self.plugins.current_manifest(record)
    }

    /// Names an application that now takes precedence over this shortcut in search.
    pub fn conflicting_app_ui(&self, manifest: &PluginManifest) -> DomainResult<Option<String>> {
        Ok(self
            .plugins
            .app_catalog()
            .conflict(manifest)?
            .map(|conflict| conflict.application))
    }

    /// Loads a hash-bound prior definition for the local editor only. Never execute it.
    pub fn inspect_manifest_ui(&self, record: &PluginRecord) -> DomainResult<PluginManifest> {
        self.plugins.inspect_manifest_internal(record)
    }

    /// Reads a specific shortcut revision for preview or restoration.
    pub fn shortcut_revision_ui(
        &self,
        id: &str,
        revision: u64,
    ) -> DomainResult<PluginRevisionRecord> {
        self.plugins.shortcut_revision_internal(id, revision)
    }

    /// Resolves an application ID against the host's discovered app catalog.
    pub fn lookup_app_ui(&self, id: &str) -> DomainResult<DiscoveredApp> {
        self.plugins.app_catalog().lookup(id)
    }

    /// Indicates whether reminder data was skipped in the current session.
    pub fn skipped_reminders_ui(&self) -> bool {
        self.storage.skipped_reminders()
    }

    /// User-requested diagnostic. Never infer display from OS submission.
    pub async fn test_notification_ui(
        &self,
        body: &str,
    ) -> DomainResult<dotools_platform::NotificationReceipt> {
        super::notifications::CallerNotifier::new(self, "host_ui")
            .send_now("DoTools", body, None)
            .await
    }

    /// Lists active and inactive reminders, delivery attempts and notification permission.
    pub async fn list_reminders_ui(
        &self,
    ) -> DomainResult<(
        Vec<ReminderDefinition>,
        Vec<ReminderOccurrence>,
        NotificationPermissionStatus,
    )> {
        self.reminders.list_reminders(true).await
    }

    /// Creates a local reminder with a title and schedule and returns the saved definition.
    pub async fn create_reminder_ui(
        &self,
        title: String,
        schedule: ScheduleSpec,
    ) -> DomainResult<ReminderDefinition> {
        self.reminders
            .create_reminder(None, title, None, schedule, None)
            .await
            .map(|(def, _, _)| def)
    }

    /// Edits a reminder at the displayed revision. Omitting the schedule preserves
    /// the pending fire time. A stale revision requires reloading before retry.
    pub async fn update_reminder_ui(
        &self,
        id: &str,
        revision: u64,
        title: String,
        schedule: Option<ScheduleSpec>,
    ) -> DomainResult<ReminderDefinition> {
        self.reminders
            .update_reminder(id, revision, Some(title), None, schedule)
            .await
            .map(|(def, _, _)| def)
    }

    /// Cancels the selected reminder only if the displayed revision still matches.
    pub fn delete_reminder_ui(&self, id: &str, revision: u64) -> DomainResult<()> {
        self.reminders.delete_reminder(id, revision)
    }

    /// Processes due occurrences and returns the number handled, including missed
    /// or unsuccessful deliveries. The count does not guarantee OS notification display.
    pub async fn reconcile_reminders(&self, now: chrono::DateTime<Utc>) -> DomainResult<usize> {
        self.reminders.reconcile_due(now).await
    }
}
