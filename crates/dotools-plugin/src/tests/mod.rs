use super::*;
use chrono::{Duration, Utc};
use dotools_protocol::*;
use dotools_storage::{ActivationPlan, PluginStore, Storage};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::Arc};
use uuid::Uuid;

mod execution;
mod preview;
mod quotas;
mod recreate;

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
struct Host {
    manager: PluginManager,
    store: Arc<Storage>,
    root: Temp,
}

fn host() -> Host {
    let root = Temp(std::env::temp_dir().join(format!("dotools-plugin-test-{}", Uuid::new_v4())));
    let store = Arc::new(Storage::open(&root.0).unwrap());
    let manager = PluginManager::new(store.clone());
    Host {
        root,
        manager,
        store,
    }
}

const A: MutationContext<'_> = MutationContext {
    client_id: "agent-a",
    idempotency_key: None,
};
const B: MutationContext<'_> = MutationContext {
    client_id: "agent-b",
    idempotency_key: None,
};
fn shortcut(id: &str, key: &str) -> Value {
    json!({
        "schema_version":1,"api_version":1,"version":"1.0.0","id":id,"name":"项目仓库",
        "kind":"shortcut","runtime":"declarative","triggers":[{"type":"keyword","keywords":[key]}],
        "permissions":[{"kind":"open_url","schemes":["https"]}],
        "action":{"type":"open_url","url":"https://github.com/liangmang-ai/dotools"}
    })
}
fn low() -> String {
    shortcut("repo", "dt").to_string()
}

#[tokio::test]
async fn unsupported_manifest_features_warn_on_preview_draft_and_submission() {
    let h = host();
    let mut m = shortcut("preview", "dt");
    m["permissions"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"clipboard_read"}));
    m["preferences"] =
        json!([{"key":"token","label":"Token","type":"secret","default":"sensitive"}]);
    m["triggers"] = json!([
        {"type":"hotkey","accelerator":"Ctrl+K"},
        {"type":"regex","pattern":"^dt"},
        {"type":"regex","pattern":"^abc"},
        {"type":"clipboard","content_types":["text"]}
    ]);
    let manifest_json = m.to_string();
    let preview = h
        .manager
        .test_plugin(
            A.client_id,
            TestPluginTarget::CandidateJson {
                manifest_json: manifest_json.clone(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(preview.valid, "{:?}", preview.issues);
    assert_eq!(
        preview
            .warnings
            .iter()
            .filter(|msg| msg.contains("regex"))
            .count(),
        1
    );
    for field in ["preferences", "hotkey", "regex", "clipboard"] {
        assert!(preview.warnings.iter().any(|msg| msg.contains(field)));
    }
    assert!(!preview.warnings.join(" ").contains("sensitive"));
    for as_draft in [true, false] {
        let h = host();
        let response = h
            .manager
            .create_plugin(A, &manifest_json, as_draft)
            .unwrap();
        let warnings = json!(response)["warnings"].as_array().unwrap().clone();
        assert_eq!(warnings.len(), 4);
        assert!(
            warnings
                .iter()
                .all(|msg| preview.warnings.iter().any(|w| msg == w))
        );
    }
    m["permissions"].as_array_mut().unwrap().pop();
    m["triggers"] = json!([{"type":"hotkey","accelerator":"Ctrl+K"}]);
    let response = h.manager.create_plugin(A, &m.to_string(), false).unwrap();
    assert!(matches!(response, IpcPayload::PluginMutated { .. }));
    assert_eq!(json!(response)["warnings"].as_array().unwrap().len(), 2);
}
fn high() -> String {
    let mut m = shortcut("repo", "dt");
    m["permissions"] = json!([{"kind":"clipboard_write"}]);
    m["action"] = json!({"type":"clipboard_set","text":"private content"});
    m.to_string()
}
fn mutated(payload: IpcPayload) -> PluginRecord {
    let IpcPayload::PluginMutated { record, .. } = payload else {
        panic!("direct mutation required")
    };
    record
}

fn draft(payload: IpcPayload) -> DraftRecord {
    let IpcPayload::DraftCreated { draft, .. } = payload else {
        panic!("draft expected")
    };
    draft
}

#[test]
fn incompatible_plugins_cannot_be_submitted_or_activated() {
    let Some(platform) = PlatformTarget::current() else {
        return;
    };
    let other = match platform {
        PlatformTarget::Windows => PlatformTarget::Macos,
        PlatformTarget::Macos => PlatformTarget::Windows,
    };
    let h = host();
    let mut m = shortcut("other.platform", "other");
    m["platforms"] = json!([other]);
    let raw = m.to_string();
    parse_strict_plugin_str(&raw).unwrap();
    for draft in [false, true] {
        let error = h.manager.create_plugin(A, &raw, draft).unwrap_err();
        assert_eq!(error.code, ErrorCode::PlatformUnsupported);
    }
    assert!(h.manager.get_plugin("other.platform").is_err());
}

#[test]
fn a01_low_risk_persists_and_client_scoped_idempotency_is_checked_first() {
    let h = host();
    let m = &h.manager;
    let ctx = MutationContext {
        idempotency_key: Some("create"),
        ..A
    };
    let result = m.create_plugin(ctx, &low(), false).unwrap();
    assert_eq!(m.create_plugin(ctx, &low(), false).unwrap(), result);
    assert_eq!(
        m.create_plugin(ctx, &low(), true).unwrap_err().code,
        ErrorCode::IdempotencyConflict
    );
    assert_eq!(
        m.create_plugin(
            MutationContext {
                idempotency_key: Some("create"),
                ..B
            },
            &low(),
            false
        )
        .unwrap_err()
        .code,
        ErrorCode::RevisionConflict
    );
    let IpcPayload::PluginMutated { record, .. } = result else {
        panic!()
    };
    assert_eq!(record.origin, PluginOrigin::AiCreated);
    assert_eq!(record.active_revision, 1);
    assert_eq!(
        m.list_plugins(
            Some(PluginRuntime::Declarative),
            Some(PluginStatus::Active),
            Some("项目仓库")
        )
        .unwrap(),
        [record]
    );
    let reopened = PluginManager::new(Arc::new(Storage::open(&h.root.0).unwrap()));
    let action = reopened.execution_manifest("repo").unwrap().action.unwrap();
    assert!(
        matches!(action, ActionSpec::OpenUrl { url } if url == "https://github.com/liangmang-ai/dotools")
    );
}

#[test]
fn a03_only_live_original_draft_is_editable_and_commit_revokes_it() {
    let h = host();
    let m = &h.manager;
    let d = draft(m.create_plugin(A, &low(), true).unwrap());
    assert!(m.list_plugins(None, None, None).unwrap().is_empty());
    assert!(m.execution_manifest("repo").is_err());
    let edit = |who, revision| m.update_plugin(who, "repo", &low(), revision, Some(&d.draft_id));
    assert_eq!(edit(B, 1).unwrap_err().code, ErrorCode::PermissionDenied);
    assert_eq!(
        m.commit_draft(B, &d.draft_id, 1).unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(edit(A, 2).unwrap_err().code, ErrorCode::RevisionConflict);
    let edited = draft(edit(A, 1).unwrap());
    assert_eq!(edited.draft_revision, 2);
    assert_eq!(edited.expires_at, d.expires_at);
    assert_eq!(edit(A, 1).unwrap_err().code, ErrorCode::RevisionConflict);
    m.commit_draft(A, &d.draft_id, 2).unwrap();
    let final_draft = h.store.get_draft(&d.draft_id).unwrap().unwrap();
    assert!(final_draft.revoked_at.is_some());
    assert_eq!(final_draft.status, DraftStatus::Committed);
    assert_eq!(edit(A, 2).unwrap_err().code, ErrorCode::DraftRevoked);
    assert_eq!(
        m.commit_draft(A, &d.draft_id, 2).unwrap_err().code,
        ErrorCode::DraftRevoked
    );
    mutated(m.update_plugin(A, "repo", &low(), 1, None).unwrap());
}

#[test]
fn a03_expiry_takeover_lock_origin_or_revocation_block_draft_edits_and_commit() {
    let h = host();
    let first = draft(h.manager.create_plugin(A, &low(), true).unwrap());
    for (case, code) in [
        (0, ErrorCode::DraftExpired),
        (1, ErrorCode::DraftTakenOver),
        (2, ErrorCode::PluginLocked),
        (3, ErrorCode::PermissionDenied),
        (4, ErrorCode::DraftRevoked),
        (5, ErrorCode::DraftRevoked),
    ] {
        let mut d = first.clone();
        d.draft_id = Uuid::new_v4().to_string();
        match case {
            0 => d.expires_at = Utc::now() - Duration::seconds(1),
            1 => d.user_taken_over = true,
            2 => d.locked = true,
            3 => d.origin = PluginOrigin::UserManual,
            4 => d.revoked_at = Some(Utc::now()),
            _ => d.status = DraftStatus::Committed,
        }
        h.store.save_draft(&d).unwrap();
        assert_eq!(
            h.manager
                .update_plugin(A, "repo", &low(), 1, Some(&d.draft_id))
                .unwrap_err()
                .code,
            code
        );
        assert_eq!(
            h.manager.commit_draft(A, &d.draft_id, 1).unwrap_err().code,
            code
        );
    }
}

#[tokio::test]
async fn expired_draft_cannot_be_previewed_or_committed_by_its_author() {
    let h = host();
    let mut staged = draft(h.manager.create_plugin(A, &low(), true).unwrap());
    staged.expires_at = Utc::now() - Duration::seconds(1);
    h.store.save_draft(&staged).unwrap();
    let target = TestPluginTarget::Draft {
        draft_id: staged.draft_id.clone(),
    };
    let error = h
        .manager
        .test_plugin(A.client_id, target, None)
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::DraftExpired);
    assert_eq!(
        h.manager
            .commit_draft(A, &staged.draft_id, staged.draft_revision)
            .unwrap_err()
            .code,
        error.code
    );
    assert_eq!(
        h.manager.get_plugin("repo").unwrap_err().code,
        ErrorCode::NotFound
    );
}

#[test]
fn a03_increasing_risk_in_a_draft_does_not_publish_it() {
    let h = host();
    let m = &h.manager;
    let d = draft(m.create_plugin(A, &low(), true).unwrap());
    let edited = draft(
        m.update_plugin(A, "repo", &high(), 1, Some(&d.draft_id))
            .unwrap(),
    );
    assert_eq!(edited.draft_revision, 2);
    assert_eq!(h.store.get_draft(&d.draft_id).unwrap().unwrap(), edited);
    assert!(m.get_plugin("repo").is_err());
    let saved = h.store.get_draft(&d.draft_id).unwrap().unwrap();
    assert_eq!(saved.draft_revision, 2);
    assert_eq!(saved.status, DraftStatus::Draft);
    mutated(m.commit_draft(A, &d.draft_id, 2).unwrap());
    assert_eq!(
        h.store.get_draft(&d.draft_id).unwrap().unwrap().status,
        DraftStatus::Committed
    );
}

#[test]
fn a03_keyword_prefix_alias_and_hotkey_protection_checked_on_update() {
    let h = host();
    let mut reserved = TriggerBindings::default();
    reserved.reserve_keyword("terminal");
    reserved.reserve_hotkey("Ctrl+Option+K");
    let m = h.manager.with_bindings(reserved);
    let mut first = shortcut("repo", "dt");
    first["metadata"] = json!({"aliases":"play, game"});
    first["triggers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"hotkey","accelerator":"ctrl+shift+j"}));
    m.create_plugin(A, &first.to_string(), false).unwrap();
    for trigger in [
        json!({"type":"prefix","keywords":[" DT "]}),
        json!({"type":"keyword","keywords":["pLAY"]}),
        json!({"type":"hotkey","accelerator":"Shift+Control+J"}),
        json!({"type":"hotkey","accelerator":"alt+K+ctrl"}),
        json!({"type":"keyword","keywords":["Terminal"]}),
    ] {
        let mut other = shortcut("other", "free");
        other["triggers"][0] = trigger;
        assert_eq!(
            m.create_plugin(B, &other.to_string(), false)
                .unwrap_err()
                .code,
            ErrorCode::KeywordConflict
        );
    }
    m.create_plugin(B, &shortcut("other", "late").to_string(), false)
        .unwrap();
    assert_eq!(
        m.update_plugin(A, "repo", &shortcut("repo", "late").to_string(), 1, None)
            .unwrap_err()
            .code,
        ErrorCode::KeywordConflict
    );
    assert_eq!(m.get_plugin("repo").unwrap().active_revision, 1);
}

#[test]
fn a04_two_clients_competing_for_same_revision_cannot_overwrite() {
    let h = host();
    let m = &h.manager;
    m.create_plugin(A, &low(), false).unwrap();
    let decisions = std::thread::scope(|s| {
        let left = s.spawn(|| m.update_plugin(A, "repo", &low(), 1, None));
        let right = s.spawn(|| m.update_plugin(B, "repo", &high(), 1, None));
        [left.join().unwrap(), right.join().unwrap()]
    });
    assert_eq!(decisions.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        decisions.into_iter().find_map(Result::err).unwrap().code,
        ErrorCode::RevisionConflict
    );
    assert_eq!(m.get_plugin("repo").unwrap().active_revision, 2);
    assert_eq!(
        m.delete_plugin(A, "repo", 1).unwrap_err().code,
        ErrorCode::RevisionConflict
    );
}

#[test]
fn a04_concurrent_draft_edits_allow_exactly_one_writer() {
    let h = host();
    let d = draft(h.manager.create_plugin(A, &low(), true).unwrap());
    let edit = || {
        h.manager
            .update_plugin(A, "repo", &low(), 1, Some(&d.draft_id))
    };
    let pair = std::thread::scope(|s| {
        let left = s.spawn(edit);
        let right = s.spawn(edit);
        [left.join().unwrap(), right.join().unwrap()]
    });
    assert_eq!(pair.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        pair.into_iter().find_map(Result::err).unwrap().code,
        ErrorCode::RevisionConflict
    );
}

#[test]
fn a05_lock_applies_to_all_mutations_and_builtins_are_protected() {
    let h = host();
    let m = &h.manager;
    m.create_plugin(A, &low(), false).unwrap();
    m.manage_shortcut_internal(&m.get_plugin("repo").unwrap(), ShortcutChange::Lock(true))
        .unwrap();
    for error in [
        m.update_plugin(A, "repo", &high(), 1, None),
        m.toggle_plugin(A, "repo", false, 1),
        m.delete_plugin(A, "repo", 1),
        m.restore_plugin(A, "repo", 1, Some(1)),
    ] {
        assert_eq!(error.unwrap_err().code, ErrorCode::PluginLocked);
    }
    let manifest = parse_strict_plugin_str(&shortcut("builtin", "sys").to_string()).unwrap();
    h.store
        .activate_plugin(&ActivationPlan {
            approved_permissions: manifest.permissions.clone(),
            manifest,
            origin: PluginOrigin::Builtin,
            status: PluginStatus::Active,
            expected_revision: Some(0),
            actor_client_id: "host_ui".into(),
            idempotency_key: None,
            request_hash: None,
            audit_action: "install".into(),
            commit_draft_id: None,
            copied_from_revision: None,
        })
        .unwrap();
    assert_eq!(
        m.delete_plugin(A, "builtin", 1).unwrap_err().code,
        ErrorCode::BuiltinProtected
    );
    assert_eq!(
        m.toggle_plugin(MutationContext::new("host_ui"), "builtin", false, 1)
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );
}

#[test]
fn direct_mutations_replay_exact_results_without_reapplying() {
    let h = host();
    let m = &h.manager;
    let ctx = MutationContext {
        idempotency_key: Some("edit"),
        ..A
    };
    let first = mutated(m.create_plugin(A, &low(), false).unwrap());
    let edit = || mutated(m.update_plugin(ctx, "repo", &high(), 1, None).unwrap());
    let updated = edit();
    assert_eq!(updated.active_revision, 2);
    assert_eq!(updated.approved_permissions, [Permission::ClipboardWrite]);
    let restored = mutated(m.restore_plugin(B, "repo", 2, Some(1)).unwrap());
    assert_eq!(restored.approved_permissions, first.approved_permissions);
    assert_eq!(restored.content_hash, first.content_hash);
    assert_eq!(edit(), updated);
    assert_eq!(m.get_plugin("repo").unwrap(), restored);
    assert!(h.store.list_pending_operations(None).unwrap().is_empty());
}

#[test]
fn default_restore_skips_status_only_revisions() {
    let h = host();
    let m = &h.manager;
    let first = mutated(m.create_plugin(A, &high(), false).unwrap());
    let updated = mutated(m.update_plugin(B, "repo", &low(), 1, None).unwrap());
    mutated(m.toggle_plugin(A, "repo", false, 2).unwrap());
    mutated(m.toggle_plugin(A, "repo", true, 3).unwrap());
    let restored = mutated(m.restore_plugin(A, "repo", 4, None).unwrap());
    assert_eq!(restored.content_hash, first.content_hash);
    assert_eq!(restored.approved_permissions, first.approved_permissions);
    let explicit = mutated(m.restore_plugin(A, "repo", 5, Some(3)).unwrap());
    assert_eq!(explicit.content_hash, updated.content_hash);
}

#[test]
fn a06_toggle_delete_restore_and_rollback_rebind_permissions_monotonically() {
    let h = host();
    let m = &h.manager;
    let first = mutated(m.create_plugin(A, &high(), false).unwrap());
    let second = mutated(m.update_plugin(B, "repo", &low(), 1, None).unwrap());
    assert_ne!(first.approved_permissions, second.approved_permissions);
    let reverted = mutated(m.restore_plugin(A, "repo", 2, Some(1)).unwrap());
    assert_eq!(reverted.content_hash, first.content_hash);
    assert_eq!(reverted.approved_permissions, first.approved_permissions);
    assert_eq!(reverted.active_revision, 3);
    assert_eq!(
        mutated(m.toggle_plugin(A, "repo", false, 3).unwrap()).status,
        PluginStatus::Disabled
    );
    assert!(m.execution_manifest("repo").is_err());
    assert_eq!(
        mutated(m.toggle_plugin(A, "repo", true, 4).unwrap()).status,
        PluginStatus::Active
    );
    assert_eq!(
        mutated(m.delete_plugin(A, "repo", 5).unwrap()).status,
        PluginStatus::Deleted
    );
    assert!(m.list_plugins(None, None, None).unwrap().is_empty());
    assert_eq!(
        mutated(m.restore_plugin(A, "repo", 6, None).unwrap()).active_revision,
        7
    );
    assert!(m.execution_manifest("repo").is_ok());
    assert_eq!(
        m.restore_plugin(A, "repo", 7, Some(99)).unwrap_err().code,
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn a08_three_dry_run_targets_and_invalid_candidates_have_no_effects() {
    let h = host();
    let m = &h.manager;
    m.create_plugin(A, &low(), false).unwrap();
    let d = draft(
        m.create_plugin(A, &shortcut("unpublished", "zz").to_string(), true)
            .unwrap(),
    );
    let initial = m.list_plugins(None, None, None).unwrap();
    let simulate = |target| m.test_plugin(A.client_id, target, None);
    for target in [
        TestPluginTarget::ActivePlugin {
            plugin_id: "repo".into(),
        },
        TestPluginTarget::Draft {
            draft_id: d.draft_id.clone(),
        },
        TestPluginTarget::CandidateJson {
            manifest_json: high(),
        },
    ] {
        let result = simulate(target).await.unwrap();
        assert!(result.valid && result.dry_run);
        assert_eq!(result.step_traces.len(), 1);
        assert!(result.preview_view.is_some());
        if result.step_traces[0].action_type == "clipboard_set" {
            assert!(!result.requires_approval);
            assert_eq!(result.detected_permissions, [Permission::ClipboardWrite]);
            assert!(!format!("{result:?}").contains("private content"));
        }
    }
    let candidate = |s| TestPluginTarget::CandidateJson { manifest_json: s };
    let conflict = simulate(candidate(shortcut("other", "DT").to_string()))
        .await
        .unwrap();
    assert_eq!(conflict.keyword_conflicts, ["dt"]);
    assert!(!conflict.valid);
    let invalid = simulate(candidate(r#"{"id":"one","id":"two"}"#.into()))
        .await
        .unwrap();
    assert!(!invalid.valid && invalid.step_traces.is_empty());
    assert_eq!(invalid.issues[0].code, "duplicate_key");
    let mut bad: Value = serde_json::from_str(&high()).unwrap();
    bad["permissions"] = json!([]);
    let result = simulate(candidate(bad.to_string())).await.unwrap();
    assert!(!result.valid && !result.requires_approval);
    assert_eq!(result.detected_permissions, [Permission::ClipboardWrite]);
    assert!(
        m.test_plugin(
            B.client_id,
            TestPluginTarget::Draft {
                draft_id: d.draft_id.clone()
            },
            None
        )
        .await
        .is_err()
    );
    assert_eq!(m.list_plugins(None, None, None).unwrap(), initial);
    assert_eq!(h.store.get_draft(&d.draft_id).unwrap().unwrap(), d);
    assert!(h.store.list_pending_operations(None).unwrap().is_empty());
    assert_eq!(
        fs::read_dir(&h.store.paths().candidates_dir)
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn cannot_forge_ownership_change_plugin_id_or_install_stdio() {
    let h = host();
    let m = &h.manager;
    let mut bad = shortcut("repo", "dt");
    bad["origin"] = json!("builtin");
    assert!(m.create_plugin(A, &bad.to_string(), false).is_err());
    let mut stdio = shortcut("repo", "dt");
    stdio["runtime"] = json!("stdio");
    stdio["entry"] = json!("bin/main");
    stdio["permissions"] = json!([{"kind":"local_program"}]);
    stdio.as_object_mut().unwrap().remove("action");
    assert_eq!(
        m.create_plugin(A, &stdio.to_string(), false)
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );
    m.create_plugin(A, &low(), false).unwrap();
    assert!(
        m.update_plugin(A, "repo", &shortcut("other", "zz").to_string(), 1, None)
            .is_err()
    );
}

#[test]
fn a03_draft_never_reserves_bindings_and_checks_again_on_commit() {
    let h = host();
    let m = &h.manager;
    let d = draft(m.create_plugin(A, &low(), true).unwrap());
    m.create_plugin(B, &shortcut("already-live", "DT").to_string(), false)
        .unwrap();
    assert_eq!(
        m.commit_draft(A, &d.draft_id, 1).unwrap_err().code,
        ErrorCode::KeywordConflict
    );
    assert_eq!(h.store.get_draft(&d.draft_id).unwrap().unwrap(), d);
    assert!(m.get_plugin("repo").is_err());
}

#[test]
fn a03_native_takeover_blocks_edits_and_survives_unlock() {
    let h = host();
    let m = &h.manager;
    let d = draft(m.create_plugin(A, &low(), true).unwrap());
    let mut owned = m.take_over_draft_internal(&d.draft_id, 1, true).unwrap();
    assert!(owned.locked && owned.user_taken_over && owned.revoked_at.is_some());
    assert_eq!(
        m.update_plugin(A, "repo", &high(), 2, Some(&d.draft_id))
            .unwrap_err()
            .code,
        ErrorCode::PluginLocked
    );
    owned.locked = false;
    h.store.save_draft(&owned).unwrap();
    assert_eq!(
        m.update_plugin(A, "repo", &low(), 2, Some(&d.draft_id))
            .unwrap_err()
            .code,
        ErrorCode::DraftTakenOver
    );
    assert!(m.commit_draft(A, &d.draft_id, 2).is_err());
    assert!(m.get_plugin("repo").is_err());
}

#[test]
fn direct_creation_and_undo_bind_revision_and_permissions_without_pending_files() {
    let h = host();
    let m = &h.manager;
    let original = mutated(m.create_plugin(A, &high(), false).unwrap());
    assert_eq!(
        original.approved_permissions,
        vec![Permission::ClipboardWrite]
    );
    assert_eq!(m.take_new_shortcut_internal().unwrap(), original);
    m.disable_created_shortcut_internal("repo", 1).unwrap();
    assert_eq!(m.get_plugin("repo").unwrap().status, PluginStatus::Disabled);
    assert_eq!(
        m.disable_created_shortcut_internal("repo", 1)
            .unwrap_err()
            .code,
        ErrorCode::RevisionConflict
    );
    assert!(m.execution_manifest("repo").is_err());
    assert_eq!(
        fs::read_dir(h.store.paths().candidates_dir.clone())
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn cached_legacy_request_replays_only_the_terminal_operation() {
    let h = host();
    let ctx = MutationContext {
        idempotency_key: Some("legacy"),
        ..A
    };
    let now = Utc::now();
    let operation = OperationRecord {
        operation_id: "old".into(),
        client_id: ctx.client_id.into(),
        kind: "create_plugin".into(),
        status: OperationStatus::PendingApproval,
        steps: vec![],
        summary: None,
        result_json: None,
        error: None,
        created_at: now,
        updated_at: now,
    };
    let approval = ApprovalRecord {
        operation_id: operation.operation_id.clone(),
        plugin_id: "repo".into(),
        client_id: ctx.client_id.into(),
        action: ApprovalAction::CreatePlugin,
        action_summary: "legacy".into(),
        base_revision: None,
        target_revision: 1,
        candidate_snapshot_path: None,
        content_hash: "stale".into(),
        requested_permissions: vec![],
        diff_summary: String::new(),
        status: ApprovalStatus::Pending,
        expires_at: now + Duration::minutes(10),
        created_at: now,
        decided_at: None,
    };
    h.store.upsert_operation(&operation).unwrap();
    let request = serde_json::to_vec(&("create_plugin", high(), false)).unwrap();
    let response = IpcPayload::ApprovalPending {
        operation,
        approval,
        warnings: vec![],
    };
    h.store
        .save_idempotency(
            ctx.client_id,
            "legacy",
            &sha256_hex(&request),
            &serde_json::to_string(&response).unwrap(),
        )
        .unwrap();
    let retry = || h.manager.create_plugin(ctx, &high(), false);
    assert_eq!(retry().unwrap_err().code, ErrorCode::OperationCancelled);
    h.store.recover_interrupted_operations().unwrap();
    let IpcPayload::Operation { operation } = retry().unwrap() else {
        panic!("unexpected retry result")
    };
    assert_eq!(operation.status, OperationStatus::Cancelled);
    assert!(h.manager.get_plugin("repo").is_err());
}
