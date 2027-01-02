use super::*;
use dotools_platform::DiscoveredApp;

fn app(name: &str) -> DiscoveredApp {
    DiscoveredApp {
        app_id: format!("app:{name}"),
        name: name.into(),
        localized_name: None,
        path: format!("/apps/{name}.app"),
        icon: None,
    }
}

#[tokio::test]
async fn initials_warn_in_previews_and_drafts_without_changing_ranking() {
    for (name, key) in [
        ("地图", "dt"),
        ("股市", "gs"),
        ("微信", "wx"),
        ("重庆", "cq"),
        ("重庆", "zq"),
    ] {
        let h = host();
        let m = &h.manager;
        let application = app(name);
        m.app_catalog()
            .replace(std::slice::from_ref(&application))
            .unwrap();
        let raw = shortcut("repo", key).to_string();
        let check = |warnings: &[String]| {
            assert!(
                warnings
                    .iter()
                    .any(|w| w.contains(name) && w.contains("/triggers/0/keywords/0")),
                "{warnings:?}"
            );
        };
        let candidate = m
            .test_plugin(
                A.client_id,
                TestPluginTarget::CandidateJson {
                    manifest_json: raw.clone(),
                },
                None,
            )
            .await
            .unwrap();
        assert!(
            candidate.valid && candidate.keyword_conflicts.is_empty(),
            "{candidate:?}"
        );
        check(&candidate.warnings);
        let IpcPayload::DraftCreated { draft, warnings } = m.create_plugin(A, &raw, true).unwrap()
        else {
            panic!()
        };
        check(&warnings);
        let preview = m
            .test_plugin(
                A.client_id,
                TestPluginTarget::Draft {
                    draft_id: draft.draft_id.clone(),
                },
                None,
            )
            .await
            .unwrap();
        assert!(preview.valid);
        check(&preview.warnings);
        let IpcPayload::PluginMutated { warnings, .. } =
            m.commit_draft(A, &draft.draft_id, 1).unwrap()
        else {
            panic!()
        };
        check(&warnings);
        let mut index = dotools_search::SearchIndex::default();
        index.index_app(&application);
        index.index_plugin_with_origin(
            &m.execution_manifest("repo").unwrap(),
            PluginOrigin::AiCreated,
        );
        let hits = index.search(key, 2);
        assert_eq!(hits[0].kind, ItemKind::Application);
        assert_eq!(hits[1].kind, ItemKind::Shortcut);
    }
}

#[test]
fn a_name_or_full_pinyin_still_blocks_even_after_an_initials_match() {
    let h = host();
    let m = &h.manager;
    m.app_catalog()
        .replace(&[app("地图"), app("微信")])
        .unwrap();
    let mut candidate = shortcut("repo", "dt");
    for key in ["地图", "ｄｉｔｕ", "Weixin"] {
        candidate["metadata"] = json!({"aliases":key});
        let err = m
            .create_plugin(A, &candidate.to_string(), false)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::KeywordConflict);
        assert!(err.message.contains("/metadata/aliases"), "{err:?}");
    }
    for apps in [[app("地图"), app("DT")], [app("DT"), app("地图")]] {
        m.app_catalog().replace(&apps).unwrap();
        let err = m.create_plugin(A, &low(), false).unwrap_err();
        assert!(err.message.contains("application DT"), "{err:?}");
    }
}

#[test]
fn direct_creation_and_replay_warn_about_initials() {
    let h = host();
    let m = &h.manager;
    m.app_catalog().replace(&[app("地图")]).unwrap();
    let ctx = MutationContext {
        idempotency_key: Some("create"),
        ..A
    };
    for _ in 0..2 {
        let IpcPayload::PluginMutated {
            record, warnings, ..
        } = m.create_plugin(ctx, &low(), false).unwrap()
        else {
            panic!()
        };
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("地图") && w.contains("initials"))
        );
        assert_eq!(record.active_revision, 1);
    }
}

#[test]
fn editing_and_restoring_recheck_only_new_app_bindings_in_both_editors() {
    let h = host();
    let m = &h.manager;
    let mut original = shortcut("repo", "ditu");
    m.create_plugin(A, &original.to_string(), false).unwrap();
    m.app_catalog()
        .replace(&[app("地图"), app("微信")])
        .unwrap();
    original["action"]["url"] = json!("https://example.org/one");
    let edited = mutated(
        m.update_plugin(A, "repo", &original.to_string(), 1, None)
            .unwrap(),
    );
    original["action"]["url"] = json!("https://example.org/two");
    let edit = |value: &Value| {
        ShortcutChange::Edit(Box::new(
            parse_strict_plugin_str(&value.to_string()).unwrap(),
        ))
    };
    let current = m
        .manage_shortcut_internal(&edited, edit(&original))
        .unwrap();
    let mut extra = original.clone();
    extra["triggers"][0]["keywords"] = json!(["new", "ditu", "weixin"]);
    let err = m
        .update_plugin(A, "repo", &extra.to_string(), 3, None)
        .unwrap_err();
    assert!(err.message.contains("/triggers/0/keywords/2"), "{err:?}");
    assert!(m.manage_shortcut_internal(&current, edit(&extra)).is_err());
    let deleted = mutated(m.delete_plugin(A, "repo", 3).unwrap());
    let restore = || ShortcutChange::Restore {
        revision: 3,
        content_hash: current.content_hash.clone(),
    };
    let restored = m.manage_shortcut_internal(&deleted, restore()).unwrap();
    assert_eq!(restored.status, PluginStatus::Disabled);
    m.delete_plugin(A, "repo", 5).unwrap();
    m.restore_plugin(A, "repo", 6, None).unwrap();
    let renamed = mutated(m.update_plugin(A, "repo", &low(), 7, None).unwrap());
    assert!(m.manage_shortcut_internal(&renamed, restore()).is_err());
    assert_eq!(
        m.restore_plugin(A, "repo", 8, Some(3)).unwrap_err().code,
        ErrorCode::KeywordConflict
    );
}
