use super::*;

#[test]
fn manifest_limits_cover_combined_triggers_aliases_and_unicode() {
    let mut value = shortcut("repo", "dt");
    value["triggers"][0]["keywords"] =
        json!((0..12000).map(|i| format!("k{i}")).collect::<Vec<_>>());
    assert!(parse_strict_plugin_str(&value.to_string()).is_err());
    value["triggers"][0]["keywords"] = json!(vec!["x"; 15]);
    value["triggers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"prefix", "keywords":["站".repeat(64)]}));
    assert!(parse_strict_plugin_str(&value.to_string()).is_ok());
    value["metadata"] = json!({"aliases":"one,two"});
    assert!(parse_strict_plugin_str(&value.to_string()).is_err());
    value["metadata"] = json!({});
    value["triggers"][1]["keywords"][0] = json!("站".repeat(65));
    assert!(parse_strict_plugin_str(&value.to_string()).is_err());
}

#[tokio::test]
async fn ai_quota_survives_client_changes_and_matches_dry_runs() {
    let h = host();
    let m = &h.manager;
    for i in 0..32 {
        let name = format!("app{i}");
        m.create_plugin(
            if i % 2 == 0 { A } else { B },
            &shortcut(&name, &name).to_string(),
            false,
        )
        .unwrap();
    }
    let staged = draft(m.create_plugin(A, &low(), true).unwrap());
    let preview = |target| m.test_plugin(A.client_id, target, None);
    for target in [
        TestPluginTarget::CandidateJson {
            manifest_json: low(),
        },
        TestPluginTarget::Draft {
            draft_id: staged.draft_id.clone(),
        },
    ] {
        let result = preview(target).await.unwrap();
        assert!(!result.valid && !result.requires_approval);
        assert!(result.issues.iter().any(|i| i.code == "QuotaExceeded"));
    }
    assert!(
        m.create_plugin(A, &low(), false)
            .unwrap_err()
            .recovery_hint()
            .contains("unused AI")
    );
    assert!(
        preview(TestPluginTarget::CandidateJson {
            manifest_json: shortcut("app0", "app0").to_string(),
        })
        .await
        .unwrap()
        .valid
    );
    mutated(m.toggle_plugin(A, "app1", false, 1).unwrap());
    assert_eq!(
        m.commit_draft(A, &staged.draft_id, 1).unwrap_err().code,
        ErrorCode::QuotaExceeded
    );
    assert_eq!(
        m.create_plugin(A, &low(), false).unwrap_err().code,
        ErrorCode::QuotaExceeded
    );
    assert_eq!(
        m.create_plugin(A, &high(), false).unwrap_err().code,
        ErrorCode::QuotaExceeded
    );
    mutated(m.delete_plugin(A, "app0", 1).unwrap());
    mutated(
        m.create_plugin(A, &shortcut("another", "another").to_string(), false)
            .unwrap(),
    );
    assert_eq!(
        m.restore_plugin(B, "app0", 2, None).unwrap_err().code,
        ErrorCode::QuotaExceeded
    );
    assert_eq!(
        m.create_plugin(B, &low(), false).unwrap_err().code,
        ErrorCode::QuotaExceeded
    );
    let deleted = m.get_plugin("app0").unwrap();
    let restore = || {
        m.manage_shortcut_internal(
            &deleted,
            ShortcutChange::Restore {
                revision: 1,
                content_hash: m
                    .shortcut_revision_internal("app0", 1)
                    .unwrap()
                    .content_hash,
            },
        )
    };
    assert_eq!(restore().unwrap_err().code, ErrorCode::QuotaExceeded);
    assert_eq!(m.get_plugin("app0").unwrap(), deleted);
    mutated(m.delete_plugin(B, "app1", 2).unwrap());
    let restored = restore().unwrap();
    assert_eq!(restored.status, PluginStatus::Active);
    mutated(
        m.delete_plugin(B, "app0", restored.active_revision)
            .unwrap(),
    );
    assert!(
        preview(TestPluginTarget::Draft {
            draft_id: staged.draft_id.clone()
        })
        .await
        .unwrap()
        .valid
    );
    mutated(m.commit_draft(A, &staged.draft_id, 1).unwrap());
}

#[test]
fn rollback_of_disabled_edits_and_deletions_never_enables_the_item() {
    let h = host();
    let m = &h.manager;
    m.create_plugin(A, &low(), false).unwrap();
    m.toggle_plugin(A, "repo", false, 1).unwrap();
    m.update_plugin(A, "repo", &high(), 2, None).unwrap();
    let old = mutated(m.restore_plugin(A, "repo", 3, Some(2)).unwrap());
    assert_eq!(old.status, PluginStatus::Disabled);
    m.delete_plugin(A, "repo", 4).unwrap();
    let recovered = mutated(m.restore_plugin(A, "repo", 5, None).unwrap());
    assert_eq!(recovered.status, PluginStatus::Disabled);
}
#[test]
fn deletion_can_be_undone_in_an_existing_over_limit_profile() {
    let h = host();
    let m = &h.manager;
    for i in 0..50 {
        let id = format!("item{i}");
        let manifest = parse_strict_plugin_str(&shortcut(&id, &id).to_string()).unwrap();
        h.store
            .activate_plugin(&ActivationPlan {
                approved_permissions: manifest.permissions.clone(),
                manifest,
                expected_revision: Some(0),
                origin: PluginOrigin::AiCreated,
                status: PluginStatus::Active,
                actor_client_id: A.client_id.into(),
                audit_action: "create_plugin".into(),
                commit_draft_id: None,
                copied_from_revision: None,
                idempotency_key: None,
                request_hash: None,
            })
            .unwrap();
    }
    m.delete_plugin(A, "item0", 1).unwrap();
    m.restore_plugin(A, "item0", 2, Some(1)).unwrap();
    let deleted = mutated(m.delete_plugin(A, "item0", 3).unwrap());
    m.manage_shortcut_internal(
        &deleted,
        ShortcutChange::Restore {
            revision: 3,
            content_hash: deleted.content_hash.clone(),
        },
    )
    .unwrap();
    assert_eq!(
        m.create_plugin(A, &low(), false).unwrap_err().code,
        ErrorCode::QuotaExceeded
    );
}
