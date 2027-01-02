use crate::{TriggerBindings, policy::*};
use chrono::{Duration, Utc};
use dotools_protocol::*;
use dotools_storage::{ActivationPlan, IdempotencyLookup, PluginInventory, PluginStore};
use serde::Serialize;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

mod shortcuts;
mod simulate;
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

enum ManifestSource<'a> {
    Submitted,
    Draft(&'a DraftRecord),
    Revision(u64),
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
    new_shortcuts: Arc<Mutex<std::collections::VecDeque<PluginRecord>>>,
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
fn conflict(fields: &[String]) -> DomainError {
    DomainError::new(
        ErrorCode::KeywordConflict,
        format!("binding conflict: {}", fields.join(", ")),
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
            new_shortcuts: Default::default(),
        }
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
    /// IPC mutations, through the activation commit.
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
        self.check_native_bindings(&manifest, PluginOrigin::UserManual, None)?;
        let (record, _) = self.store.activate_plugin(&ActivationPlan {
            approved_permissions: manifest.permissions.clone(),
            manifest,
            expected_revision: Some(base.map_or(0, |record| record.active_revision)),
            origin: PluginOrigin::UserManual,
            status: PluginStatus::Active,
            actor_client_id: "host_ui".into(),
            audit_action: "ui_create_shortcut".into(),
            commit_draft_id: None,
            copied_from_revision: None,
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

    /// Load only a runnable, revision-bound version. Drafts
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
        self.check_native_bindings(m, PluginOrigin::AiCreated, None)
    }

    fn check_native_bindings(
        &self,
        m: &PluginManifest,
        origin: PluginOrigin,
        previous: Option<&PluginManifest>,
    ) -> DomainResult<()> {
        let inventory = self.store.plugin_inventory()?;
        let conflicts = if origin == PluginOrigin::UserManual {
            self.plugin_conflicts(m, &inventory)?
        } else {
            self.conflicts(m, previous, &mut Vec::new(), &inventory)?
        };
        if !conflicts.is_empty() {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                format!("trigger keyword conflict: {}", conflicts.join(", ")),
            ));
        }
        Ok(())
    }

    fn conflicts(
        &self,
        m: &PluginManifest,
        previous: Option<&PluginManifest>,
        warnings: &mut Vec<String>,
        inventory: &PluginInventory,
    ) -> DomainResult<Vec<String>> {
        let conflicts = self.apps.check_bindings(m, previous, warnings)?;
        if !conflicts.is_empty() {
            return Ok(conflicts);
        }
        self.plugin_conflicts(m, inventory)
    }

    fn plugin_conflicts(
        &self,
        m: &PluginManifest,
        inventory: &PluginInventory,
    ) -> DomainResult<Vec<String>> {
        let mut bindings = self.reserved.clone();
        for (record, json) in inventory.bound_manifests() {
            if record.id != m.id && record.status != PluginStatus::Deleted {
                match parse_strict_plugin_str(json) {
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

    fn check_manual_change(
        &self,
        client: &str,
        current: &PluginRecord,
        proposed: Option<&PluginManifest>,
    ) -> DomainResult<()> {
        if current.origin != PluginOrigin::UserManual {
            return Ok(());
        }
        self.store.check_manual_write(client)?;
        if let Some(m) = proposed {
            let old = self.inspect_manifest_internal(current)?;
            if m.kind != old.kind
                || m.runtime != old.runtime
                || m.permissions != old.permissions
                || m.has_high_risk_permissions()
                || m.action.as_ref().map(std::mem::discriminant)
                    != old.action.as_ref().map(std::mem::discriminant)
            {
                return Err(DomainError::new(
                    ErrorCode::PermissionDenied,
                    "Manual shortcuts cannot change action type or capabilities through MCP",
                ));
            }
        }
        Ok(())
    }

    fn notify_change(&self, record: &PluginRecord) {
        if let Ok(mut queue) = self.new_shortcuts.lock() {
            queue.retain(|old| old.id != record.id);
            queue.push_back(record.clone());
        }
    }

    // Replays and cleanup must still work when the application catalog is unavailable.
    fn saved_warnings(&self, manifest: &PluginManifest) -> Vec<String> {
        let mut warnings = manifest.runtime_warnings();
        let _ = self
            .apps
            .check_bindings(manifest, Some(manifest), &mut warnings);
        warnings
    }

    fn creation_base(&self, id: &str) -> DomainResult<Option<PluginRecord>> {
        if let Some(current) = self.store.get_plugin(id)? {
            protect(&current)?;
            if current.status == PluginStatus::Deleted {
                self.inspect_manifest_internal(&current)?;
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
                #[derive(serde::Deserialize)]
                struct Cached {
                    #[serde(flatten)]
                    record: PluginRecord,
                    previous: Option<dotools_protocol::PluginVersion>,
                }
                if let Ok(Cached { record, previous }) = serde_json::from_str::<Cached>(&json) {
                    let warnings = self
                        .current_manifest(&record)
                        .map(|m| self.saved_warnings(&m))
                        .unwrap_or_default();
                    return Ok(self.mutation_result(ctx.client_id, record, previous, warnings));
                }
                let cached = serde_json::from_str(&json).map_err(|_| corrupt())?;
                // A previous release may have cached an approval request. Never
                // replay its candidate or surface an obsolete blocking response.
                if let IpcPayload::ApprovalPending { approval, .. } = &cached {
                    let id = &approval.operation_id;
                    let operation = self.store.get_operation(id)?.ok_or_else(corrupt)?;
                    if operation.operation_id != *id
                        || operation.client_id != ctx.client_id
                        || approval.client_id != ctx.client_id
                    {
                        return Err(corrupt());
                    }
                    if !operation.status.is_terminal() {
                        return Err(DomainError::new(
                            ErrorCode::OperationCancelled,
                            "obsolete pending operation",
                        ));
                    }
                    return Ok(IpcPayload::Operation { operation });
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
                let mut warnings = m.runtime_warnings();
                // Drafts reserve no bindings. Commit and preview check conflicts.
                self.apps.check_bindings(&m, None, &mut warnings)?;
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
            self.activate(
                intent,
                m,
                "create_plugin",
                base.as_ref(),
                PluginStatus::Active,
                ManifestSource::Submitted,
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
                    let (draft, _) = self.draft(draft_id, ctx.client_id, Some(expected))?;
                    verify_id(&m, &draft.plugin_id)?;
                    let mut warnings = m.runtime_warnings();
                    let conflicts =
                        self.conflicts(&m, None, &mut warnings, &self.store.plugin_inventory()?)?;
                    if !conflicts.is_empty() {
                        return Err(conflict(&conflicts));
                    }
                    return self.edit_draft(draft, &m, warnings);
                }
                let current = self.existing(id, expected)?;
                if !matches!(
                    current.status,
                    PluginStatus::Active | PluginStatus::Disabled
                ) {
                    return Err(missing());
                }
                self.activate(
                    intent,
                    m,
                    "update_plugin",
                    Some(&current),
                    current.status,
                    ManifestSource::Submitted,
                )
            },
        )
    }

    fn edit_draft(
        &self,
        mut draft: DraftRecord,
        m: &PluginManifest,
        warnings: Vec<String>,
    ) -> DomainResult<IpcPayload> {
        (draft.manifest_json, draft.content_hash) = canonical_manifest_json_and_hash(m)?;
        draft.draft_revision = draft.draft_revision.checked_add(1).ok_or_else(corrupt)?;
        draft.updated_at = Utc::now();
        self.store.save_draft(&draft)?;
        Ok(IpcPayload::DraftCreated { draft, warnings })
    }

    pub fn commit_draft(
        &self,
        ctx: MutationContext<'_>,
        draft_id: &str,
        expected: u64,
    ) -> DomainResult<IpcPayload> {
        self.write(ctx, ("commit_draft", draft_id, expected), |intent| {
            let (draft, m) = self.draft(draft_id, ctx.client_id, Some(expected))?;
            self.activate(
                intent,
                m,
                "commit_draft",
                None,
                PluginStatus::Active,
                ManifestSource::Draft(&draft),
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
            let m = self.current_manifest(&r)?;
            if r.approved_permissions != m.permissions {
                return Err(invalid("plugin permission binding mismatch"));
            }
            self.activate(
                intent,
                m,
                "toggle_plugin",
                Some(&r),
                PluginStatus::Active,
                ManifestSource::Revision(expected),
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
        self.check_manual_change(intent.ctx.client_id, current, None)?;
        let warnings = self.saved_warnings(&self.inspect_manifest_internal(current)?);
        let record = self.store.update_plugin_status_cas(
            &current.id,
            current.active_revision,
            status,
            intent.ctx.client_id,
            action,
            intent.ctx.idempotency_key.zip(intent.hash.as_deref()),
        )?;
        if current.origin == PluginOrigin::UserManual {
            self.notify_change(&record);
        }
        Ok(self.mutation_result(intent.ctx.client_id, record, Some(current.into()), warnings))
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
            let target = self.shortcut_revision_internal(id, number)?;
            let status = target.restore_status();
            let m = target.manifest;
            self.activate(
                intent,
                m,
                "restore_plugin",
                Some(&r),
                status,
                ManifestSource::Revision(number),
            )
        })
    }

    /// All proxies share one profile quota. Disabled items still reserve a slot.
    fn check_ai_capacity(inventory: &PluginInventory) -> DomainResult<()> {
        Self::check_capacity_with_ceiling(inventory, 32)
    }

    fn check_restore_capacity(
        &self,
        current: &PluginRecord,
        inventory: &PluginInventory,
    ) -> DomainResult<()> {
        if current.origin != PluginOrigin::AiCreated || current.status != PluginStatus::Deleted {
            return Ok(());
        }
        Self::check_capacity_with_ceiling(inventory, self.store.restore_ceiling(current)?.max(32))
    }

    fn check_capacity_with_ceiling(inventory: &PluginInventory, limit: usize) -> DomainResult<()> {
        let at_capacity = inventory.occupied_slots() >= limit;
        if at_capacity {
            return Err(DomainError::new(
                ErrorCode::QuotaExceeded,
                "This profile has reached its AI item limit. Delete an unused AI-created item before adding another one.",
            ));
        }
        Ok(())
    }

    // Evaluate the returned undo operation using the same publication checks,
    // without executing it. A replay must not suggest overwriting a newer edit.
    fn mutation_result(
        &self,
        client: &str,
        record: PluginRecord,
        previous: Option<PluginVersion>,
        warnings: Vec<String>,
    ) -> IpcPayload {
        let check = || -> DomainResult<()> {
            let live = self.existing(&record.id, record.active_revision)?;
            self.check_manual_change(client, &live, None)?;
            let Some(old) = previous else {
                return if record.active_revision == 1 {
                    Ok(())
                } else {
                    Err(missing())
                };
            };
            if old.status == PluginStatus::Deleted {
                return Ok(());
            }
            let snapshot = self.revision(&record.id, old.revision)?;
            if snapshot.restore_status() != old.status {
                return Err(invalid("previous status unavailable"));
            }
            self.preflight(
                client,
                &snapshot.manifest,
                "restore_plugin",
                Some(&live),
                old.status,
            )?;
            Ok(())
        };
        IpcPayload::PluginMutated {
            rollback_error: check().err().map(|err| err.code),
            record,
            previous,
            warnings,
            operation_id: None,
        }
    }

    fn preflight(
        &self,
        client: &str,
        m: &PluginManifest,
        action: &str,
        base: Option<&PluginRecord>,
        status: PluginStatus,
    ) -> DomainResult<Vec<String>> {
        if let Some(current) = base {
            self.check_manual_change(client, current, Some(m))?;
            if current.origin == PluginOrigin::UserManual && action == "create_plugin" {
                return Err(invalid("use restore_plugin to preserve manual ownership"));
            }
        }
        allowed(m)?;
        runnable_runtime(m)?;
        if status == PluginStatus::Active {
            m.require_current_platform()?;
            self.apps.validate(m)?;
        }
        // Compare against the current verified revision, even on restore.
        // Recreating a deleted ID cannot inherit the old bindings.
        let creating = matches!(action, "create_plugin" | "commit_draft");
        let previous = base
            .filter(|_| !creating)
            .map(|record| self.inspect_manifest_internal(record))
            .transpose()?;
        let mut warnings = m.runtime_warnings();
        let inventory = self.store.plugin_inventory()?;
        let conflicts = self.conflicts(m, previous.as_ref(), &mut warnings, &inventory)?;
        if !conflicts.is_empty() {
            return Err(conflict(&conflicts));
        }
        if creating {
            Self::check_ai_capacity(&inventory)?;
        } else if let Some(current) = base {
            self.check_restore_capacity(current, &inventory)?;
        }
        Ok(warnings)
    }

    fn activate(
        &self,
        intent: &Intent<'_>,
        m: PluginManifest,
        action: &'static str,
        base: Option<&PluginRecord>,
        status: PluginStatus,
        source: ManifestSource<'_>,
    ) -> DomainResult<IpcPayload> {
        let (draft, copied_from_revision) = match source {
            ManifestSource::Submitted => (None, None),
            ManifestSource::Draft(draft) => (Some(draft), None),
            ManifestSource::Revision(revision) => (None, Some(revision)),
        };
        let client = intent.ctx.client_id;
        let warnings = self.preflight(client, &m, action, base, status)?;
        let creating = matches!(action, "create_plugin" | "commit_draft");
        if let Some(d) = draft {
            check_draft(d, client, d.draft_revision)?;
        }
        let (record, _) = self.store.activate_plugin(&ActivationPlan {
            approved_permissions: m.permissions.clone(),
            manifest: m,
            origin: if creating {
                PluginOrigin::AiCreated
            } else {
                base.ok_or_else(corrupt)?.origin
            },
            status,
            expected_revision: Some(base.map_or(0, |record| record.active_revision)),
            actor_client_id: client.into(),
            idempotency_key: intent.ctx.idempotency_key.map(str::to_owned),
            request_hash: intent.hash.clone(),
            audit_action: action.into(),
            commit_draft_id: draft.map(|d| d.draft_id.clone()),
            copied_from_revision,
        })?;
        if creating || record.origin == PluginOrigin::UserManual {
            self.notify_change(&record);
        }
        Ok(self.mutation_result(client, record, base.map(Into::into), warnings))
    }
}
