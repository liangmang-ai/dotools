use super::*;

pub(super) fn needs_grant(m: &PluginManifest) -> bool {
    low_risk(m)
        && actions(m).any(|a| {
            matches!(
                a,
                ActionSpec::OpenUrl { .. } | ActionSpec::SearchTemplate { .. }
            )
        })
}

impl PluginManager {
    /// Authorize this client and this immutable revision. Approval never opens
    /// a browser itself. The next explicit run rechecks the exact snapshot.
    pub fn request_url_run(&self, client: &str, id: &str) -> DomainResult<Option<IpcPayload>> {
        if client.is_empty() || client == "host_ui" {
            return Err(invalid("invalid client identity"));
        }
        let _guard = writer()?;
        let (record, m) = self.execution_snapshot(id)?;
        if self.run_authorized(client, &record, &m)? {
            return Ok(None);
        }
        for approval in self.store.list_pending_approvals()? {
            if approval.action == ApprovalAction::AuthorizeUrlRun
                && approval.client_id == client
                && approval.plugin_id == id
                && approval.base_revision == Some(record.active_revision)
                && approval.content_hash == record.content_hash
                && approval.expires_at > Utc::now()
            {
                let (approval, operation) = self.approval_pair(&approval.operation_id)?;
                return Ok(Some(IpcPayload::ApprovalPending {
                    warnings: m.runtime_warnings(),
                    approval,
                    operation,
                }));
            }
        }
        let intent = Intent {
            ctx: MutationContext::new(client),
            hash: None,
        };
        self.submit(
            &intent,
            m,
            ApprovalAction::AuthorizeUrlRun,
            Some(&record),
            PluginStatus::Active,
            None,
        )
        .map(Some)
    }

    pub fn run_authorized(
        &self,
        client: &str,
        record: &PluginRecord,
        m: &PluginManifest,
    ) -> DomainResult<bool> {
        if !needs_grant(m) {
            return Ok(true);
        }
        self.store.url_run_approved(client, record)
    }

    /// Atomically consume a native UI notification for an auto-activated item.
    pub fn take_new_shortcut_internal(&self) -> Option<PluginRecord> {
        self.new_shortcuts.lock().ok()?.pop_front()
    }

    pub fn disable_created_shortcut_internal(
        &self,
        id: &str,
        expected_revision: u64,
    ) -> DomainResult<()> {
        let _guard = writer()?;
        let record = self.existing(id, expected_revision)?;
        let manifest = self.current_manifest(&record)?;
        if record.origin != PluginOrigin::AiCreated
            || record.status != PluginStatus::Active
            || !low_risk(&manifest)
        {
            return Err(invalid("shortcut is no longer eligible for undo"));
        }
        self.store.activate_plugin(&ActivationPlan {
            manifest,
            expected_revision: Some(record.active_revision),
            approved_permissions: record.approved_permissions,
            origin: record.origin,
            status: PluginStatus::Disabled,
            actor_client_id: "host_ui".into(),
            audit_action: "ui_undo_auto_activation".into(),
            operation_id: None,
            commit_draft_id: None,
            idempotency_key: None,
            request_hash: None,
        })?;
        Ok(())
    }
}
