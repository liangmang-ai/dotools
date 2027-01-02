//! Keep dispatch exhaustive: adding a protocol command requires choosing its
//! handler here. Domain-specific checks live alongside the corresponding work.
use super::{AppService, HOST_VERSION};
use dotools_protocol::{
    ClientPrivacyGrants, DomainError, DomainResult, ErrorCode, IpcCommand, IpcPayload,
    PLUGIN_JSON_SCHEMA_2020_12, RequestMeta,
};

mod clipboard;
mod operations;
mod plugins;
mod reminders;
mod search;

struct Request<'a> {
    service: &'a AppService,
    client: &'a str,
    // Derived by the host from the verified proof, never from command input.
    session: &'a str,
    meta: &'a RequestMeta,
    grants: ClientPrivacyGrants,
}

impl AppService {
    /// Dispatch an authenticated IPC request after checking the global write guard.
    /// Each handler receives the same caller and grant snapshot.
    pub async fn dispatch_ipc_command(
        &self,
        authenticated_client_id: &str,
        meta: &RequestMeta,
        command: IpcCommand,
    ) -> DomainResult<IpcPayload> {
        self.dispatch_and_recheck_grants(
            authenticated_client_id,
            authenticated_client_id,
            meta,
            command,
        )
        .await
        .map(|(payload, _)| payload)
    }

    pub(crate) async fn dispatch_and_recheck_grants(
        &self,
        authenticated_client_id: &str,
        verified_session_id: &str,
        meta: &RequestMeta,
        command: IpcCommand,
    ) -> DomainResult<(IpcPayload, ClientPrivacyGrants)> {
        let grants = self
            .storage
            .get_or_create_client_grants(authenticated_client_id)?;
        if !command.is_read_only() && self.mcp_write_guard().read_only {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "MCP writes are paused by host global read-only mode",
            ));
        }
        let request = Request {
            service: self,
            client: authenticated_client_id,
            session: verified_session_id,
            grants,
            meta,
        };
        let payload = match command {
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
            } => request.list_plugins(runtime, status, keyword),
            IpcCommand::GetPlugin { plugin_id } => request.get_plugin(plugin_id),
            IpcCommand::CreatePlugin {
                manifest_json,
                as_draft,
            } => request.create_plugin(manifest_json, as_draft),
            IpcCommand::UpdatePlugin {
                plugin_id,
                manifest_json,
                expected_revision,
                draft_id,
            } => request.update_plugin(plugin_id, manifest_json, expected_revision, draft_id),
            IpcCommand::CommitDraft {
                draft_id,
                expected_draft_revision,
            } => request.commit_draft(draft_id, expected_draft_revision),
            IpcCommand::TogglePlugin {
                plugin_id,
                enabled,
                expected_revision,
            } => request.toggle_plugin(plugin_id, enabled, expected_revision),
            IpcCommand::DeletePlugin {
                plugin_id,
                expected_revision,
            } => request.delete_plugin(plugin_id, expected_revision),
            IpcCommand::RestorePlugin {
                plugin_id,
                expected_revision,
                target_revision,
            } => request.restore_plugin(plugin_id, expected_revision, target_revision),
            IpcCommand::TestPlugin { target, mock_input } => {
                request.test_plugin(target, mock_input).await
            }
            IpcCommand::RunPlugin { plugin_id, input } => {
                request.run_plugin(plugin_id, input).await
            }
            IpcCommand::GetPluginLogs { plugin_id, limit } => {
                request.get_plugin_logs(plugin_id, limit)
            }
            IpcCommand::GetOperation { operation_id } => request.get_operation(operation_id),
            IpcCommand::ListPendingOperations => request.list_pending_operations(),
            IpcCommand::CancelOperation { operation_id } => request.cancel_operation(operation_id),
            IpcCommand::ListReminders {
                include_inactive,
                limit,
                offset,
            } => {
                request
                    .list_reminders(include_inactive, limit, offset)
                    .await
            }
            IpcCommand::CreateReminder {
                title,
                body,
                schedule,
                on_click_url,
            } => {
                request
                    .create_reminder(title, body, schedule, on_click_url)
                    .await
            }
            IpcCommand::UpdateReminder {
                reminder_id,
                expected_revision,
                title,
                body,
                schedule,
            } => {
                request
                    .update_reminder(reminder_id, expected_revision, title, body, schedule)
                    .await
            }
            IpcCommand::DeleteReminder {
                reminder_id,
                expected_revision,
            } => request.delete_reminder(reminder_id, expected_revision),
            IpcCommand::SendNotification {
                title,
                body,
                on_click_url,
            } => request.send_notification(title, body, on_click_url).await,
            IpcCommand::SearchItems { query, limit } => request.search_items(query, limit),
            IpcCommand::ListRecentHistory { limit } => request.list_recent_history(limit),
            IpcCommand::ListPinnedItems => request.list_pinned_items(),
            IpcCommand::ClipboardRead { limit } => request.clipboard_read(limit),
            IpcCommand::ClipboardWrite { text } => request.clipboard_write(text),
            IpcCommand::GetDiagnostics => {
                let report = self.diagnostics_report().await?;
                Ok(IpcPayload::Diagnostics { report })
            }
            IpcCommand::GetActivity { plugin_id } => Ok(IpcPayload::Activity {
                activity: self
                    .storage
                    .client_activity(authenticated_client_id, plugin_id.as_deref())?,
            }),
        }?;
        // Drafts have no live index entry. For published changes the database
        // commit is authoritative even if rebuilding the search cache fails.
        if matches!(payload, IpcPayload::PluginMutated { .. }) {
            let _ = self.refresh_plugin_index();
        }
        let current = self
            .storage
            .get_or_create_client_grants(authenticated_client_id)?;
        // Never fall back to creator-only access after an explicit read
        // grant was revoked midway through building a plugin detail response.
        if matches!(payload, IpcPayload::PluginDetail { .. })
            && request.grants.allow_plugin_source_read
            && !current.allow_plugin_source_read
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "plugin source access revoked",
            ));
        }
        // A page calculated with cross-client visibility can reveal other
        // reminders even through next_offset alone. Reject the entire page.
        if matches!(payload, IpcPayload::Reminders { .. })
            && (!current.allow_reminders_summary_read
                || (request.grants.allow_reminders_body_read && !current.allow_reminders_body_read))
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "reminder access revoked",
            ));
        }
        Ok((payload, current))
    }
}
