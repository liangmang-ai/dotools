use super::Request;
use dotools_plugin::MutationContext;
use dotools_protocol::{DomainResult, IpcPayload, PluginRuntime, PluginStatus, TestPluginTarget};

impl Request<'_> {
    fn mutation(&self) -> MutationContext<'_> {
        MutationContext {
            client_id: self.client,
            idempotency_key: self.meta.idempotency_key.as_deref(),
        }
    }
    pub(super) fn list_plugins(
        &self,
        runtime: Option<PluginRuntime>,
        status: Option<PluginStatus>,
        keyword: Option<String>,
    ) -> DomainResult<IpcPayload> {
        let plugins =
            self.service
                .storage
                .list_display_plugins(runtime, status, keyword.as_deref())?;
        Ok(IpcPayload::Plugins { plugins })
    }

    pub(super) fn get_plugin(&self, plugin_id: String) -> DomainResult<IpcPayload> {
        let record = self.service.plugins.get_plugin(&plugin_id)?;
        // Creator access applies only to a manifest supplied by that client.
        // The creator of the plugin ID can differ from the source author.
        let can_read_source =
            crate::ipc::may_read_plugin_source(&record, self.client, &self.grants)
                && (self.grants.allow_plugin_source_read
                    || self
                        .service
                        .storage
                        .authored_plugin_source(self.client, &record)?);
        let (manifest, compatibility_error) = if can_read_source {
            match self.service.plugins.current_manifest(&record) {
                Ok(m) => (Some(m), None),
                Err(err) if err.code == dotools_protocol::ErrorCode::ValidationFailed => {
                    // An invalid legacy version may also have a broken binding.
                    // Never downgrade an integrity failure into a compatibility hint.
                    self.service.plugins.inspect_manifest_internal(&record)?;
                    (None, Some(err.code))
                }
                Err(err) => return Err(err),
            }
        } else {
            (None, None)
        };
        let raw = manifest
            .as_ref()
            .and_then(|m| serde_json::to_string_pretty(m).ok());
        Ok(IpcPayload::PluginDetail {
            record,
            manifest,
            raw_manifest_json: raw,
            compatibility_error,
        })
    }

    pub(super) fn create_plugin(
        &self,
        manifest_json: String,
        as_draft: bool,
    ) -> DomainResult<IpcPayload> {
        self.service
            .plugins
            .create_plugin(self.mutation(), &manifest_json, as_draft)
    }

    pub(super) fn update_plugin(
        &self,
        plugin_id: String,
        manifest_json: String,
        expected_revision: u64,
        draft_id: Option<String>,
    ) -> DomainResult<IpcPayload> {
        self.service.plugins.update_plugin(
            self.mutation(),
            &plugin_id,
            &manifest_json,
            expected_revision,
            draft_id.as_deref(),
        )
    }

    pub(super) fn commit_draft(
        &self,
        draft_id: String,
        expected_draft_revision: u64,
    ) -> DomainResult<IpcPayload> {
        self.service
            .plugins
            .commit_draft(self.mutation(), &draft_id, expected_draft_revision)
    }

    pub(super) fn toggle_plugin(
        &self,
        plugin_id: String,
        enabled: bool,
        expected_revision: u64,
    ) -> DomainResult<IpcPayload> {
        self.service
            .plugins
            .toggle_plugin(self.mutation(), &plugin_id, enabled, expected_revision)
    }

    pub(super) fn delete_plugin(
        &self,
        plugin_id: String,
        expected_revision: u64,
    ) -> DomainResult<IpcPayload> {
        self.service
            .plugins
            .delete_plugin(self.mutation(), &plugin_id, expected_revision)
    }

    pub(super) fn restore_plugin(
        &self,
        plugin_id: String,
        expected_revision: u64,
        target_revision: Option<u64>,
    ) -> DomainResult<IpcPayload> {
        self.service.plugins.restore_plugin(
            self.mutation(),
            &plugin_id,
            expected_revision,
            target_revision,
        )
    }

    pub(super) async fn test_plugin(
        &self,
        target: TestPluginTarget,
        mock_input: Option<String>,
    ) -> DomainResult<IpcPayload> {
        let result = self
            .service
            .plugins
            .test_plugin(self.client, target, mock_input.as_deref())
            .await?;
        Ok(IpcPayload::TestResult { result })
    }

    pub(super) async fn run_plugin(
        &self,
        plugin_id: String,
        input: Option<String>,
    ) -> DomainResult<IpcPayload> {
        let (operation_id, outcome, message, handover) = self
            .service
            .run_plugin(
                self.client,
                &plugin_id,
                input.as_deref().unwrap_or(""),
                None,
            )
            .await?;
        Ok(IpcPayload::RunResult {
            handover,
            operation_id,
            outcome,
            message,
        })
    }

    pub(super) fn get_plugin_logs(
        &self,
        plugin_id: String,
        limit: Option<usize>,
    ) -> DomainResult<IpcPayload> {
        let lines = self
            .service
            .get_plugin_logs_redacted(&plugin_id, limit.unwrap_or(50));
        Ok(IpcPayload::Logs { lines })
    }
}
