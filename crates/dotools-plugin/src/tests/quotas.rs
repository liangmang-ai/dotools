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
    assert_eq!(restored.status, PluginStatus::Disabled);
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
