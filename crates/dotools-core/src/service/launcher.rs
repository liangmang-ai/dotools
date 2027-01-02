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
    pub fn safe_mode(&self) -> bool {
        self.safe_mode
    }

    /// Instant results carry a one-off copy action which a stored target cannot recreate.
    pub fn can_pin_item(kind: ItemKind) -> bool {
        !matches!(kind, ItemKind::Calculator | ItemKind::BuiltinCommand)
    }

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

    pub fn remove_history_ui(&self, id: &str) -> DomainResult<()> {
        self.storage.remove_history_entry(id)?;
        self.refresh_index_from_storage()
    }

    pub fn set_clipboard_pinned_ui(&self, id: &str, pinned: bool) -> DomainResult<()> {
        self.storage.set_clipboard_pinned(id, pinned)
    }

    pub fn delete_clipboard_entry_ui(&self, id: &str) -> DomainResult<()> {
        self.storage.delete_clipboard_entry(id)
    }

    pub fn clear_unpinned_clipboard_ui(&self) -> DomainResult<usize> {
        self.storage.clear_clipboard(false)
    }

    pub fn launcher_hotkey_ui(&self) -> DomainResult<Option<String>> {
        self.storage.get_host_setting(HOTKEY_SETTING)
    }

    pub fn set_launcher_hotkey_ui(&self, name: &str) -> DomainResult<()> {
        self.storage.set_host_setting(HOTKEY_SETTING, name)
    }

    pub fn login_prompt_dismissed_ui(&self) -> DomainResult<bool> {
        Ok(self
            .storage
            .get_host_setting(LOGIN_PROMPT_DISMISSED)?
            .is_some())
    }

    pub fn dismiss_login_prompt_ui(&self) -> DomainResult<()> {
        self.storage.set_host_setting(LOGIN_PROMPT_DISMISSED, "1")
    }

    pub fn take_new_shortcut_ui(&self) -> Option<PluginRecord> {
        self.plugins.take_new_shortcut_internal()
    }

    pub fn list_shortcuts_ui(&self, deleted: bool) -> DomainResult<Vec<PluginRecord>> {
        let mut records =
            self.plugins
                .list_plugins(None, deleted.then_some(PluginStatus::Deleted), None)?;
        records.retain(|record| record.kind == PluginKind::Shortcut);
        Ok(records)
    }

    pub fn plugin_record_ui(&self, id: &str) -> DomainResult<PluginRecord> {
        self.plugins.get_plugin(id)
    }

    pub fn current_manifest_ui(&self, record: &PluginRecord) -> DomainResult<PluginManifest> {
        self.plugins.current_manifest(record)
    }

    pub fn shortcut_revision_ui(
        &self,
        id: &str,
        revision: u64,
    ) -> DomainResult<PluginRevisionRecord> {
        self.plugins.shortcut_revision_internal(id, revision)
    }

    pub fn lookup_app_ui(&self, id: &str) -> DomainResult<DiscoveredApp> {
        self.plugins.app_catalog().lookup(id)
    }

    pub async fn list_reminders_ui(
        &self,
    ) -> DomainResult<(
        Vec<ReminderDefinition>,
        Vec<ReminderOccurrence>,
        NotificationPermissionStatus,
    )> {
        self.reminders.list_reminders(true).await
    }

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

    pub fn delete_reminder_ui(&self, id: &str, revision: u64) -> DomainResult<()> {
        self.reminders.delete_reminder(id, revision)
    }

    pub async fn reconcile_reminders(&self, now: chrono::DateTime<Utc>) -> DomainResult<usize> {
        self.reminders.reconcile_due(now).await
    }
}
