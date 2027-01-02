//! Operations available to the local launcher. Keep persistence, policy and
//! in-memory index invalidation together instead of exposing database handles.
use super::*;
use dotools_protocol::{
    NotificationPermissionStatus, PluginKind, PluginRevisionRecord, ReminderDefinition,
    ReminderOccurrence, ScheduleSpec,
};

const HOTKEY_SETTING: &str = "launcher.hotkey";
const LOGIN_PROMPT_DISMISSED: &str = "launcher.dismissed-login-prompt";

impl AppService {
    /// Reports whether the host started with third-party plugin execution disabled.
    pub fn safe_mode(&self) -> bool {
        self.safe_mode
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

    /// Consumes a pending shortcut creation notice for the launcher's undo action.
    pub fn take_new_shortcut_ui(&self) -> Option<PluginRecord> {
        self.plugins.take_new_shortcut_internal()
    }

    /// Lists shortcuts for the active management screen or the deleted-items view.
    pub fn list_shortcuts_ui(&self, deleted: bool) -> DomainResult<Vec<PluginRecord>> {
        let mut records =
            self.plugins
                .list_plugins(None, deleted.then_some(PluginStatus::Deleted), None)?;
        records.retain(|record| record.kind == PluginKind::Shortcut);
        Ok(records)
    }

    /// Looks up the latest plugin record for local inspection.
    pub fn plugin_record_ui(&self, id: &str) -> DomainResult<PluginRecord> {
        self.plugins.get_plugin(id)
    }

    /// Loads the manifest associated with the supplied plugin record.
    pub fn current_manifest_ui(&self, record: &PluginRecord) -> DomainResult<PluginManifest> {
        self.plugins.current_manifest(record)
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
