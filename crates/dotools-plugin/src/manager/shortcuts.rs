//! Native shortcut management. No IPC command accepts a ShortcutChange.
use super::*;

/// A single operation reviewed in the host's native confirmation panel.
#[derive(Clone)]
pub enum ShortcutChange {
    Edit(Box<PluginManifest>),
    Toggle(bool),
    Delete,
    Lock(bool),
    Restore { revision: u64, content_hash: String },
}

impl PluginManager {
    pub fn shortcut_revision_internal(
        &self,
        id: &str,
        revision: u64,
    ) -> DomainResult<PluginRevisionRecord> {
        let mut entry = self.revision(id, revision)?;
        if entry.status == Some(PluginStatus::Deleted) && revision > 1 {
            // A deletion keeps the exact manifest; recover the preceding state.
            entry.status = self
                .store
                .get_plugin_revision(id, revision - 1)?
                .filter(|prior| prior.content_hash == entry.content_hash)
                .and_then(|prior| prior.status);
        }
        Ok(entry)
    }

    /// Guard the exact record (including its lock) shown at confirmation time.
    /// Status changes and rollbacks create new revisions, preserving undo history.
    pub fn manage_shortcut_internal(
        &self,
        reviewed: &PluginRecord,
        change: ShortcutChange,
    ) -> DomainResult<PluginRecord> {
        let _guard = writer()?;
        let current = self.get_plugin(&reviewed.id)?;
        if current.active_revision != reviewed.active_revision {
            return Err(DomainError::revision_conflict(
                reviewed.active_revision,
                current.active_revision,
            ));
        }
        if current != *reviewed || current.origin == PluginOrigin::Builtin {
            return Err(invalid(
                "shortcut changed or protected; refresh before editing",
            ));
        }
        let id = &current.id;
        let rev = current.active_revision;
        if let ShortcutChange::Lock(locked) = change {
            self.inspect_manifest_internal(&current)?;
            return self.store.set_plugin_locked(id, locked);
        }
        protect(&current)?;
        let editable = matches!(
            current.status,
            PluginStatus::Active | PluginStatus::Disabled
        );
        let before;
        let (manifest, status, action, copied_from_revision) = match change {
            ShortcutChange::Edit(m) if editable => {
                verify_id(&m, id)?;
                before = self.inspect_manifest_internal(&current)?;
                // Editing never grants additional capabilities or changes the runtime.
                if before.permissions != m.permissions
                    || before.runtime != m.runtime
                    || before.kind != m.kind
                {
                    return Err(invalid("cannot change shortcut capabilities"));
                }
                (
                    parse_candidate(&encode(&m)?)?,
                    current.status,
                    "ui_update_shortcut",
                    None,
                )
            }
            ShortcutChange::Restore {
                revision,
                content_hash,
            } if (editable || current.status == PluginStatus::Deleted)
                && revision > 0
                && revision <= rev =>
            {
                before = self.inspect_manifest_internal(&current)?;
                let old = self.shortcut_revision_internal(id, revision)?;
                if content_hash != old.content_hash {
                    return Err(corrupt());
                }
                self.check_restore_capacity(&current, &self.store.plugin_inventory()?)?;
                let status = old.restore_status();
                (old.manifest, status, "ui_restore_shortcut", Some(revision))
            }
            ShortcutChange::Toggle(enabled) if editable => {
                let status = if enabled {
                    let manifest = self.current_manifest(&current)?;
                    manifest.require_current_platform()?;
                    self.apps.validate(&manifest)?;
                    allowed(&manifest)?;
                    runnable_runtime(&manifest)?;
                    if manifest.permissions != current.approved_permissions {
                        return Err(invalid("unapproved shortcut permissions"));
                    }
                    let conflicts =
                        self.plugin_conflicts(&manifest, &self.store.plugin_inventory()?)?;
                    if !conflicts.is_empty() {
                        return Err(conflict(&conflicts));
                    }
                    PluginStatus::Active
                } else {
                    PluginStatus::Disabled
                };
                return self.store.update_plugin_status_cas(
                    id,
                    rev,
                    status,
                    "host_ui",
                    "ui_toggle_shortcut",
                    None,
                );
            }
            ShortcutChange::Delete if current.status != PluginStatus::Deleted => {
                return self.store.update_plugin_status_cas(
                    id,
                    rev,
                    PluginStatus::Deleted,
                    "host_ui",
                    "ui_delete_shortcut",
                    None,
                );
            }
            _ => return Err(invalid("shortcut cannot be changed in its current state")),
        };
        allowed(&manifest)?;
        runnable_runtime(&manifest)?;
        if status == PluginStatus::Active {
            manifest.require_current_platform()?;
            self.apps.validate(&manifest)?;
        }
        self.check_native_bindings(&manifest, current.origin, Some(&before))?;
        let (record, _) = self.store.activate_plugin(&ActivationPlan {
            approved_permissions: manifest.permissions.clone(),
            manifest,
            expected_revision: Some(rev),
            origin: current.origin,
            status,
            actor_client_id: "host_ui".into(),
            audit_action: action.into(),
            commit_draft_id: None,
            copied_from_revision,
            idempotency_key: None,
            request_hash: None,
        })?;
        Ok(record)
    }

    /// Atomically consume a native UI notification for an auto-activated item.
    pub fn take_new_shortcut_internal(&self) -> Option<PluginRecord> {
        self.new_shortcuts.lock().ok()?.pop_front()
    }

    pub fn undo_ai_change_internal(&self, id: &str, expected_revision: u64) -> DomainResult<()> {
        let _guard = writer()?;
        let record = self.existing(id, expected_revision)?;
        if record.origin == PluginOrigin::UserManual && record.modified_by_ai {
            let revision = expected_revision.checked_sub(1).ok_or_else(missing)?;
            let old = self.revision(id, revision)?;
            let status = old.status.ok_or_else(missing)?;
            if status == PluginStatus::Deleted {
                self.store.update_plugin_status_cas(
                    id,
                    expected_revision,
                    status,
                    "host_ui",
                    "ui_undo_manual_change",
                    None,
                )?;
                return Ok(());
            }
            if !matches!(status, PluginStatus::Active | PluginStatus::Disabled) {
                return Err(invalid("previous shortcut state cannot be restored"));
            }
            let manifest = old.manifest;
            allowed(&manifest)?;
            runnable_runtime(&manifest)?;
            if status == PluginStatus::Active {
                manifest.require_current_platform()?;
                self.apps.validate(&manifest)?;
            }
            self.check_native_bindings(&manifest, record.origin, None)?;
            self.store.activate_plugin(&ActivationPlan {
                approved_permissions: manifest.permissions.clone(),
                manifest,
                expected_revision: Some(expected_revision),
                origin: record.origin,
                status,
                actor_client_id: "host_ui".into(),
                audit_action: "ui_undo_manual_change".into(),
                commit_draft_id: None,
                copied_from_revision: Some(revision),
                idempotency_key: None,
                request_hash: None,
            })?;
            return Ok(());
        }
        if record.origin != PluginOrigin::AiCreated || record.status != PluginStatus::Active {
            return Err(invalid("shortcut is no longer eligible for undo"));
        }
        self.store.update_plugin_status_cas(
            id,
            expected_revision,
            PluginStatus::Disabled,
            "host_ui",
            "ui_undo_auto_activation",
            None,
        )?;
        Ok(())
    }
}
