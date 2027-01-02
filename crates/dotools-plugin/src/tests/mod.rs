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
fn pending(payload: IpcPayload) -> ApprovalRecord {
    let IpcPayload::ApprovalPending {
        operation,
        approval,
        ..
    } = payload
    else {
        panic!("approval required")
    };
    assert_eq!(operation.status, OperationStatus::PendingApproval);
    assert_eq!(operation.operation_id, approval.operation_id);
    assert_eq!(operation.client_id, approval.client_id);
    assert_eq!(approval.status, ApprovalStatus::Pending);
    assert_eq!(
        approval.target_revision,
        approval.base_revision.unwrap_or(0) + 1
    );
    assert!(approval.expires_at > Utc::now());
    approval
}
fn mutated(payload: IpcPayload) -> PluginRecord {
    let IpcPayload::PluginMutated { record, .. } = payload else {
        panic!("direct mutation required")
    };
    record
}

fn approved(manager: &PluginManager, payload: IpcPayload) -> PluginRecord {
    let a = pending(payload);
    let op = manager
        .decide_approval_internal(&a.operation_id, true)
        .unwrap();
    assert_eq!(op.status, OperationStatus::Succeeded);
    let r = manager.get_plugin(&a.plugin_id).unwrap();
    assert_eq!(r.active_revision, a.target_revision);
    assert_eq!(r.approved_permissions, a.requested_permissions);
    r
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
fn a03_only_live_original_low_risk_draft_is_editable_and_commit_revokes_it() {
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
    pending(m.update_plugin(A, "repo", &low(), 1, None).unwrap());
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

#[test]
fn a03_approving_a_risk_increase_in_a_draft_does_not_publish_it() {
    let h = host();
    let m = &h.manager;
    let d = draft(m.create_plugin(A, &low(), true).unwrap());
    let approval = pending(
        m.update_plugin(A, "repo", &high(), 1, Some(&d.draft_id))
            .unwrap(),
    );
    assert_eq!(h.store.get_draft(&d.draft_id).unwrap().unwrap(), d);
    m.decide_approval_internal(&approval.operation_id, true)
        .unwrap();
    assert!(m.get_plugin("repo").is_err());
    let saved = h.store.get_draft(&d.draft_id).unwrap().unwrap();
    assert_eq!(saved.draft_revision, 2);
    assert_eq!(saved.status, DraftStatus::Draft);
    approved(m, m.commit_draft(A, &d.draft_id, 2).unwrap());
    assert_eq!(
        h.store.get_draft(&d.draft_id).unwrap().unwrap().status,
        DraftStatus::Committed
    );
}

#[test]
fn a03_keyword_prefix_alias_and_hotkey_protection_rechecked_on_approval() {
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
    let approval = pending(
        m.update_plugin(A, "repo", &shortcut("repo", "late").to_string(), 1, None)
            .unwrap(),
    );
    m.create_plugin(B, &shortcut("other", "late").to_string(), false)
        .unwrap();
    assert_eq!(
        m.decide_approval_internal(&approval.operation_id, true)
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
    let a = pending(m.update_plugin(A, "repo", &low(), 1, None).unwrap());
    let b = pending(m.update_plugin(B, "repo", &high(), 1, None).unwrap());
    let decisions = std::thread::scope(|s| {
        let left = s.spawn(|| m.decide_approval_internal(&a.operation_id, true));
        let right = s.spawn(|| m.decide_approval_internal(&b.operation_id, true));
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
fn a05_rejection_preserves_exact_version_and_grants_and_is_terminal() {
    let h = host();
    let m = &h.manager;
    m.create_plugin(A, &low(), false).unwrap();
    let before = m.get_plugin("repo").unwrap();
    let ctx = MutationContext {
        idempotency_key: Some("u1"),
        ..B
    };
    let payload = m.update_plugin(ctx, "repo", &high(), 1, None).unwrap();
    assert_eq!(
        m.update_plugin(ctx, "repo", &high(), 1, None).unwrap(),
        payload
    );
    let a = pending(payload);
    assert_eq!(a.requested_permissions, [Permission::ClipboardWrite]);
    assert_eq!(a.client_id, B.client_id);
    assert_eq!(m.get_plugin("repo").unwrap(), before);
    let result = m.decide_approval_internal(&a.operation_id, false).unwrap();
    assert_eq!(result.status, OperationStatus::Rejected);
    assert_eq!(m.get_plugin("repo").unwrap(), before);
    assert!(m.decide_approval_internal(&a.operation_id, true).is_err());
    assert!(h.store.list_pending_approvals().unwrap().is_empty());
    assert!(
        !h.store
            .data_paths()
            .candidate_file(&a.operation_id)
            .exists()
    );
}

#[test]
fn a05_rejects_tampering_expiration_and_cancelled_operations() {
    let h = host();
    let m = &h.manager;
    let a = pending(m.create_plugin(A, &high(), false).unwrap());
    let mut op = h.store.get_operation(&a.operation_id).unwrap().unwrap();
    let mut expired = a.clone();
    expired.expires_at = Utc::now() - Duration::seconds(1);
    expired.operation_id = Uuid::new_v4().to_string();
    let mut expired_op = op.clone();
    expired_op.operation_id.clone_from(&expired.operation_id);
    h.store
        .save_approval_and_operation(&expired, &expired_op)
        .unwrap();
    assert_eq!(
        m.decide_approval_internal(&expired.operation_id, true)
            .unwrap()
            .status,
        OperationStatus::Expired
    );
    let path = h.store.data_paths().candidate_file(&a.operation_id);
    let original = fs::read(&path).unwrap();
    fs::write(&path, low()).unwrap();
    assert!(m.decide_approval_internal(&a.operation_id, true).is_err());
    fs::write(path, original).unwrap();
    op.status = OperationStatus::Cancelled;
    h.store.upsert_operation(&op).unwrap();
    assert!(m.decide_approval_internal(&a.operation_id, true).is_err());
    assert!(m.get_plugin("repo").is_err());
}

#[test]
fn a05_lock_applies_during_approval_and_builtins_are_protected() {
    let h = host();
    let m = &h.manager;
    m.create_plugin(A, &low(), false).unwrap();
    let a = pending(m.update_plugin(B, "repo", &high(), 1, None).unwrap());
    m.manage_shortcut_internal(&m.get_plugin("repo").unwrap(), ShortcutChange::Lock(true))
        .unwrap();
    assert_eq!(
        m.decide_approval_internal(&a.operation_id, true)
            .unwrap_err()
            .code,
        ErrorCode::PluginLocked
    );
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
            operation_id: None,
            audit_action: "install".into(),
            commit_draft_id: None,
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
fn idempotent_approval_replays_return_current_terminal_operation() {
    for accept in [false, true] {
        let h = host();
        let m = &h.manager;
        let ctx = MutationContext {
            idempotency_key: Some("approval"),
            ..A
        };
        let request = || m.create_plugin(ctx, &high(), false).unwrap();
        let approval = pending(request());
        assert_eq!(pending(request()).operation_id, approval.operation_id);
        let decided = m
            .decide_approval_internal(&approval.operation_id, accept)
            .unwrap();
        let IpcPayload::Operation { operation } = request() else {
            panic!("stale approval")
        };
        assert_eq!(operation.status, decided.status);
        assert_eq!(operation.operation_id, decided.operation_id);
        assert!(h.store.list_pending_approvals().unwrap().is_empty());
    }
}

#[test]
fn default_restore_skips_status_only_revisions() {
    let h = host();
    let m = &h.manager;
    let first = approved(m, m.create_plugin(A, &high(), false).unwrap());
    let updated = approved(m, m.update_plugin(B, "repo", &low(), 1, None).unwrap());
    mutated(m.toggle_plugin(A, "repo", false, 2).unwrap());
    approved(m, m.toggle_plugin(A, "repo", true, 3).unwrap());
    let restored = approved(m, m.restore_plugin(A, "repo", 4, None).unwrap());
    assert_eq!(restored.content_hash, first.content_hash);
    assert_eq!(restored.approved_permissions, first.approved_permissions);
    let explicit = approved(m, m.restore_plugin(A, "repo", 5, Some(3)).unwrap());
    assert_eq!(explicit.content_hash, updated.content_hash);
}

#[test]
fn a06_toggle_delete_restore_and_rollback_rebind_permissions_monotonically() {
    let h = host();
    let m = &h.manager;
    let first = approved(m, m.create_plugin(A, &high(), false).unwrap());
    let second = approved(m, m.update_plugin(B, "repo", &low(), 1, None).unwrap());
    assert_ne!(first.approved_permissions, second.approved_permissions);
    let reverted = approved(m, m.restore_plugin(A, "repo", 2, Some(1)).unwrap());
    assert_eq!(reverted.content_hash, first.content_hash);
    assert_eq!(reverted.approved_permissions, first.approved_permissions);
    assert_eq!(reverted.active_revision, 3);
    assert_eq!(
        mutated(m.toggle_plugin(A, "repo", false, 3).unwrap()).status,
        PluginStatus::Disabled
    );
    assert!(m.execution_manifest("repo").is_err());
    assert_eq!(
        approved(m, m.toggle_plugin(A, "repo", true, 4).unwrap()).status,
        PluginStatus::Active
    );
    assert_eq!(
        mutated(m.delete_plugin(A, "repo", 5).unwrap()).status,
        PluginStatus::Deleted
    );
    assert!(m.list_plugins(None, None, None).unwrap().is_empty());
    assert_eq!(
        approved(m, m.restore_plugin(A, "repo", 6, None).unwrap()).active_revision,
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
            assert!(result.requires_approval);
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
    assert!(!result.valid && result.requires_approval);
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
fn native_preview_and_interrupted_approval_recovery_do_not_apply_twice() {
    let h = host();
    let m = &h.manager;
    m.create_plugin(A, &low(), false).unwrap();
    let a = pending(m.update_plugin(B, "repo", &high(), 1, None).unwrap());
    let preview = m.approval_preview_internal(&a.operation_id).unwrap();
    assert_eq!(
        preview.before.unwrap(),
        parse_strict_plugin_str(&low()).unwrap()
    );
    assert_eq!(preview.target_status, Some(PluginStatus::Active));
    assert_eq!(preview.candidate, parse_strict_plugin_str(&high()).unwrap());
    // Reproduce a stop between Storage's activation and the approval status write.
    h.store
        .activate_plugin(&ActivationPlan {
            manifest: preview.candidate,
            origin: PluginOrigin::AiCreated,
            status: PluginStatus::Active,
            approved_permissions: a.requested_permissions.clone(),
            expected_revision: a.base_revision,
            actor_client_id: a.client_id.clone(),
            idempotency_key: None,
            request_hash: None,
            operation_id: Some(a.operation_id.clone()),
            audit_action: "update_plugin".into(),
            commit_draft_id: None,
        })
        .unwrap();
    let reopened = PluginManager::new(h.store.clone());
    // Atomic single-transaction activation now closes the approval inside `activate_plugin`,
    // so reconciliation must safely remain idempotent (0 or 1) without ever applying twice.
    assert!(reopened.reconcile_approvals_internal().unwrap() <= 1);
    assert_eq!(reopened.reconcile_approvals_internal().unwrap(), 0);
    assert_eq!(reopened.get_plugin("repo").unwrap().active_revision, 2);
    assert_eq!(
        h.store
            .get_approval(&a.operation_id)
            .unwrap()
            .unwrap()
            .status,
        ApprovalStatus::Approved
    );
    assert!(
        reopened
            .decide_approval_internal(&a.operation_id, true)
            .is_err()
    );
    assert!(
        !h.store
            .data_paths()
            .candidate_file(&a.operation_id)
            .exists()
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
fn a03_native_takeover_invalidates_pending_edits_and_survives_unlock() {
    let h = host();
    let m = &h.manager;
    let d = draft(m.create_plugin(A, &low(), true).unwrap());
    let edit = pending(
        m.update_plugin(A, "repo", &high(), 1, Some(&d.draft_id))
            .unwrap(),
    );
    let mut owned = m.take_over_draft_internal(&d.draft_id, 1, true).unwrap();
    assert!(owned.locked && owned.user_taken_over && owned.revoked_at.is_some());
    assert_eq!(
        m.decide_approval_internal(&edit.operation_id, true)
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
