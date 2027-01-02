pub mod clipboard;
pub mod history;
pub mod migrations;
pub mod operations;
pub mod paths;
pub mod plugins;
pub mod reminders;
mod storage_error;

#[cfg(test)]
mod retention_tests;
#[cfg(test)]
mod storage_error_tests;

pub use clipboard::ClipboardPreview;
pub use operations::McpClientAccess;
pub use paths::DataPaths;
pub use plugins::{ActivationPlan, IdempotencyLookup, IdempotencyRecord};
pub use storage_error::{corrupt_record, io as storage_io_error, json as storage_decode_error};

use chrono::{DateTime, Utc};
use dotools_protocol::{
    ApprovalRecord, ClientPrivacyGrants, ClipboardEntry, ClipboardPolicy, ClipboardStats,
    DomainError, DomainResult, DraftRecord, ErrorCode, HistoryEntry, ItemId, ItemKind, ItemTarget,
    OperationRecord, PinnedItem, PluginRecord, PluginRevisionRecord, PluginRuntime, PluginStatus,
    ReminderDefinition, ReminderOccurrence, ScheduleSpec,
};
use rusqlite::Connection;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Authoritative trait for plugin/draft/approval/idempotency persistence shared with `dotools-plugin`.
pub trait PluginStore: Send + Sync {
    fn activate_plugin(
        &self,
        plan: &ActivationPlan,
    ) -> DomainResult<(PluginRecord, Option<String>)>;
    fn get_plugin(&self, plugin_id: &str) -> DomainResult<Option<PluginRecord>>;
    fn list_plugins(
        &self,
        runtime: Option<PluginRuntime>,
        status: Option<PluginStatus>,
        keyword: Option<&str>,
    ) -> DomainResult<Vec<PluginRecord>>;
    fn get_plugin_revision(
        &self,
        plugin_id: &str,
        revision: u64,
    ) -> DomainResult<Option<PluginRevisionRecord>>;
    fn previous_content_revision(&self, plugin: &PluginRecord) -> DomainResult<Option<u64>>;
    fn update_plugin_status_cas(
        &self,
        plugin_id: &str,
        expected_revision: u64,
        new_status: PluginStatus,
        actor_client_id: &str,
        audit_action: &str,
    ) -> DomainResult<PluginRecord>;
    fn set_plugin_locked(&self, plugin_id: &str, locked: bool) -> DomainResult<PluginRecord>;
    fn save_draft(&self, draft: &DraftRecord) -> DomainResult<()>;
    fn get_draft(&self, draft_id: &str) -> DomainResult<Option<DraftRecord>>;
    fn save_approval_and_operation(
        &self,
        approval: &ApprovalRecord,
        operation: &OperationRecord,
    ) -> DomainResult<()>;
    fn get_approval(&self, operation_id: &str) -> DomainResult<Option<ApprovalRecord>>;
    fn list_pending_approvals(&self) -> DomainResult<Vec<ApprovalRecord>>;
    fn url_run_approved(&self, client: &str, record: &PluginRecord) -> DomainResult<bool>;
    fn upsert_operation(&self, op: &OperationRecord) -> DomainResult<()>;
    fn get_operation(&self, operation_id: &str) -> DomainResult<Option<OperationRecord>>;
    fn list_pending_operations(
        &self,
        client_id: Option<&str>,
    ) -> DomainResult<Vec<OperationRecord>>;
    fn check_idempotency(
        &self,
        client_id: &str,
        idempotency_key: &str,
        request_hash: &str,
    ) -> DomainResult<IdempotencyLookup>;
    fn save_idempotency(
        &self,
        client_id: &str,
        idempotency_key: &str,
        request_hash: &str,
        response_json: &str,
    ) -> DomainResult<()>;
    fn data_paths(&self) -> &DataPaths;
}

/// Thread-safe SQLite WAL storage handle owned exclusively by the single authoritative host.
#[derive(Clone)]
pub struct Storage {
    paths: DataPaths,
    conn: Arc<Mutex<Connection>>,
}

/// Run only after a committed explicit deletion. A reader can hold a snapshot
/// across the commit. Do not report a failed mutation and invite a duplicate.
fn checkpoint_after_delete(conn: &Connection) {
    match conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
        row.get::<_, i64>(0)
    }) {
        Ok(0) => {}
        Ok(_) => tracing::warn!("WAL truncation deferred while another reader is active"),
        Err(error) => tracing::warn!("WAL truncation after deletion failed: {error}"),
    }
}

fn prune_history(conn: &mut Connection) -> DomainResult<()> {
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(plugins::storage_err)?;
    let terminal = serde_json::to_string(dotools_protocol::OperationStatus::TERMINAL)
        .map_err(plugins::ser_err)?;
    tx.execute(
        r#"DELETE FROM operations
           WHERE julianday(updated_at) < julianday('now', '-30 days')
           AND status IN (SELECT json_quote(value) FROM json_each(?1))
           AND NOT EXISTS (SELECT 1 FROM approvals a
                 WHERE a.operation_id = operations.operation_id AND a.status = '"pending"')"#,
        [terminal],
    )
    .map_err(plugins::storage_err)?;
    tx.execute_batch(include_str!("retention.sql"))
        .map_err(plugins::storage_err)?;
    tx.commit().map_err(plugins::storage_err)
}

impl Storage {
    pub fn open(root_dir: impl AsRef<Path>) -> DomainResult<Self> {
        let paths = DataPaths::from_root(root_dir);
        paths.ensure_dirs()?;
        let mut conn = Connection::open(&paths.db_path)
            .map_err(|e| storage_error::sqlite("open database", e))?;
        migrations::configure_connection(&conn)?;
        migrations::run_migrations(&mut conn, &paths)?;
        reminders::quarantine_invalid_times(&mut conn)?;
        // Never unlink a snapshot until its deletion transaction has committed.
        // Maintenance failure must not keep an otherwise healthy host offline.
        if let Err(error) = prune_history(&mut conn) {
            tracing::warn!("history retention deferred until next startup: {error}");
        }
        let _ = plugins::cleanup_orphan_snapshots(&conn, &paths)?;
        Ok(Self {
            paths,
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn paths(&self) -> &DataPaths {
        &self.paths
    }

    fn lock_conn(&self) -> DomainResult<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::StorageError, "storage mutex poisoned"))
    }

    pub fn cleanup_orphan_snapshots(&self) -> DomainResult<usize> {
        let conn = self.lock_conn()?;
        plugins::cleanup_orphan_snapshots(&conn, &self.paths)
    }

    // --- Reminders ---

    pub fn insert_reminder_with_occurrence(
        &self,
        def: &ReminderDefinition,
        occ: Option<&ReminderOccurrence>,
    ) -> DomainResult<()> {
        let mut conn = self.lock_conn()?;
        reminders::insert_reminder_with_occurrence(&mut conn, def, occ)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_reminder_idempotent(
        &self,
        client_id: &str,
        idempotency_key: Option<&str>,
        request_hash: Option<&str>,
        def: &ReminderDefinition,
        occ: Option<&ReminderOccurrence>,
        response_json: Option<&str>,
    ) -> DomainResult<Option<String>> {
        let mut conn = self.lock_conn()?;
        reminders::insert_reminder_idempotent(
            &mut conn,
            client_id,
            idempotency_key,
            request_hash,
            def,
            occ,
            response_json,
        )
    }

    pub fn claim_next_due_occurrence(
        &self,
        now: DateTime<Utc>,
    ) -> DomainResult<Option<(ReminderDefinition, ReminderOccurrence)>> {
        let mut conn = self.lock_conn()?;
        reminders::claim_next_due_occurrence(&mut conn, now)
    }

    /// Claim a delivery and persist its next recurrence before notifying the OS.
    pub fn claim_and_reschedule(
        &self,
        now: DateTime<Utc>,
        next: impl Fn(
            &ReminderDefinition,
            &ReminderOccurrence,
        ) -> DomainResult<Option<ReminderOccurrence>>,
    ) -> DomainResult<Option<(ReminderDefinition, ReminderOccurrence)>> {
        let mut conn = self.lock_conn()?;
        reminders::claim_and_reschedule(&mut conn, now, next)
    }

    /// Restore daily schedules interrupted by a previous host version.
    pub fn restore_daily_schedules(
        &self,
        next: impl Fn(&ReminderDefinition, DateTime<Utc>) -> DomainResult<ReminderOccurrence>,
    ) -> DomainResult<()> {
        let mut conn = self.lock_conn()?;
        reminders::restore_daily_schedules(&mut conn, next)
    }

    /// Re-evaluate active, unclaimed reminders after a system time zone change.
    pub fn retime_pending_reminders(
        &self,
        next: impl Fn(&ScheduleSpec, DateTime<Utc>) -> DomainResult<Option<DateTime<Utc>>>,
    ) -> DomainResult<()> {
        let mut conn = self.lock_conn()?;
        reminders::retime_pending_reminders(&mut conn, next)
    }

    pub fn finalize_occurrence_and_schedule_next(
        &self,
        occ: &ReminderOccurrence,
        next_occ: Option<&ReminderOccurrence>,
        complete_def_revision: Option<u64>,
    ) -> DomainResult<()> {
        let mut conn = self.lock_conn()?;
        reminders::finalize_occurrence_and_schedule_next(
            &mut conn,
            occ,
            next_occ,
            complete_def_revision,
        )
    }

    pub fn complete_reminder_if_revision(
        &self,
        reminder_id: &str,
        expected_revision: u64,
    ) -> DomainResult<()> {
        let mut conn = self.lock_conn()?;
        reminders::complete_reminder_if_revision(&mut conn, reminder_id, expected_revision)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_reminder_cas_with_occurrence(
        &self,
        change: reminders::ReminderMutation<'_>,
        title: Option<String>,
        body: Option<String>,
        schedule: Option<ScheduleSpec>,
        new_occurrence_builder: impl FnOnce(
            &ReminderDefinition,
            Option<DateTime<Utc>>,
        ) -> DomainResult<Option<ReminderOccurrence>>,
    ) -> DomainResult<(ReminderDefinition, Option<ReminderOccurrence>)> {
        let mut conn = self.lock_conn()?;
        reminders::update_reminder_cas_with_occurrence(
            &mut conn,
            change,
            title,
            body,
            schedule,
            new_occurrence_builder,
        )
    }

    pub fn upsert_occurrence(&self, occ: &ReminderOccurrence) -> DomainResult<()> {
        let conn = self.lock_conn()?;
        reminders::upsert_occurrence_in_conn(&conn, occ)
    }

    pub fn get_reminder(&self, id: &str) -> DomainResult<Option<ReminderDefinition>> {
        let conn = self.lock_conn()?;
        reminders::get_reminder(&conn, id)
    }

    pub fn list_reminders(&self, include_inactive: bool) -> DomainResult<Vec<ReminderDefinition>> {
        let conn = self.lock_conn()?;
        reminders::list_reminders(&conn, include_inactive)
    }

    pub fn list_occurrences(
        &self,
        reminder_id: Option<&str>,
    ) -> DomainResult<Vec<ReminderOccurrence>> {
        let conn = self.lock_conn()?;
        reminders::list_occurrences(&conn, reminder_id)
    }

    pub fn list_due_occurrences(
        &self,
        now: DateTime<Utc>,
    ) -> DomainResult<Vec<ReminderOccurrence>> {
        let conn = self.lock_conn()?;
        reminders::list_due_occurrences(&conn, now)
    }

    pub fn update_reminder_cas(
        &self,
        reminder_id: &str,
        expected_revision: u64,
        title: Option<String>,
        body: Option<String>,
        schedule: Option<ScheduleSpec>,
    ) -> DomainResult<ReminderDefinition> {
        let mut conn = self.lock_conn()?;
        reminders::update_reminder_cas(
            &mut conn,
            reminder_id,
            expected_revision,
            title,
            body,
            schedule,
        )
    }

    pub fn cancel_reminder_cas(
        &self,
        reminder_id: &str,
        expected_revision: u64,
    ) -> DomainResult<()> {
        self.cancel_reminder_as(reminders::ReminderMutation {
            id: reminder_id,
            expected_revision,
            actor: "host_ui",
        })
    }

    pub fn cancel_reminder_as(&self, change: reminders::ReminderMutation<'_>) -> DomainResult<()> {
        let mut conn = self.lock_conn()?;
        reminders::cancel_reminder_cas(&mut conn, change)
    }

    // --- Clipboard ---

    pub fn record_text_clipboard(
        &self,
        policy: &ClipboardPolicy,
        text: &str,
        source_app: Option<String>,
    ) -> DomainResult<Option<ClipboardEntry>> {
        let mut conn = self.lock_conn()?;
        clipboard::record_text_clipboard(&mut conn, &self.paths, policy, text, source_app)
    }

    pub fn list_clipboard(
        &self,
        query: Option<&str>,
        limit: usize,
    ) -> DomainResult<Vec<ClipboardEntry>> {
        let conn = self.lock_conn()?;
        clipboard::list_clipboard(&conn, query, limit)
    }

    /// Returns a stable page ordered by pin and recency, plus its matching count.
    pub fn clipboard_page(
        &self,
        query: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> DomainResult<(Vec<ClipboardPreview>, usize)> {
        let conn = self.lock_conn()?;
        clipboard::clipboard_page(&conn, query, offset, limit)
    }

    pub fn clipboard_entry(&self, id: &str) -> DomainResult<Option<ClipboardEntry>> {
        let conn = self.lock_conn()?;
        clipboard::get_clipboard_entry(&conn, id)
    }

    pub fn set_clipboard_pinned(&self, id: &str, pinned: bool) -> DomainResult<()> {
        let conn = self.lock_conn()?;
        clipboard::set_clipboard_pinned(&conn, id, pinned)
    }

    pub fn delete_clipboard_entry(&self, id: &str) -> DomainResult<()> {
        let mut conn = self.lock_conn()?;
        clipboard::delete_clipboard_entry(&mut conn, &self.paths, id)
    }

    pub fn clear_clipboard(&self, include_pinned: bool) -> DomainResult<usize> {
        let mut conn = self.lock_conn()?;
        clipboard::clear_clipboard(&mut conn, &self.paths, include_pinned)
    }

    pub fn prune_expired_clipboard(&self, policy: &ClipboardPolicy) -> DomainResult<usize> {
        let mut conn = self.lock_conn()?;
        clipboard::prune_expired_clipboard(&mut conn, &self.paths, policy)
    }

    pub fn clipboard_stats(&self, policy: &ClipboardPolicy) -> DomainResult<ClipboardStats> {
        let conn = self.lock_conn()?;
        clipboard::clipboard_stats(&conn, policy)
    }

    // --- History & Pinned ---

    pub fn record_history_launch(
        &self,
        item_id: &ItemId,
        kind: ItemKind,
        title: &str,
        subtitle: Option<&str>,
        target: &ItemTarget,
    ) -> DomainResult<()> {
        let conn = self.lock_conn()?;
        history::record_history_launch(&conn, item_id, kind, title, subtitle, target)
    }

    pub fn list_recent_history(&self, limit: usize) -> DomainResult<Vec<HistoryEntry>> {
        let conn = self.lock_conn()?;
        history::list_recent_history(&conn, limit)
    }

    pub fn remove_history_entry(&self, item_id: &str) -> DomainResult<bool> {
        let conn = self.lock_conn()?;
        history::remove_history_entry(&conn, item_id)
    }

    pub fn clear_history(&self) -> DomainResult<usize> {
        let conn = self.lock_conn()?;
        history::clear_history(&conn)
    }

    pub fn mark_history_stale(&self, item_id: &str, stale: bool) -> DomainResult<()> {
        let conn = self.lock_conn()?;
        history::mark_history_stale(&conn, item_id, stale)
    }

    pub fn pin_item(
        &self,
        item_id: &ItemId,
        kind: ItemKind,
        title: &str,
        subtitle: Option<&str>,
        target: &ItemTarget,
    ) -> DomainResult<PinnedItem> {
        let mut conn = self.lock_conn()?;
        history::pin_item(&mut conn, item_id, kind, title, subtitle, target)
    }

    pub fn unpin_item(&self, item_id: &str) -> DomainResult<()> {
        let conn = self.lock_conn()?;
        history::unpin_item(&conn, item_id)
    }

    pub fn list_pinned_items(&self) -> DomainResult<Vec<PinnedItem>> {
        let conn = self.lock_conn()?;
        history::list_pinned_items(&conn)
    }

    // --- Privacy Grants & Audit ---

    pub fn get_or_create_client_grants(
        &self,
        client_id: &str,
    ) -> DomainResult<ClientPrivacyGrants> {
        let conn = self.lock_conn()?;
        operations::get_or_create_client_grants(&conn, client_id)
    }

    pub fn record_mcp_connection(&self, client_id: &str, label: &str) -> DomainResult<()> {
        let mut conn = self.lock_conn()?;
        operations::record_mcp_connection(&mut conn, client_id, label)
    }

    pub fn mcp_identity(&self, session: &str) -> DomainResult<String> {
        let conn = self.lock_conn()?;
        operations::mcp_identity(&conn, session)
    }

    pub fn set_mcp_pairing(&self, session: &str, identity: &str, linked: bool) -> DomainResult<()> {
        let mut conn = self.lock_conn()?;
        operations::set_mcp_pairing(&mut conn, session, identity, linked)
    }

    pub fn list_mcp_client_access(&self) -> DomainResult<Vec<McpClientAccess>> {
        let conn = self.lock_conn()?;
        operations::list_mcp_client_access(&conn)
    }

    pub fn save_client_grants(&self, grants: &ClientPrivacyGrants) -> DomainResult<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(plugins::storage_err)?;
        operations::save_client_grants(&tx, grants)?;
        operations::append_audit_log(
            &tx,
            "host_ui",
            "set_client_grants",
            Some(&grants.client_id),
            &serde_json::json!(grants),
        )?;
        tx.commit().map_err(plugins::storage_err)
    }

    pub fn list_mcp_clients(&self) -> DomainResult<Vec<String>> {
        let conn = self.lock_conn()?;
        operations::list_mcp_clients(&conn)
    }

    pub fn list_all_client_grants(&self) -> DomainResult<Vec<ClientPrivacyGrants>> {
        let conn = self.lock_conn()?;
        operations::list_all_client_grants(&conn)
    }

    pub fn get_host_setting(&self, key: &str) -> DomainResult<Option<String>> {
        let conn = self.lock_conn()?;
        operations::get_host_setting(&conn, key)
    }

    pub fn set_host_setting(&self, key: &str, value: &str) -> DomainResult<()> {
        let conn = self.lock_conn()?;
        operations::set_host_setting(&conn, key, value)
    }

    pub fn set_host_setting_with_audit(
        &self,
        key: &str,
        value: &str,
        actor_client_id: &str,
        audit_action: &str,
        audit_detail: &serde_json::Value,
    ) -> DomainResult<()> {
        let mut conn = self.lock_conn()?;
        operations::set_host_setting_with_audit(
            &mut conn,
            key,
            value,
            actor_client_id,
            audit_action,
            audit_detail,
        )
    }

    pub fn mutate_client_grants_with_audit<F>(
        &self,
        client_id: &str,
        actor_client_id: &str,
        audit_action: &str,
        mutate: F,
    ) -> DomainResult<ClientPrivacyGrants>
    where
        F: FnOnce(&mut ClientPrivacyGrants),
    {
        let mut conn = self.lock_conn()?;
        operations::mutate_client_grants_with_audit(
            &mut conn,
            client_id,
            actor_client_id,
            audit_action,
            mutate,
        )
    }

    pub fn recent_audit_entries(&self) -> DomainResult<Vec<String>> {
        // Deliberately exclude raw details, including paths from older installations.
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT created_at, actor_client_id, action, target_id,
                CASE WHEN action IN ('notification_result','clipboard_write_result','reminder_occurrence')
                    AND json_valid(detail_json) THEN json_extract(detail_json, '$.status') END
                FROM audit_logs ORDER BY id DESC LIMIT 50"
        ).map_err(plugins::storage_err)?;
        stmt.query_map([], |row| {
            let at: String = row.get(0)?;
            let actor: String = row.get(1)?;
            let action: String = row.get(2)?;
            let target: Option<String> = row.get(3)?;
            let status: Option<String> = row.get(4)?;
            Ok(format!(
                "{at}  {action}  {}\n{actor}  {}",
                status.unwrap_or_default(),
                target.unwrap_or_default()
            ))
        })
        .map_err(plugins::storage_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(plugins::storage_err)
    }

    pub fn append_audit_log(
        &self,
        actor_client_id: &str,
        action: &str,
        target_id: Option<&str>,
        detail: &serde_json::Value,
    ) -> DomainResult<()> {
        let conn = self.lock_conn()?;
        operations::append_audit_log(&conn, actor_client_id, action, target_id, detail)
    }

    pub fn recent_plugin_runs(&self) -> DomainResult<Vec<OperationRecord>> {
        let conn = self.lock_conn()?;
        operations::recent_plugin_runs(&conn)
    }

    pub fn cancel_operation_and_approval(
        &self,
        operation_id: &str,
        actor_client_id: &str,
    ) -> DomainResult<OperationRecord> {
        let mut conn = self.lock_conn()?;
        operations::cancel_operation_and_approval(&mut conn, operation_id, actor_client_id)
    }

    pub fn recover_interrupted_operations(&self) -> DomainResult<usize> {
        let mut conn = self.lock_conn()?;
        operations::recover_interrupted_operations(&mut conn)
    }
}

impl PluginStore for Storage {
    fn activate_plugin(
        &self,
        plan: &ActivationPlan,
    ) -> DomainResult<(PluginRecord, Option<String>)> {
        let mut conn = self.lock_conn()?;
        plugins::activate_plugin(&mut conn, &self.paths, plan)
    }

    fn get_plugin(&self, plugin_id: &str) -> DomainResult<Option<PluginRecord>> {
        let conn = self.lock_conn()?;
        plugins::get_plugin(&conn, plugin_id)
    }

    fn list_plugins(
        &self,
        runtime: Option<PluginRuntime>,
        status: Option<PluginStatus>,
        keyword: Option<&str>,
    ) -> DomainResult<Vec<PluginRecord>> {
        let conn = self.lock_conn()?;
        plugins::list_plugins(&conn, runtime, status, keyword)
    }

    fn get_plugin_revision(
        &self,
        plugin_id: &str,
        revision: u64,
    ) -> DomainResult<Option<PluginRevisionRecord>> {
        let conn = self.lock_conn()?;
        plugins::get_plugin_revision(&conn, plugin_id, revision)
    }

    fn previous_content_revision(&self, plugin: &PluginRecord) -> DomainResult<Option<u64>> {
        // Retention can leave gaps between a run of status-only revisions and
        // the previous content snapshot. Look up the latest different content.
        self.lock_conn()?
            .query_row(
                "SELECT MAX(revision) FROM plugin_revisions
             WHERE plugin_id=?1 AND revision < ?2 AND content_hash <> ?3",
                rusqlite::params![
                    plugin.id,
                    plugin.active_revision as i64,
                    plugin.content_hash
                ],
                |row| row.get::<_, Option<i64>>(0),
            )
            .map(|value| value.map(|rev| rev as u64))
            .map_err(plugins::storage_err)
    }

    fn update_plugin_status_cas(
        &self,
        plugin_id: &str,
        expected_revision: u64,
        new_status: PluginStatus,
        actor_client_id: &str,
        audit_action: &str,
    ) -> DomainResult<PluginRecord> {
        let mut conn = self.lock_conn()?;
        plugins::update_plugin_status_cas(
            &mut conn,
            plugin_id,
            expected_revision,
            new_status,
            actor_client_id,
            audit_action,
        )
    }

    fn set_plugin_locked(&self, plugin_id: &str, locked: bool) -> DomainResult<PluginRecord> {
        let mut conn = self.lock_conn()?;
        plugins::set_plugin_locked(&mut conn, plugin_id, locked)
    }

    fn save_draft(&self, draft: &DraftRecord) -> DomainResult<()> {
        let conn = self.lock_conn()?;
        plugins::save_draft(&conn, draft)
    }

    fn get_draft(&self, draft_id: &str) -> DomainResult<Option<DraftRecord>> {
        let conn = self.lock_conn()?;
        plugins::get_draft(&conn, draft_id)
    }

    fn save_approval_and_operation(
        &self,
        approval: &ApprovalRecord,
        operation: &OperationRecord,
    ) -> DomainResult<()> {
        let mut conn = self.lock_conn()?;
        plugins::save_approval_and_operation(&mut conn, approval, operation)
    }

    fn get_approval(&self, operation_id: &str) -> DomainResult<Option<ApprovalRecord>> {
        let conn = self.lock_conn()?;
        plugins::get_approval(&conn, operation_id)
    }

    fn list_pending_approvals(&self) -> DomainResult<Vec<ApprovalRecord>> {
        let conn = self.lock_conn()?;
        plugins::list_pending_approvals(&conn)
    }

    fn url_run_approved(&self, client: &str, record: &PluginRecord) -> DomainResult<bool> {
        let conn = self.lock_conn()?;
        plugins::url_run_approved(&conn, client, record)
    }

    fn upsert_operation(&self, op: &OperationRecord) -> DomainResult<()> {
        let conn = self.lock_conn()?;
        operations::upsert_operation(&conn, op)
    }

    fn get_operation(&self, operation_id: &str) -> DomainResult<Option<OperationRecord>> {
        let conn = self.lock_conn()?;
        operations::get_operation(&conn, operation_id)
    }

    fn list_pending_operations(
        &self,
        client_id: Option<&str>,
    ) -> DomainResult<Vec<OperationRecord>> {
        let conn = self.lock_conn()?;
        operations::list_pending_operations_for_client(&conn, client_id)
    }

    fn check_idempotency(
        &self,
        client_id: &str,
        idempotency_key: &str,
        request_hash: &str,
    ) -> DomainResult<IdempotencyLookup> {
        let conn = self.lock_conn()?;
        plugins::check_idempotency_tx(&conn, client_id, idempotency_key, request_hash)
    }

    fn save_idempotency(
        &self,
        client_id: &str,
        idempotency_key: &str,
        request_hash: &str,
        response_json: &str,
    ) -> DomainResult<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO idempotency_records (client_id, idempotency_key, request_hash, response_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                client_id,
                idempotency_key,
                request_hash,
                response_json,
                Utc::now().to_rfc3339()
            ],
        )
        .map_err(plugins::storage_err)?;
        Ok(())
    }

    fn data_paths(&self) -> &DataPaths {
        &self.paths
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dotools_protocol::{
        NotificationPermissionStatus, OccurrenceStatus, Permission, PluginOrigin,
        ReminderDefinitionStatus, parse_strict_plugin_bytes,
    };
    use uuid::Uuid;

    fn temp_storage() -> Storage {
        let dir = std::env::temp_dir().join(format!("dotools-storage-test-{}", Uuid::new_v4()));
        Storage::open(dir).expect("open temp storage")
    }

    #[test]
    fn running_cancellation_leaves_final_status_to_the_executor_or_recovery() {
        use dotools_protocol::OperationStatus as Status;
        let store = temp_storage();
        let dir = store.paths().root.clone();
        for id in ["executor", "crash"] {
            let mut op = OperationRecord {
                operation_id: id.into(),
                client_id: "client".into(),
                kind: "run_plugin:test".into(),
                status: Status::Running,
                steps: vec![],
                summary: None,
                result_json: None,
                error: None,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            };
            store.upsert_operation(&op).unwrap();
            for _ in 0..2 {
                let requested = store.cancel_operation_and_approval(id, "client").unwrap();
                assert!(!requested.status.is_terminal());
                assert_eq!(requested.status, Status::Cancelling);
                assert_eq!(
                    store.list_pending_operations(Some("client")).unwrap(),
                    vec![requested]
                );
            }
            if id == "executor" {
                op.status = Status::OutcomeUnknown;
                store.upsert_operation(&op).unwrap();
            } else {
                assert_eq!(store.recover_interrupted_operations().unwrap(), 1);
            }
            assert_eq!(
                store.get_operation(id).unwrap().unwrap().status,
                Status::OutcomeUnknown
            );
            assert!(store.cancel_operation_and_approval(id, "client").is_err());
        }
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn locked_orphan_is_retried_without_blocking_startup() {
        use std::os::windows::fs::OpenOptionsExt;
        let db = temp_storage();
        let root = db.paths().root.clone();
        let path = db.paths().revision_file("orphan", 1);
        drop(db);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let locked = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let db = Storage::open(&root).unwrap();
        assert!(db.list_reminders(true).unwrap().is_empty());
        drop(db);
        drop(locked);
        drop(Storage::open(&root).unwrap());
        assert!(!path.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    fn shortcut_manifest(url: &str) -> dotools_protocol::PluginManifest {
        let json = format!(
            r#"{{
              "schema_version": 1,
              "api_version": 1,
              "id": "dotools-repo",
              "name": "项目开源仓库",
              "version": "1.0.0",
              "kind": "shortcut",
              "runtime": "declarative",
              "triggers": [{{ "type": "keyword", "keywords": ["项目", "dt"] }}],
              "permissions": [{{ "kind": "open_url", "schemes": ["https"] }}],
              "action": {{ "type": "open_url", "url": "{url}" }}
            }}"#
        );
        parse_strict_plugin_bytes(json.as_bytes()).unwrap()
    }

    #[test]
    fn atomic_activation_cas_idempotency_and_orphan_cleanup() {
        let store = temp_storage();
        let m1 = shortcut_manifest("https://example.com/v1");
        let (rec1, cached) = store
            .activate_plugin(&ActivationPlan {
                manifest: m1.clone(),
                origin: PluginOrigin::AiCreated,
                status: PluginStatus::Active,
                approved_permissions: m1.permissions.clone(),
                expected_revision: Some(0),
                actor_client_id: "client-a".into(),
                idempotency_key: Some("k1".into()),
                request_hash: Some("hash-v1".into()),
                operation_id: Some("op-1".into()),
                audit_action: "create_plugin".into(),
                commit_draft_id: None,
            })
            .unwrap();
        assert!(cached.is_none());
        assert_eq!(rec1.active_revision, 1);

        // Same idempotency_key + same request_hash returns cached response
        let (rec_replay, cached_hit) = store
            .activate_plugin(&ActivationPlan {
                manifest: m1.clone(),
                origin: PluginOrigin::AiCreated,
                status: PluginStatus::Active,
                approved_permissions: m1.permissions.clone(),
                expected_revision: Some(0),
                actor_client_id: "client-a".into(),
                idempotency_key: Some("k1".into()),
                request_hash: Some("hash-v1".into()),
                operation_id: None,
                audit_action: "create_plugin".into(),
                commit_draft_id: None,
            })
            .unwrap();
        assert!(cached_hit.is_some());
        assert_eq!(rec_replay.active_revision, 1);

        // Same idempotency_key + different request_hash -> IdempotencyConflict
        let err = store
            .activate_plugin(&ActivationPlan {
                manifest: shortcut_manifest("https://example.com/v2"),
                origin: PluginOrigin::AiCreated,
                status: PluginStatus::Active,
                approved_permissions: vec![Permission::OpenUrl {
                    schemes: vec!["https".into()],
                }],
                expected_revision: Some(1),
                actor_client_id: "client-a".into(),
                idempotency_key: Some("k1".into()),
                request_hash: Some("hash-v2".into()),
                operation_id: None,
                audit_action: "update_plugin".into(),
                commit_draft_id: None,
            })
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::IdempotencyConflict);

        // Stale expected_revision -> RevisionConflict
        let rev_err = store
            .activate_plugin(&ActivationPlan {
                manifest: shortcut_manifest("https://example.com/v2"),
                origin: PluginOrigin::AiCreated,
                status: PluginStatus::Active,
                approved_permissions: m1.permissions.clone(),
                expected_revision: Some(0),
                actor_client_id: "client-a".into(),
                idempotency_key: None,
                request_hash: None,
                operation_id: None,
                audit_action: "update_plugin".into(),
                commit_draft_id: None,
            })
            .unwrap_err();
        assert_eq!(rev_err.code, ErrorCode::RevisionConflict);

        // Orphan snapshot cleanup removes unreferenced snapshots only
        let orphan_path = store.paths().revision_file("dotools-repo", 99);
        std::fs::create_dir_all(orphan_path.parent().unwrap()).unwrap();
        std::fs::write(&orphan_path, "{}").unwrap();
        let cleaned = store.cleanup_orphan_snapshots().unwrap();
        assert_eq!(cleaned, 1);
        assert!(!orphan_path.exists());
        assert!(store.paths().revision_file("dotools-repo", 1).exists());
    }

    #[test]
    fn clipboard_pages_bound_unicode_previews_without_losing_matches_or_totals() {
        let store = temp_storage();
        let policy = ClipboardPolicy {
            enabled: true,
            min_free_disk_bytes: 0,
            ..Default::default()
        };
        let text = format!("{}N%_TOKEN", "🦀文".repeat(40000));
        let item = store
            .record_text_clipboard(&policy, &text, None)
            .unwrap()
            .unwrap();
        store.set_clipboard_pinned(&item.id, true).unwrap();
        store
            .record_text_clipboard(&policy, "unrelated", None)
            .unwrap();
        let (items, total) = store.clipboard_page(Some(" n%_token "), 0, 1).unwrap();
        assert_eq!(total, 1);
        assert_eq!(items[0].preview, Some("🦀文".repeat(64)));
        assert!(items[0].pinned);
        assert_eq!(
            store
                .clipboard_entry(&items[0].id)
                .unwrap()
                .unwrap()
                .text_content
                .as_ref(),
            Some(&text)
        );
        assert_eq!(
            store.list_clipboard(Some("token"), 1).unwrap()[0]
                .text_content
                .as_ref(),
            Some(&text)
        );
        assert_eq!(store.clipboard_page(None, 2, 10).unwrap(), (vec![], 2));
        assert_eq!(store.clipboard_page(None, 0, 0).unwrap(), (vec![], 2));
        assert_eq!(
            store.clipboard_page(Some("missing"), 0, 10).unwrap(),
            (vec![], 0)
        );
    }

    #[test]
    fn clipboard_pinned_items_respect_quota_without_auto_deletion() {
        let store = temp_storage();
        let policy = ClipboardPolicy {
            enabled: true,
            max_storage_bytes: 20,
            ..Default::default()
        };

        let e1 = store
            .record_text_clipboard(&policy, "1234567890", None)
            .unwrap()
            .unwrap();
        store.set_clipboard_pinned(&e1.id, true).unwrap();

        let e2 = store
            .record_text_clipboard(&policy, "abcdefghij", None)
            .unwrap()
            .unwrap();
        store.set_clipboard_pinned(&e2.id, true).unwrap();

        // Both pinned entries occupy 20/20 bytes -> next entry must fail QuotaExceeded & keep pinned
        let err = store.record_text_clipboard(&policy, "x", None).unwrap_err();
        assert_eq!(err.code, ErrorCode::QuotaExceeded);
        let stats = store.clipboard_stats(&policy).unwrap();
        assert_eq!(stats.pinned_entries, 2);
        assert!(stats.quota_paused);
    }

    #[test]
    fn malformed_reminders_cannot_block_due_or_history_queries_after_restart() {
        let store = temp_storage();
        let db_dir = store.paths().root.clone();
        let now = Utc::now();
        for id in ["valid", "bad-time", "bad-def", "bad-status"] {
            let def = ReminderDefinition {
                id: id.into(),
                title: id.into(),
                body: None,
                schedule: ScheduleSpec::RelativeSeconds { delay_seconds: 1 },
                status: ReminderDefinitionStatus::Enabled,
                missed_policy: Default::default(),
                on_click_action: None,
                revision: 1,
                created_by_client: None,
                created_at: now,
                updated_at: now,
            };
            let occ = ReminderOccurrence {
                occurrence_id: id.into(),
                reminder_id: id.into(),
                definition_revision: 1,
                scheduled_for: now,
                status: OccurrenceStatus::Scheduled,
                permission_status: NotificationPermissionStatus::NotDetermined,
                os_notification_id: None,
                error_message: None,
                updated_at: now,
            };
            store
                .insert_reminder_with_occurrence(&def, Some(&occ))
                .unwrap();
        }
        store.lock_conn().unwrap().execute_batch(
            "UPDATE reminder_occurrences SET scheduled_for = '+10000-01-01T00:00:00+00:00', scheduled_for_ms = NULL
                 WHERE reminder_id = 'bad-time';
             UPDATE reminders SET schedule_json = 'not JSON' WHERE id = 'bad-def';
             UPDATE reminder_occurrences SET permission_status = 'not JSON' WHERE reminder_id = 'bad-status';"
        ).unwrap();
        drop(store);
        let store = Storage::open(&db_dir).unwrap();
        let defs = store.list_reminders(true).unwrap();
        assert!(defs.iter().any(|r| r.id == "valid"));
        assert!(
            defs.iter()
                .any(|r| r.id == "bad-time" && r.status == ReminderDefinitionStatus::Paused)
        );
        assert!(!defs.iter().any(|r| r.id == "bad-def"));
        assert!(store.list_occurrences(Some("bad-time")).unwrap().is_empty());
        assert!(
            store
                .list_occurrences(None)
                .unwrap()
                .iter()
                .any(|r| r.reminder_id == "valid")
        );
        let (def, _) = store.claim_next_due_occurrence(now).unwrap().unwrap();
        assert_eq!(def.id, "valid");
        assert!(store.claim_next_due_occurrence(now).unwrap().is_none());
    }

    #[test]
    fn reminder_three_dim_persistence_and_history_recording() {
        let store = temp_storage();
        let now = Utc::now();
        let def = ReminderDefinition {
            id: "rem-1".into(),
            title: "关火".into(),
            body: Some("20分钟到了".into()),
            schedule: ScheduleSpec::RelativeSeconds {
                delay_seconds: 1200,
            },
            status: ReminderDefinitionStatus::Enabled,
            missed_policy: dotools_protocol::MissedPolicy::DeliverOnWake,
            on_click_action: None,
            revision: 1,
            created_by_client: Some("client-a".into()),
            created_at: now,
            updated_at: now,
        };
        let occ = ReminderOccurrence {
            occurrence_id: "occ-1".into(),
            reminder_id: "rem-1".into(),
            definition_revision: 1,
            scheduled_for: now,
            status: OccurrenceStatus::Scheduled,
            permission_status: NotificationPermissionStatus::Granted,
            os_notification_id: None,
            error_message: None,
            updated_at: now,
        };
        store
            .insert_reminder_with_occurrence(&def, Some(&occ))
            .unwrap();
        assert_eq!(store.list_reminders(false).unwrap().len(), 1);
        assert_eq!(store.list_due_occurrences(now).unwrap().len(), 1);

        // History & pinned stay independent
        let id = ItemId::new("app:wechat");
        let target = ItemTarget::Application {
            app_id: "com.tencent.xinWeChat".into(),
            path: "/Applications/WeChat.app".into(),
        };
        store
            .record_history_launch(&id, ItemKind::Application, "WeChat", None, &target)
            .unwrap();
        store
            .pin_item(&id, ItemKind::Application, "WeChat", None, &target)
            .unwrap();
        store.clear_history().unwrap();
        assert!(store.list_recent_history(10).unwrap().is_empty());
        assert_eq!(store.list_pinned_items().unwrap().len(), 1);

        // Regression ST-08: cancelling reminder must exclude old due occurrences
        let count = |action: &str, client: &str| -> i64 {
            store.lock_conn().unwrap().query_row(
                "SELECT COUNT(*) FROM audit_logs WHERE action=?1 AND actor_client_id=?2 AND target_id='rem-1' AND detail_json NOT LIKE '%关火%'",
                [action,client], |r| r.get(0)).unwrap()
        };
        assert_eq!(count("create_reminder", "client-a"), 1);
        store.lock_conn().unwrap().execute_batch("CREATE TEMP TRIGGER fail_audit BEFORE INSERT ON audit_logs BEGIN SELECT RAISE(FAIL, 'audit unavailable'); END;").unwrap();
        assert!(store.cancel_reminder_cas("rem-1", 1).is_err());
        assert_eq!(store.list_due_occurrences(now).unwrap().len(), 1);
        store
            .lock_conn()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_audit")
            .unwrap();
        store.cancel_reminder_cas("rem-1", 1).unwrap();
        assert_eq!(count("delete_reminder", "host_ui"), 1);
        assert!(store.list_due_occurrences(now).unwrap().is_empty());

        // Regression ST-18: re-pinning returns persisted sort_order & pinned_at
        let p1 = store
            .pin_item(&id, ItemKind::Application, "WeChat", None, &target)
            .unwrap();
        let p2 = store
            .pin_item(&id, ItemKind::Application, "WeChat 2", None, &target)
            .unwrap();
        assert_eq!(p1.sort_order, p2.sort_order);
        assert_eq!(p1.pinned_at, p2.pinned_at);
    }

    #[test]
    fn regressions_migrations_status_cas_clipboard_search_and_disk_guard() {
        let dir = std::env::temp_dir().join(format!("dotools-storage-reg-{}", Uuid::new_v4()));
        let store1 = Storage::open(&dir).unwrap();
        drop(store1);
        // ST-01: reopening must not re-run migration v1 or fail
        let store = Storage::open(&dir).unwrap();

        // ST-09 & ST-11: status update increments revision and preserves created_by_client
        let m1 = shortcut_manifest("https://example.com/v1");
        let (rec1, _) = store
            .activate_plugin(&ActivationPlan {
                manifest: m1.clone(),
                origin: PluginOrigin::AiCreated,
                status: PluginStatus::Active,
                approved_permissions: m1.permissions.clone(),
                expected_revision: Some(0),
                actor_client_id: "creator-client".into(),
                idempotency_key: None,
                request_hash: None,
                operation_id: None,
                audit_action: "create".into(),
                commit_draft_id: None,
            })
            .unwrap();
        let disabled = store
            .update_plugin_status_cas(
                "dotools-repo",
                rec1.active_revision,
                PluginStatus::Disabled,
                "other-client",
                "disable",
            )
            .unwrap();
        assert_eq!(disabled.active_revision, 2);
        assert_eq!(
            disabled.created_by_client.as_deref(),
            Some("creator-client")
        );
        // Stale revision 1 now fails CAS
        assert_eq!(
            store
                .update_plugin_status_cas(
                    "dotools-repo",
                    1,
                    PluginStatus::Active,
                    "other-client",
                    "enable",
                )
                .unwrap_err()
                .code,
            ErrorCode::RevisionConflict
        );

        // ST-15: clipboard search filters before LIMIT so older matches are still found
        let policy = ClipboardPolicy {
            enabled: true,
            min_free_disk_bytes: 0,
            ..Default::default()
        };
        assert!(
            store
                .record_text_clipboard(&policy, "sensitive", Some("1Password.EXE".into()))
                .unwrap()
                .is_none()
        );
        store
            .record_text_clipboard(&policy, "alpha_needle_old", None)
            .unwrap();
        for i in 0..5 {
            store
                .record_text_clipboard(&policy, &format!("unrelated_item_{i}"), None)
                .unwrap();
        }
        let hits = store.list_clipboard(Some("needle"), 2).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text_content.as_deref(), Some("alpha_needle_old"));

        // ST-13: min_free_disk_bytes guard triggers QuotaExceeded when threshold is unreachable
        #[cfg(any(unix, windows))]
        {
            let strict_disk = ClipboardPolicy {
                enabled: true,
                min_free_disk_bytes: u64::MAX,
                ..Default::default()
            };
            assert_eq!(
                store
                    .record_text_clipboard(&strict_disk, "blocked", None)
                    .unwrap_err()
                    .code,
                ErrorCode::QuotaExceeded
            );
        }

        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
