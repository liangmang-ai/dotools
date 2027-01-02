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
    pinned: bool,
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
        pinned,
        stale,
    }
}

impl AppService {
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

    /// Returns a complete, policy-filtered `(recent, pinned)` snapshot for the empty-state
    /// launcher Home Grid without truncation by a fixed search cap, excluding private
    /// Clipboard/Reminder data and sharing Safe Mode / platform / AI-conflict eligibility.
    pub fn home_grid_snapshot_ui(
        &self,
        recent_limit: usize,
    ) -> DomainResult<(Vec<SearchItem>, Vec<SearchItem>)> {
        let pinned_rows = self.storage.list_pinned_items()?;
        let recent_rows = self.storage.list_recent_history(recent_limit)?;

        let catalog_limit = pinned_rows
            .len()
            .saturating_add(recent_rows.len())
            .saturating_add(32);
        let catalog = self.search_local("", catalog_limit).unwrap_or_default();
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

        let pinned_ids: std::collections::HashSet<String> = pinned_rows
            .iter()
            .map(|row| row.item_id.0.clone())
            .collect();

        let mut pinned_items = Vec::with_capacity(pinned_rows.len());
        for row in pinned_rows {
            if !keep_policy(row.kind, &row.target) {
                continue;
            }
            let item = if let Some(mut existing) = by_id.get(&row.item_id.0).cloned() {
                existing.pinned = true;
                existing
            } else {
                synthesize_home_item(
                    row.item_id,
                    row.kind,
                    row.title,
                    row.subtitle,
                    row.target,
                    true,
                    false,
                )
            };
            pinned_items.push(item);
        }

        let mut recent_items = Vec::with_capacity(recent_rows.len());
        for row in recent_rows {
            if row.use_count == 0 || !keep_policy(row.kind, &row.target) {
                continue;
            }
            let is_pinned = pinned_ids.contains(&row.item_id.0);
            let item = if let Some(mut existing) = by_id.get(&row.item_id.0).cloned() {
                existing.pinned = is_pinned;
                existing
            } else {
                synthesize_home_item(
                    row.item_id,
                    row.kind,
                    row.title,
                    row.subtitle,
                    row.target,
                    is_pinned,
                    row.stale,
                )
            };
            recent_items.push(item);
        }

        // A directly loaded pin/history row may have missed the ranked
        // catalog (including an older, noncanonical item ID).
        let index = self
            .search_index
            .read()
            .map_err(|_| DomainError::new(ErrorCode::Internal, "search index lock poisoned"))?;
        for item in recent_items.iter_mut().chain(&mut pinned_items) {
            if item.launch_manifest_digest.is_none() {
                index.bind_plugin_launch(item);
            }
        }
        Ok((recent_items, pinned_items))
    }

    /// Instant results carry a one-off copy action which a stored target cannot recreate.
    pub fn can_pin_item(kind: ItemKind) -> bool {
        !matches!(kind, ItemKind::Calculator | ItemKind::BuiltinCommand)
    }

    /// Updates a pin and refreshes the index. Transient results cannot be pinned.
    pub fn set_item_pinned_ui(&self, item: &SearchItem, pinned: bool) -> DomainResult<()> {
        if pinned {
            if !Self::can_pin_item(item.kind) {
                return Err(DomainError::new(
                    ErrorCode::ValidationFailed,
                    "即时计算和内置命令不能置顶",
                ));
            }
            self.storage.pin_item(
                &item.id,
                item.kind,
                &item.title,
                item.subtitle.as_deref(),
                &item.target,
            )?;
        } else {
            self.storage.unpin_item(&item.id.0)?;
        }
        self.refresh_index_from_storage()
    }

    /// Removes a launch from history and rebuilds the corresponding search data.
    pub fn remove_history_ui(&self, id: &str) -> DomainResult<()> {
        self.storage.remove_history_entry(id)?;
        self.refresh_index_from_storage()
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
