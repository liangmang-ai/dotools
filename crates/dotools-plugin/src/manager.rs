use crate::{TriggerBindings, policy::*};
use chrono::{Duration, Utc};
use dotools_protocol::*;
use dotools_storage::{ActivationPlan, IdempotencyLookup, PluginStore};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    sync::{Arc, Mutex},
};
use uuid::Uuid;

mod shortcuts;
mod simulate;
mod url_runs;
pub use shortcuts::ShortcutChange;

// The host is the sole writer. Serialize checks spanning multiple PluginStore
// calls, including across handles to the same database. Never hold across await.
static WRITER: Mutex<()> = Mutex::new(());
fn writer() -> DomainResult<std::sync::MutexGuard<'static, ()>> {
    WRITER
        .lock()
        .map_err(|_| DomainError::new(ErrorCode::Internal, "plugin writer unavailable"))
}

#[derive(Clone, Copy)]
pub struct MutationContext<'a> {
    pub client_id: &'a str,
    pub idempotency_key: Option<&'a str>,
}

impl<'a> MutationContext<'a> {
    pub fn new(client_id: &'a str) -> Self {
        Self {
            client_id,
            idempotency_key: None,
        }
    }
}

struct Intent<'a> {
    ctx: MutationContext<'a>,
    hash: Option<String>,
}

#[derive(Clone)]
pub struct PluginManager {
    store: Arc<dyn PluginStore>,
    reserved: TriggerBindings,
    apps: crate::AppCatalog,
    approval_changes: tokio::sync::watch::Sender<()>,
    new_shortcuts: Arc<Mutex<std::collections::VecDeque<PluginRecord>>>,
}

/// Native approval UI data. Contains source and host-only metadata, not an IPC payload.
pub struct ApprovalPreview {
    pub approval: ApprovalRecord,
    pub before: Option<PluginManifest>,
    pub candidate: PluginManifest,
    /// None for an edit that only changes a draft.
    pub target_status: Option<PluginStatus>,
}

/// Stored in the approval's diff_summary, never taken from the candidate file.
/// Distinguishes enable/disable, preserves the base state and binds a draft CAS.
#[derive(Serialize, Deserialize)]
struct Change {
    before: Option<(PluginStatus, String)>,
    after: PluginStatus,
    draft: Option<(String, u64)>,
}

fn invalid(message: &str) -> DomainError {
    DomainError::new(ErrorCode::ValidationFailed, message)
}
fn missing() -> DomainError {
    DomainError::new(ErrorCode::NotFound, "resource not found")
}
fn corrupt() -> DomainError {
    dotools_storage::corrupt_record("inconsistent plugin record or snapshot")
}
fn conflict() -> DomainError {
    DomainError::new(
        ErrorCode::KeywordConflict,
        "keyword, alias or hotkey is already reserved; choose a different binding",
    )
}
fn verify_id(m: &PluginManifest, id: &str) -> DomainResult<()> {
    if m.id != id {
        return Err(invalid("manifest ID must match the target"));
    }
    Ok(())
}
fn encode(value: &impl Serialize) -> DomainResult<String> {
    serde_json::to_string(value).map_err(|_| corrupt())
}
fn parse_candidate(json: &str) -> DomainResult<PluginManifest> {
    let m = parse_strict_plugin_str(json)?;
    m.require_current_platform()?;
    allowed(&m)?;
    canonical_manifest_json_and_hash(&m)?;
    Ok(m)
}

impl PluginManager {
    pub fn new(store: Arc<dyn PluginStore>) -> Self {
        Self {
            store,
            reserved: TriggerBindings::default(),
            apps: crate::AppCatalog::default(),
            approval_changes: tokio::sync::watch::Sender::new(()),
            new_shortcuts: Default::default(),
        }
    }

    /// Invalidate pending approval lists only after a committed change. Subscribers
    /// reload the latest snapshot, so a burst of writes can coalesce into one event.
    pub fn subscribe_approval_changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.approval_changes.subscribe()
    }

    /// Also used after atomic cancellation via the host's operation store.
    pub fn notify_approval_change(&self) {
        self.approval_changes.send_replace(());
    }

    pub fn with_bindings(mut self, reserved: TriggerBindings) -> Self {
        self.reserved = reserved;
        self
    }

    pub fn app_catalog(&self) -> &crate::AppCatalog {
        &self.apps
    }

    pub fn list_plugins(
        &self,
        runtime: Option<PluginRuntime>,
        status: Option<PluginStatus>,
        keyword: Option<&str>,
    ) -> DomainResult<Vec<PluginRecord>> {
        self.store.list_plugins(runtime, status, keyword)
    }

    pub fn get_plugin(&self, id: &str) -> DomainResult<PluginRecord> {
        self.store.get_plugin(id)?.ok_or_else(missing)
    }

    /// Native UI only. Keep the ID and trigger checks under the same writer as
    /// IPC mutations and approval decisions, through the activation commit.
    pub fn create_local_shortcut_internal(&self, json: &str) -> DomainResult<PluginRecord> {
        let manifest = parse_strict_plugin_str(json)?;
        if manifest.kind != PluginKind::Shortcut || manifest.runtime != PluginRuntime::Declarative {
            return Err(invalid(
                "quick shortcut form only supports declarative shortcuts",
            ));
        }
        if manifest.has_high_risk_permissions() {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "quick shortcut form only permits low-risk permissions",
            ));
        }

        let _guard = writer()?;
        let base = self.creation_base(&manifest.id)?;
        self.check_native_bindings(&manifest, PluginOrigin::UserManual)?;
        let (record, _) = self.store.activate_plugin(&ActivationPlan {
            approved_permissions: manifest.permissions.clone(),
            manifest,
            expected_revision: Some(base.map_or(0, |record| record.active_revision)),
            origin: PluginOrigin::UserManual,
            status: PluginStatus::Active,
            actor_client_id: "host_ui".into(),
            audit_action: "ui_create_shortcut".into(),
            operation_id: None,
            commit_draft_id: None,
            idempotency_key: None,
            request_hash: None,
        })?;
        Ok(record)
    }

    /// Before editing or locking a draft in the native UI, permanently revoke
    /// the agent's lease. Clearing the lock later cannot revive that lease.
    pub fn take_over_draft_internal(
        &self,
        id: &str,
        expected_revision: u64,
        locked: bool,
    ) -> DomainResult<DraftRecord> {
        let _guard = writer()?;
        let mut draft = self.store.get_draft(id)?.ok_or_else(missing)?;
        if draft.draft_revision != expected_revision {
            return Err(DomainError::revision_conflict(
                expected_revision,
                draft.draft_revision,
            ));
        }
        if draft.status != DraftStatus::Draft || draft.revoked_at.is_some() {
            return Err(DomainError::new(
                ErrorCode::DraftRevoked,
                "draft is no longer editable",
            ));
        }
        let now = Utc::now();
        draft.user_taken_over = true;
        draft.locked |= locked;
        draft.status = DraftStatus::Revoked;
        draft.revoked_at = Some(now);
        draft.updated_at = now;
        draft.draft_revision = expected_revision.checked_add(1).ok_or_else(corrupt)?;
        self.store.save_draft(&draft)?;
        Ok(draft)
    }

    fn bound_revision(
        &self,
        id: &str,
        number: u64,
    ) -> DomainResult<(PluginRevisionRecord, String)> {
        let r = self
            .store
            .get_plugin_revision(id, number)?
            .ok_or_else(missing)?;
        let (json, hash) = canonical_manifest_json_and_hash(&r.manifest)?;
        if r.plugin_id != id
            || r.manifest.id != id
            || r.revision != number
            || hash != r.content_hash
        {
            return Err(corrupt());
        }
        Ok((r, json))
    }

    fn revision(&self, id: &str, number: u64) -> DomainResult<PluginRevisionRecord> {
        let (r, json) = self.bound_revision(id, number)?;
        parse_strict_plugin_str(&json)?;
        Ok(r)
    }

    /// For local comparison and repair only. A verified digest does not make
    /// the legacy manifest valid for activation, indexing or execution.
    pub fn inspect_manifest_internal(&self, record: &PluginRecord) -> DomainResult<PluginManifest> {
        let (r, _) = self.bound_revision(&record.id, record.active_revision)?;
        if r.content_hash != record.content_hash {
            return Err(corrupt());
        }
        Ok(r.manifest)
    }

    pub fn current_manifest(&self, record: &PluginRecord) -> DomainResult<PluginManifest> {
        let r = self.revision(&record.id, record.active_revision)?;
        if r.content_hash != record.content_hash {
            return Err(corrupt());
        }
        Ok(r.manifest)
    }

    /// Load only a runnable, revision-bound version. Drafts and pending candidates
    /// have no execution entry point. Recheck client authorization in the host.
    pub fn execution_manifest(&self, id: &str) -> DomainResult<PluginManifest> {
        self.execution_snapshot(id).map(|(_, manifest)| manifest)
    }

    /// Atomically returns the bound `(PluginRecord, PluginManifest)` execution snapshot so
    /// executors operate strictly on the exact `active_revision` and `content_hash` verified
    /// during authorization.
    pub fn execution_snapshot(&self, id: &str) -> DomainResult<(PluginRecord, PluginManifest)> {
        let record = self.get_plugin(id)?;
        let manifest = self.current_manifest(&record)?;
        if record.status != PluginStatus::Active
            || record.approved_permissions != manifest.permissions
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "plugin inactive or permission binding mismatch",
            ));
        }
        manifest.require_current_platform()?;
        allowed(&manifest)?;
        runnable_runtime(&manifest)?;
        Ok((record, manifest))
    }

    /// Checks whether `m`'s trigger keywords/prefixes conflict with reserved system keywords
    /// or any existing non-deleted plugin.
    pub fn check_trigger_conflicts(&self, m: &PluginManifest) -> DomainResult<()> {
        self.check_native_bindings(m, PluginOrigin::AiCreated)
    }

    fn check_native_bindings(&self, m: &PluginManifest, origin: PluginOrigin) -> DomainResult<()> {
        let conflicts = if origin == PluginOrigin::UserManual {
            self.plugin_conflicts(m)?
        } else {
            self.conflicts(m)?
        };
        if !conflicts.is_empty() {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                format!("trigger keyword conflict: {}", conflicts.join(", ")),
            ));
        }
        Ok(())
    }

    fn conflicts(&self, m: &PluginManifest) -> DomainResult<Vec<String>> {
        if self.apps.conflicts(m)? {
            return Ok(vec!["installed application".into()]);
        }
        self.plugin_conflicts(m)
    }

    fn plugin_conflicts(&self, m: &PluginManifest) -> DomainResult<Vec<String>> {
        let mut bindings = self.reserved.clone();
        for record in self.list_plugins(None, None, None)? {
            if record.id != m.id && record.status != PluginStatus::Deleted {
                match self.current_manifest(&record) {
                    Ok(manifest) => bindings.add(&manifest),
                    // A legacy item outside the current validation policy cannot
                    // be run or indexed. It must not reserve all its old aliases.
                    Err(error) if error.code == ErrorCode::ValidationFailed => continue,
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(bindings.conflicts(m))
    }

    fn creation_base(&self, id: &str) -> DomainResult<Option<PluginRecord>> {
        if let Some(current) = self.store.get_plugin(id)? {
            protect(&current)?;
            if current.status == PluginStatus::Deleted {
                return Ok(Some(current));
            }
            return Err(DomainError::revision_conflict(0, current.active_revision));
        }
        Ok(None)
    }

    fn unclaimed(&self, id: &str) -> DomainResult<()> {
        if self.creation_base(id)?.is_some() {
            return Err(invalid(
                "deleted ID: use create_plugin without as_draft to request recreation",
            ));
        }
        Ok(())
    }

    fn existing(&self, id: &str, expected: u64) -> DomainResult<PluginRecord> {
        let current = self.get_plugin(id)?;
        protect(&current)?;
        if current.active_revision != expected {
            return Err(DomainError::revision_conflict(
                expected,
                current.active_revision,
            ));
        }
        Ok(current)
    }

    fn draft(
        &self,
        id: &str,
        client: &str,
        revision: Option<u64>,
    ) -> DomainResult<(DraftRecord, PluginManifest)> {
        let d = self.store.get_draft(id)?.ok_or_else(missing)?;
        check_draft(&d, client, revision.unwrap_or(d.draft_revision))?;
        self.unclaimed(&d.plugin_id)?;
        let m = parse_candidate(&d.manifest_json)?;
        verify_id(&m, &d.plugin_id)?;
        if canonical_manifest_json_and_hash(&m)?.1 != d.content_hash {
            return Err(corrupt());
        }
        Ok((d, m))
    }

    /// Idempotency covers business arguments (including CAS), never request IDs.
    fn write(
        &self,
        ctx: MutationContext<'_>,
        args: impl Serialize,
        apply: impl FnOnce(&Intent<'_>) -> DomainResult<IpcPayload>,
    ) -> DomainResult<IpcPayload> {
        if ctx.client_id.trim().is_empty()
            || ctx.client_id == "host_ui"
            || ctx.idempotency_key.is_some_and(|k| k.trim().is_empty())
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "invalid authenticated client or key",
            ));
        }
        let _guard = writer()?;
        let hash = if let Some(key) = ctx.idempotency_key {
            let hash = sha256_hex(encode(&args)?.as_bytes());
            if let IdempotencyLookup::Matched(json) =
                self.store.check_idempotency(ctx.client_id, key, &hash)?
            {
                // Storage persists the PluginRecord for activation, not an IPC envelope.
                if let Ok(record) = serde_json::from_str::<PluginRecord>(&json) {
                    return Ok(IpcPayload::PluginMutated {
                        warnings: self
                            .current_manifest(&record)
                            .map(|m| m.runtime_warnings())
                            .unwrap_or_default(),
                        record,
                        operation_id: None,
                    });
                }
                let cached = serde_json::from_str(&json).map_err(|_| corrupt())?;
                if let IpcPayload::ApprovalPending { approval, .. } = &cached {
                    let id = &approval.operation_id;
                    let mut operation = self.store.get_operation(id)?.ok_or_else(corrupt)?;
                    if operation.operation_id != *id
                        || operation.client_id != ctx.client_id
                        || operation.kind != action_key(approval.action)?
                    {
                        return Err(corrupt());
                    }
                    if operation.status == OperationStatus::PendingApproval
                        && Utc::now() >= approval.expires_at
                    {
                        // The writer lock is already held. Reconcile overdue approvals
                        // even if the periodic expiry sweep has not run yet.
                        operation = self.decide(id, false)?;
                    }
                    if operation.status.is_terminal() {
                        return Ok(IpcPayload::Operation { operation });
                    }
                }
                return Ok(cached);
            }
            Some(hash)
        } else {
            None
        };
        let intent = Intent { ctx, hash };
        let payload = apply(&intent)?;
        if !matches!(payload, IpcPayload::PluginMutated { .. })
            && let (Some(key), Some(hash)) = (ctx.idempotency_key, &intent.hash)
        {
            self.store
                .save_idempotency(ctx.client_id, key, hash, &encode(&payload)?)?;
        }
        Ok(payload)
    }

    pub fn create_plugin(
        &self,
        ctx: MutationContext<'_>,
        json: &str,
        as_draft: bool,
    ) -> DomainResult<IpcPayload> {
        self.write(ctx, ("create_plugin", json, as_draft), |intent| {
            let m = parse_candidate(json)?;
            self.apps.validate(&m)?;
            if as_draft {
                let warnings = m.runtime_warnings();
                self.unclaimed(&m.id)?;
                let (manifest_json, content_hash) = canonical_manifest_json_and_hash(&m)?;
                let now = Utc::now();
                let draft = DraftRecord {
                    draft_id: Uuid::new_v4().to_string(),
                    plugin_id: m.id,
                    status: DraftStatus::Draft,
                    origin: PluginOrigin::AiCreated,
                    locked: false,
                    base_revision: None,
                    draft_revision: 1,
                    client_id: ctx.client_id.into(),
                    content_hash,
                    manifest_json,
                    user_taken_over: false,
                    expires_at: now + Duration::minutes(15),
                    revoked_at: None,
                    created_at: now,
                    updated_at: now,
                };
                self.store.save_draft(&draft)?;
                return Ok(IpcPayload::DraftCreated { draft, warnings });
            }
            let base = self.creation_base(&m.id)?;
            self.submit(
                intent,
                m,
                ApprovalAction::CreatePlugin,
                base.as_ref(),
                PluginStatus::Active,
                None,
            )
        })
    }

    pub fn update_plugin(
        &self,
        ctx: MutationContext<'_>,
        id: &str,
        json: &str,
        expected: u64,
        draft_id: Option<&str>,
    ) -> DomainResult<IpcPayload> {
        self.write(
            ctx,
            ("update_plugin", id, json, expected, draft_id),
            |intent| {
                let m = parse_candidate(json)?;
                self.apps.validate(&m)?;
                verify_id(&m, id)?;
                if let Some(draft_id) = draft_id {
                    let (draft, previous) = self.draft(draft_id, ctx.client_id, Some(expected))?;
                    verify_id(&m, &draft.plugin_id)?;
                    if !self.conflicts(&m)?.is_empty() {
                        return Err(conflict());
                    }
                    if draft.can_auto_edit(
                        ctx.client_id,
                        expected,
                        low_risk(&previous) && low_risk(&m),
                        Utc::now(),
                    ) {
                        return self.edit_draft(draft, &m);
                    }
                    return self.submit(
                        intent,
                        m,
                        ApprovalAction::UpdatePlugin,
                        None,
                        PluginStatus::PendingApproval,
                        Some(&draft),
                    );
                }
                let current = self.existing(id, expected)?;
                if current.status == PluginStatus::Deleted {
                    return Err(missing());
                }
                self.inspect_manifest_internal(&current)?;
                self.submit(
                    intent,
                    m,
                    ApprovalAction::UpdatePlugin,
                    Some(&current),
                    current.status,
                    None,
                )
            },
        )
    }

    fn edit_draft(&self, mut draft: DraftRecord, m: &PluginManifest) -> DomainResult<IpcPayload> {
        (draft.manifest_json, draft.content_hash) = canonical_manifest_json_and_hash(m)?;
        draft.draft_revision = draft.draft_revision.checked_add(1).ok_or_else(corrupt)?;
        draft.updated_at = Utc::now();
        self.store.save_draft(&draft)?;
        Ok(IpcPayload::DraftCreated {
            draft,
            warnings: m.runtime_warnings(),
        })
    }

    pub fn commit_draft(
        &self,
        ctx: MutationContext<'_>,
        draft_id: &str,
        expected: u64,
    ) -> DomainResult<IpcPayload> {
        self.write(ctx, ("commit_draft", draft_id, expected), |intent| {
            let (draft, m) = self.draft(draft_id, ctx.client_id, Some(expected))?;
            self.submit(
                intent,
                m,
                ApprovalAction::CommitDraft,
                None,
                PluginStatus::Active,
                Some(&draft),
            )
        })
    }

    pub fn toggle_plugin(
        &self,
        ctx: MutationContext<'_>,
        id: &str,
        enabled: bool,
        expected: u64,
    ) -> DomainResult<IpcPayload> {
        self.write(ctx, ("toggle_plugin", id, enabled, expected), |intent| {
            let r = self.existing(id, expected)?;
            if !matches!(r.status, PluginStatus::Active | PluginStatus::Disabled) {
                return Err(invalid("cannot toggle this plugin state"));
            }
            if !enabled {
                return self.deactivate(intent, &r, PluginStatus::Disabled, "toggle_plugin");
            }
            self.submit(
                intent,
                self.current_manifest(&r)?,
                ApprovalAction::TogglePlugin,
                Some(&r),
                PluginStatus::Active,
                None,
            )
        })
    }

    pub fn delete_plugin(
        &self,
        ctx: MutationContext<'_>,
        id: &str,
        expected: u64,
    ) -> DomainResult<IpcPayload> {
        self.write(ctx, ("delete_plugin", id, expected), |intent| {
            let r = self.existing(id, expected)?;
            if r.status == PluginStatus::Deleted {
                return Err(missing());
            }
            self.deactivate(intent, &r, PluginStatus::Deleted, "delete_plugin")
        })
    }

    fn deactivate(
        &self,
        intent: &Intent<'_>,
        current: &PluginRecord,
        status: PluginStatus,
        action: &str,
    ) -> DomainResult<IpcPayload> {
        let warnings = self.inspect_manifest_internal(current)?.runtime_warnings();
        let record = self.store.update_plugin_status_cas(
            &current.id,
            current.active_revision,
            status,
            intent.ctx.client_id,
            action,
            intent.ctx.idempotency_key.zip(intent.hash.as_deref()),
        )?;
        Ok(IpcPayload::PluginMutated {
            record,
            warnings,
            operation_id: None,
        })
    }

    pub fn restore_plugin(
        &self,
        ctx: MutationContext<'_>,
        id: &str,
        expected: u64,
        target: Option<u64>,
    ) -> DomainResult<IpcPayload> {
        self.write(ctx, ("restore_plugin", id, expected, target), |intent| {
            let r = self.existing(id, expected)?;
            let number = match target {
                Some(number) => number,
                None if r.status == PluginStatus::Deleted => expected,
                None => self
                    .store
                    .previous_content_revision(&r)?
                    .ok_or_else(missing)?,
            };
            if number == 0 || number > expected {
                return Err(missing());
            }
            let m = self.revision(id, number)?.manifest;
            self.submit(
                intent,
                m,
                ApprovalAction::RestorePlugin,
                Some(&r),
                PluginStatus::Active,
                None,
            )
        })
    }

    fn submit(
        &self,
        intent: &Intent<'_>,
        m: PluginManifest,
        action: ApprovalAction,
        base: Option<&PluginRecord>,
        status: PluginStatus,
        draft: Option<&DraftRecord>,
    ) -> DomainResult<IpcPayload> {
        allowed(&m)?;
        runnable_runtime(&m)?;
        if status == PluginStatus::Active {
            m.require_current_platform()?;
            self.apps.validate(&m)?;
        }
        if status != PluginStatus::Deleted && !self.conflicts(&m)?.is_empty() {
            return Err(conflict());
        }
        let client = intent.ctx.client_id;
        let warnings = m.runtime_warnings();
        if base.is_none()
            && low_risk(&m)
            && matches!(
                action,
                ApprovalAction::CreatePlugin | ApprovalAction::CommitDraft
            )
        {
            if let Some(d) = draft {
                check_draft(d, client, d.draft_revision)?;
            }
            // This check shares the writer guard with activation, including
            // draft commits. Disabled items continue to reserve their names.
            let owned = self.list_plugins(None, None, None)?;
            if owned
                .iter()
                .filter(|record| {
                    record.origin == PluginOrigin::AiCreated
                        && record.status != PluginStatus::Deleted
                        && record.created_by_client.as_deref() == Some(client)
                })
                .count()
                >= 32
            {
                return Err(DomainError::new(
                    ErrorCode::QuotaExceeded,
                    "automatic activation requires fewer than 32 non-deleted plugins for this client",
                ));
            }
            let (record, _) = self.store.activate_plugin(&ActivationPlan {
                approved_permissions: m.permissions.clone(),
                manifest: m,
                origin: PluginOrigin::AiCreated,
                status,
                expected_revision: Some(0),
                actor_client_id: client.into(),
                idempotency_key: intent.ctx.idempotency_key.map(str::to_owned),
                request_hash: intent.hash.clone(),
                operation_id: None,
                audit_action: action_key(action)?.into(),
                commit_draft_id: draft.map(|d| d.draft_id.clone()),
            })?;
            if let Ok(mut queue) = self.new_shortcuts.lock() {
                queue.push_back(record.clone());
            }
            self.notify_approval_change();
            return Ok(IpcPayload::PluginMutated {
                warnings,
                record,
                operation_id: None,
            });
        }
        let change = Change {
            before: base.map(|p| (p.status, p.content_hash.clone())),
            after: status,
            draft: draft.map(|d| (d.draft_id.clone(), d.draft_revision)),
        };
        let base_revision = if action == ApprovalAction::UpdatePlugin && draft.is_some() {
            draft.map(|d| d.draft_revision)
        } else {
            base.map(|r| r.active_revision)
        };
        let operation_id = Uuid::new_v4().to_string();
        let path = self.store.data_paths().candidate_file(&operation_id);
        let (json, content_hash) = canonical_manifest_json_and_hash(&m)?;
        let now = Utc::now();
        let kind = action_key(action)?;
        let approval = ApprovalRecord {
            operation_id: operation_id.clone(),
            plugin_id: m.id.clone(),
            client_id: client.into(),
            action,
            action_summary: format!("{kind} {} ({status:?})", m.id),
            base_revision,
            target_revision: if action == ApprovalAction::AuthorizeUrlRun {
                base_revision.ok_or_else(corrupt)?
            } else {
                base_revision
                    .unwrap_or(0)
                    .checked_add(1)
                    .ok_or_else(corrupt)?
            },
            candidate_snapshot_path: Some(path.to_str().ok_or_else(corrupt)?.into()),
            content_hash,
            requested_permissions: m.permissions,
            diff_summary: encode(&change)?,
            status: ApprovalStatus::Pending,
            expires_at: now + Duration::minutes(15),
            created_at: now,
            decided_at: None,
        };
        let operation = OperationRecord {
            operation_id,
            client_id: client.into(),
            kind: kind.into(),
            status: OperationStatus::PendingApproval,
            steps: vec![],
            summary: Some(approval.action_summary.clone()),
            result_json: None,
            error: None,
            created_at: now,
            updated_at: now,
        };
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| dotools_storage::storage_io_error("create approval candidate", e))?;
        let written = file
            .write_all(json.as_bytes())
            .and_then(|_| file.sync_all());
        drop(file);
        if let Err(error) = written
            .map_err(|e| dotools_storage::storage_io_error("write approval candidate", e))
            .and_then(|_| {
                self.store
                    .save_approval_and_operation(&approval, &operation)
            })
        {
            let _ = fs::remove_file(path);
            return Err(error);
        }
        self.notify_approval_change();
        Ok(IpcPayload::ApprovalPending {
            warnings,
            operation,
            approval,
        })
    }

    fn candidate(&self, a: &ApprovalRecord) -> DomainResult<PluginManifest> {
        let path = self.store.data_paths().candidate_file(&a.operation_id);
        if a.candidate_snapshot_path.as_deref() != path.to_str()
            || !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file())
        {
            return Err(corrupt());
        }
        let mut bytes = Vec::new();
        fs::File::open(path)
            .map_err(|e| dotools_storage::storage_io_error("open approval candidate", e))?
            .take(MAX_PLUGIN_JSON_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| dotools_storage::storage_io_error("read approval candidate", e))?;
        if sha256_hex(&bytes) != a.content_hash {
            return Err(corrupt());
        }
        let m = parse_strict_plugin_bytes(&bytes)?;
        allowed(&m)?;
        if m.id != a.plugin_id
            || m.permissions != a.requested_permissions
            || canonical_manifest_json_and_hash(&m)?.1 != a.content_hash
        {
            return Err(corrupt());
        }
        Ok(m)
    }

    /// The UI can diff the bound versions without reading an unverified path.
    /// A decision always performs its own independent checks afterwards.
    pub fn approval_preview_internal(&self, id: &str) -> DomainResult<ApprovalPreview> {
        let _guard = writer()?;
        let (approval, op) = self.approval_pair(id)?;
        if op.status != OperationStatus::PendingApproval || Utc::now() >= approval.expires_at {
            return Err(invalid("approval is no longer pending"));
        }
        let change: Change = serde_json::from_str(&approval.diff_summary).map_err(|_| corrupt())?;
        let candidate = self.candidate(&approval)?;
        let before = if approval.action == ApprovalAction::CommitDraft {
            None
        } else if let Some((draft, revision)) = &change.draft {
            let (_, manifest) = self.draft(draft, &approval.client_id, Some(*revision))?;
            verify_id(&manifest, &candidate.id)?;
            Some(manifest)
        } else if let Some(revision) = approval.base_revision {
            let record = self.existing(&approval.plugin_id, revision)?;
            Some(self.inspect_manifest_internal(&record)?)
        } else {
            None
        };
        let draft_edit = change.draft.is_some() && approval.action == ApprovalAction::UpdatePlugin;
        Ok(ApprovalPreview {
            approval,
            before,
            candidate,
            target_status: (!draft_edit).then_some(change.after),
        })
    }

    /// For the native approval UI only. Never expose decisions over IPC/MCP.
    pub fn decide_approval_internal(
        &self,
        operation_id: &str,
        approve: bool,
    ) -> DomainResult<OperationRecord> {
        let _guard = writer()?;
        self.decide(operation_id, approve)
    }

    fn approval_pair(&self, id: &str) -> DomainResult<(ApprovalRecord, OperationRecord)> {
        let uuid = Uuid::parse_str(id).map_err(|_| missing())?;
        if uuid.to_string() != id {
            return Err(missing());
        }
        let a = self.store.get_approval(id)?.ok_or_else(missing)?;
        let op = self.store.get_operation(id)?.ok_or_else(missing)?;
        if a.status != ApprovalStatus::Pending || a.decided_at.is_some() {
            return Err(invalid("approval already decided"));
        }
        if op.operation_id != id
            || a.operation_id != id
            || a.client_id != op.client_id
            || a.client_id.trim().is_empty()
            || a.client_id == "host_ui"
            || op.kind != action_key(a.action)?
            || (op.status == OperationStatus::PendingApproval
                && op.summary.as_deref() != Some(&a.action_summary))
            || a.base_revision
                .unwrap_or(0)
                .checked_add(u64::from(a.action != ApprovalAction::AuthorizeUrlRun))
                != Some(a.target_revision)
        {
            return Err(corrupt());
        }
        Ok((a, op))
    }

    fn decide(&self, id: &str, approve: bool) -> DomainResult<OperationRecord> {
        let (a, mut op) = self.approval_pair(id)?;
        // Storage commits the operation alongside the pointer. If the host died
        // before marking the approval, reconcile without replaying an activation.
        if op.status == OperationStatus::Succeeded {
            let r = self.revision(&a.plugin_id, a.target_revision)?;
            let applied: PluginRecord =
                serde_json::from_str(op.result_json.as_deref().ok_or_else(corrupt)?)
                    .map_err(|_| corrupt())?;
            if r.content_hash != a.content_hash
                || r.manifest.permissions != a.requested_permissions
                || applied.id != a.plugin_id
                || applied.active_revision != a.target_revision
                || applied.content_hash != a.content_hash
                || applied.approved_permissions != a.requested_permissions
            {
                return Err(corrupt());
            }
            return self.finish(a, op, ApprovalStatus::Approved);
        }
        if op.status != OperationStatus::PendingApproval {
            return Err(invalid("operation is no longer pending"));
        }
        if Utc::now() >= a.expires_at {
            return self.finish(a, op, ApprovalStatus::Expired);
        }
        if !approve {
            return self.finish(a, op, ApprovalStatus::Rejected);
        }

        let m = self.candidate(&a)?;
        if a.action == ApprovalAction::AuthorizeUrlRun {
            let current = self.get_plugin(&a.plugin_id)?;
            if current.status != PluginStatus::Active
                || current.active_revision != a.target_revision
                || current.content_hash != a.content_hash
                || !url_runs::needs_grant(&m)
            {
                return Err(invalid("URL shortcut changed before approval"));
            }
            return self.finish(a, op, ApprovalStatus::Approved);
        }
        runnable_runtime(&m)?;
        let change: Change = serde_json::from_str(&a.diff_summary).map_err(|_| corrupt())?;
        if change.after == PluginStatus::Active {
            m.require_current_platform()?;
            self.apps.validate(&m)?;
        }
        let draft = if let Some((draft_id, revision)) = &change.draft {
            let (draft, previous) = self.draft(draft_id, &a.client_id, Some(*revision))?;
            verify_id(&previous, &m.id)?;
            if a.action == ApprovalAction::CommitDraft && draft.content_hash != a.content_hash {
                return Err(corrupt());
            }
            Some(draft)
        } else {
            None
        };
        let edit = draft.is_some() && a.action == ApprovalAction::UpdatePlugin;
        let base = if let Some((status, hash)) = change.before {
            let current = self.existing(&m.id, a.base_revision.ok_or_else(corrupt)?)?;
            if current.status != status || current.content_hash != hash || draft.is_some() {
                return Err(corrupt());
            }
            Some(current)
        } else {
            self.unclaimed(&m.id)?;
            None
        };
        let valid = match a.action {
            ApprovalAction::CreatePlugin => {
                draft.is_none()
                    && change.after == PluginStatus::Active
                    && base.as_ref().map_or_else(
                        || a.base_revision.is_none(),
                        |record| record.status == PluginStatus::Deleted,
                    )
            }
            ApprovalAction::CommitDraft => {
                draft.is_some() && a.base_revision.is_none() && change.after == PluginStatus::Active
            }
            ApprovalAction::UpdatePlugin if edit => {
                a.base_revision == draft.as_ref().map(|d| d.draft_revision)
                    && change.after == PluginStatus::PendingApproval
            }
            ApprovalAction::UpdatePlugin => base
                .as_ref()
                .is_some_and(|r| r.status == change.after && r.status != PluginStatus::Deleted),
            ApprovalAction::TogglePlugin => base.as_ref().is_some_and(|r| {
                r.content_hash == a.content_hash
                    && matches!(change.after, PluginStatus::Active | PluginStatus::Disabled)
            }),
            ApprovalAction::DeletePlugin => base.as_ref().is_some_and(|r| {
                r.content_hash == a.content_hash && change.after == PluginStatus::Deleted
            }),
            ApprovalAction::RestorePlugin => base.is_some() && change.after == PluginStatus::Active,
            ApprovalAction::ExecuteHighRiskWorkflow | ApprovalAction::AuthorizeUrlRun => false,
        };
        if !valid || a.action_summary != format!("{} {} ({:?})", op.kind, m.id, change.after) {
            return Err(corrupt());
        }
        if change.after != PluginStatus::Deleted && !self.conflicts(&m)?.is_empty() {
            return Err(conflict());
        }
        if Utc::now() >= a.expires_at {
            return self.finish(a, op, ApprovalStatus::Expired);
        }
        if let Some(d) = draft.as_ref() {
            check_draft(d, &a.client_id, d.draft_revision)?;
        }
        if edit {
            self.edit_draft(draft.ok_or_else(corrupt)?, &m)?;
        } else {
            self.store.activate_plugin(&ActivationPlan {
                manifest: m,
                origin: if a.action == ApprovalAction::CreatePlugin {
                    PluginOrigin::AiCreated
                } else {
                    base.as_ref().map_or(PluginOrigin::AiCreated, |r| r.origin)
                },
                status: change.after,
                approved_permissions: a.requested_permissions.clone(),
                expected_revision: Some(a.base_revision.unwrap_or(0)),
                actor_client_id: a.client_id.clone(),
                idempotency_key: None,
                request_hash: None,
                operation_id: Some(id.into()),
                audit_action: op.kind.clone(),
                commit_draft_id: draft.map(|d| d.draft_id),
            })?;
            op = self.store.get_operation(id)?.ok_or_else(corrupt)?;
        }
        self.finish(a, op, ApprovalStatus::Approved)
    }

    fn finish(
        &self,
        mut a: ApprovalRecord,
        mut op: OperationRecord,
        status: ApprovalStatus,
    ) -> DomainResult<OperationRecord> {
        let now = Utc::now();
        a.status = status;
        a.decided_at = Some(now);
        op.status = match status {
            ApprovalStatus::Approved => OperationStatus::Succeeded,
            ApprovalStatus::Rejected => OperationStatus::Rejected,
            ApprovalStatus::Expired => OperationStatus::Expired,
            ApprovalStatus::Cancelled => OperationStatus::Cancelled,
            _ => return Err(corrupt()),
        };
        op.updated_at = now;
        self.store.save_approval_and_operation(&a, &op)?;
        self.notify_approval_change();
        let _ = fs::remove_file(self.store.data_paths().candidate_file(&a.operation_id));
        Ok(op)
    }

    /// Called under the same writer as a decision. Skip the startup-only
    /// candidate directory scan during regular queries.
    pub fn expire_approvals_internal(&self) -> DomainResult<()> {
        let _guard = writer()?;
        let now = Utc::now();
        for approval in self.store.list_pending_approvals()? {
            if approval.expires_at <= now {
                self.decide(&approval.operation_id, false)?;
            }
        }
        Ok(())
    }

    /// Reconcile interrupted decisions and sweep orphan candidates at startup.
    pub fn reconcile_approvals_internal(&self) -> DomainResult<usize> {
        let _guard = writer()?;
        let mut count = 0;
        for a in self.store.list_pending_approvals()? {
            let op = self
                .store
                .get_operation(&a.operation_id)?
                .ok_or_else(corrupt)?;
            if op.status == OperationStatus::Cancelled {
                let (pending, cancelled) = self.approval_pair(&a.operation_id)?;
                self.finish(pending, cancelled, ApprovalStatus::Cancelled)?;
                count += 1;
            } else if op.status == OperationStatus::Succeeded
                || (op.status == OperationStatus::PendingApproval && Utc::now() >= a.expires_at)
            {
                self.decide(&a.operation_id, false)?;
                count += 1;
            }
        }
        // Sweep any orphan candidate files whose operation is no longer Pending.
        let pending_ids: std::collections::HashSet<String> = self
            .store
            .list_pending_approvals()?
            .into_iter()
            .map(|a| a.operation_id)
            .collect();
        if let Ok(entries) = fs::read_dir(&self.store.data_paths().candidates_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_symlink() || !path.is_file() {
                    continue;
                }
                if let Some(fname) = path.file_name().and_then(|s| s.to_str())
                    && let Some(op_id) = fname.strip_suffix(".plugin.json")
                    && !pending_ids.contains(op_id)
                {
                    let _ = fs::remove_file(&path);
                }
            }
        }
        Ok(count)
    }
}

fn action_key(action: ApprovalAction) -> DomainResult<&'static str> {
    Ok(match action {
        ApprovalAction::CreatePlugin => "create_plugin",
        ApprovalAction::CommitDraft => "commit_draft",
        ApprovalAction::UpdatePlugin => "update_plugin",
        ApprovalAction::DeletePlugin => "delete_plugin",
        ApprovalAction::TogglePlugin => "toggle_plugin",
        ApprovalAction::RestorePlugin => "restore_plugin",
        ApprovalAction::AuthorizeUrlRun => "authorize_url_run",
        ApprovalAction::ExecuteHighRiskWorkflow => return Err(invalid("not a lifecycle action")),
    })
}
