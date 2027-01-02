use super::*;
use dotools_plugin::MutationContext;
use serde_json::{Value, json};

fn shortcut() -> Value {
    json!({
        "schema_version":1,"api_version":1,"id":"tools-url","name":"Open website",
        "kind":"shortcut","runtime":"declarative","version":"1",
        "permissions":[{"kind":"open_url","schemes":["https"]}],
        "action":{"type":"open_url","url":"https://example.org/"},
        "triggers":[{"type":"keyword","keywords":["webex"]}]
    })
}

#[test]
fn ai_bindings_cannot_impersonate_installed_apps() {
    let (service, _, _) = make_service(false);
    service
        .index_discovered_apps(&[dotools_platform::DiscoveredApp {
            app_id: "notes".into(),
            name: "Notes".into(),
            path: "/private/Notes.app".into(),
            localized_name: Some("备忘录".into()),
            icon: None,
        }])
        .unwrap();
    for (patch, field) in [
        (json!({"name":" nOtes "}), "/name"),
        (
            json!({"triggers":[{"type":"keyword","keywords":["备忘录"]}]}),
            "/triggers/0/keywords/0",
        ),
        (
            json!({"metadata":{"aliases":"stuff, NOTES"}}),
            "/metadata/aliases",
        ),
    ] {
        let mut candidate = shortcut();
        candidate
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let error = service
            .plugins
            .create_plugin(MutationContext::new("agent"), &candidate.to_string(), false)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::KeywordConflict);
        assert!(
            error.message.contains(field) && error.message.contains("Notes"),
            "{error:?}"
        );
    }
}

#[test]
fn rejects_credentials_in_url_and_template() {
    for action in [
        json!({"type":"open_url","url":"https://notes:pass@example.org/"}),
        json!({"type":"search_template","url_template":"https://notes@example.org/?q={query}"}),
    ] {
        let mut candidate = shortcut();
        candidate["action"] = action;
        assert!(dotools_protocol::parse_strict_plugin_str(&candidate.to_string()).is_err());
    }
}

#[tokio::test]
async fn url_run_dispatches_immediately_and_rechecks_revision_and_write_guard() {
    let (service, desktop, _) = make_service(false);
    service
        .plugins
        .create_plugin(
            MutationContext::new("agent"),
            &shortcut().to_string(),
            false,
        )
        .unwrap();
    let meta = RequestMeta {
        request_id: "test".into(),
        idempotency_key: None,
        timeout_ms: None,
    };
    let cmd = IpcCommand::RunPlugin {
        plugin_id: "tools-url".into(),
        input: None,
    };
    let run = |client| service.dispatch_ipc_command(client, &meta, cmd.clone());
    assert!(matches!(
        run("agent").await.unwrap(),
        IpcPayload::RunResult { .. }
    ));
    assert_eq!(
        *desktop.opened_urls.lock().unwrap(),
        ["https://example.org/"]
    );
    let mut updated = shortcut();
    updated["action"]["url"] = json!("https://example.org/updated");
    let IpcPayload::PluginMutated { record, .. } = service
        .plugins
        .update_plugin(
            MutationContext::new("agent"),
            "tools-url",
            &updated.to_string(),
            1,
            None,
        )
        .unwrap()
    else {
        panic!("expected update")
    };
    assert_eq!(record.active_revision, 2);
    assert!(matches!(
        run("another").await.unwrap(),
        IpcPayload::RunResult { .. }
    ));
    service.set_mcp_read_only_ui(true).unwrap();
    assert_eq!(
        run("agent").await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        *desktop.opened_urls.lock().unwrap(),
        ["https://example.org/", "https://example.org/updated"]
    );
}

#[tokio::test]
async fn url_reenable_does_not_require_a_live_creator_or_new_consent() {
    let (service, desktop, _) = make_service(false);
    let creator = MutationContext::new("original-proxy");
    let reconnected = MutationContext::new("new-proxy");
    service
        .plugins
        .create_plugin(creator, &shortcut().to_string(), false)
        .unwrap();
    service
        .plugins
        .toggle_plugin(creator, "tools-url", false, 1)
        .unwrap();
    service
        .plugins
        .toggle_plugin(reconnected, "tools-url", true, 2)
        .unwrap();
    let result = service
        .dispatch_ipc_command(
            reconnected.client_id,
            &RequestMeta {
                request_id: "reconnected".into(),
                idempotency_key: None,
                timeout_ms: None,
            },
            IpcCommand::RunPlugin {
                plugin_id: "tools-url".into(),
                input: None,
            },
        )
        .await
        .unwrap();
    assert!(matches!(result, IpcPayload::RunResult { .. }));
    assert_eq!(
        *desktop.opened_urls.lock().unwrap(),
        ["https://example.org/"]
    );
}

#[tokio::test]
async fn later_app_discovery_keeps_ai_shortcuts_visible_below_the_app_and_manageable() {
    let (service, _, _) = make_service(false);
    service
        .plugins
        .create_plugin(
            MutationContext::new("agent"),
            &shortcut().to_string(),
            false,
        )
        .unwrap();
    service.refresh_index_from_storage().unwrap();
    assert!(!service.search_local("webex", 10).unwrap().is_empty());
    service
        .index_discovered_apps(&[dotools_platform::DiscoveredApp {
            app_id: "web".into(),
            name: "Open website".into(),
            path: "/private/web.app".into(),
            localized_name: None,
            icon: None,
        }])
        .unwrap();
    let results = service.search_local("Open website", 10).unwrap();
    assert_eq!(results[0].kind, dotools_protocol::ItemKind::Application);
    assert_eq!(results[1].kind, dotools_protocol::ItemKind::Shortcut);
    assert!(results[1].subtitle.as_deref().unwrap().contains("AI"));
    assert!(!service.search_local("webex", 10).unwrap().is_empty());
    service
        .run_plugin_by_id("host_ui", "tools-url", "")
        .await
        .unwrap();
    let ctx = MutationContext::new("agent");
    let m = &service.plugins;
    let preview = |target| m.test_plugin("agent", target, None);
    let stored = preview(dotools_protocol::TestPluginTarget::ActivePlugin {
        plugin_id: "tools-url".to_owned(),
    })
    .await
    .unwrap();
    assert!(stored.valid, "{:?}", stored.issues);
    assert!(stored.warnings.iter().any(|w| w.contains("Open website")));
    let proposal = preview(dotools_protocol::TestPluginTarget::CandidateJson {
        manifest_json: shortcut().to_string(),
    })
    .await
    .unwrap();
    assert!(proposal.valid && proposal.keyword_conflicts.is_empty());
    assert!(proposal.warnings.iter().any(|w| w.contains("Open website")));
    let mut replacement = shortcut();
    replacement["id"] = json!("brand-new");
    replacement["triggers"][0]["keywords"] = json!(["another"]);
    let proposal = preview(dotools_protocol::TestPluginTarget::CandidateJson {
        manifest_json: replacement.to_string(),
    })
    .await
    .unwrap();
    assert!(!proposal.valid && proposal.keyword_conflicts[0].contains("/name"));
    m.toggle_plugin(ctx, "tools-url", false, 1).unwrap();
    m.toggle_plugin(ctx, "tools-url", true, 2).unwrap();
    let rec = m.get_plugin("tools-url").unwrap();
    let rec = m
        .manage_shortcut_internal(&rec, dotools_plugin::ShortcutChange::Toggle(false))
        .unwrap();
    m.manage_shortcut_internal(&rec, dotools_plugin::ShortcutChange::Toggle(true))
        .unwrap();
    let mut renamed = shortcut();
    renamed["name"] = json!("Quick website");
    m.update_plugin(ctx, "tools-url", &renamed.to_string(), 5, None)
        .unwrap();
}

#[test]
fn app_bindings_prevent_width_accent_and_pinyin_impersonation() {
    let (service, _, _) = make_service(false);
    let mut legacy = shortcut();
    legacy["triggers"][0]["keywords"] = json!(["weixin", "wx", "ＷｅＣｈａｔ", "cafe"]);
    let client = MutationContext::new("agent");
    service
        .plugins
        .create_plugin(client, &legacy.to_string(), false)
        .unwrap();
    service
        .index_discovered_apps(&[
            dotools_platform::DiscoveredApp {
                app_id: "wechat".into(),
                name: "WeChat".into(),
                path: "/Applications/WeChat.app".into(),
                localized_name: Some("微信".into()),
                icon: None,
            },
            dotools_platform::DiscoveredApp {
                app_id: "cafe".into(),
                name: "Café".into(),
                path: "/Applications/Cafe.app".into(),
                localized_name: None,
                icon: None,
            },
        ])
        .unwrap();
    for key in ["weixin", "wx", "ＷｅＣｈａｔ", "cafe"] {
        let results = service.search_local(key, 2).unwrap();
        assert_eq!(
            results[0].kind,
            dotools_protocol::ItemKind::Application,
            "{key}"
        );
        assert_eq!(
            results[1].kind,
            dotools_protocol::ItemKind::Shortcut,
            "{key}"
        );
        if key == "wx" {
            // Initials no longer reserve a name, but retain application priority.
            continue;
        }
        // Moving an existing keyword into the name is still a new binding.
        let mut candidate = shortcut();
        candidate["name"] = json!(key);
        let err = service
            .plugins
            .update_plugin(client, "tools-url", &candidate.to_string(), 1, None)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::KeywordConflict);
        assert!(err.message.contains("/name"), "{err:?}");
    }
    // Once removed, these bindings cannot be added back as new keywords.
    service
        .plugins
        .update_plugin(client, "tools-url", &shortcut().to_string(), 1, None)
        .unwrap();
    for key in ["weixin", "ＷｅＣｈａｔ", "cafe"] {
        let mut candidate = shortcut();
        candidate["triggers"][0]["keywords"] = json!([key]);
        let err = service
            .plugins
            .update_plugin(client, "tools-url", &candidate.to_string(), 2, None)
            .unwrap_err();
        assert!(err.message.contains("/triggers/0/keywords/0"), "{err:?}");
    }
}

#[tokio::test]
async fn template_destination_is_bound_to_the_execution_snapshot_and_private_to_the_ui() {
    let (service, desktop, _) = make_service(false);
    let mut manifest = shortcut();
    manifest["action"] =
        json!({"type":"search_template","url_template":"https://old.example/?q={query}"});
    manifest["triggers"] = json!([{"type":"prefix","keywords":["webex"]}]);
    let record = service
        .create_local_shortcut_ui(&manifest.to_string())
        .unwrap();
    let query = "webex private text";
    let old = service.search_local(query, 1).unwrap().remove(0);
    let mut changed = service.current_manifest_ui(&record).unwrap();
    changed.action = Some(dotools_protocol::ActionSpec::SearchTemplate {
        url_template: "https://new.example/search?token=secret&q={query}".into(),
        encode_query: Some(true),
    });
    service
        .manage_shortcut_ui(&record, crate::ShortcutChange::Edit(Box::new(changed)))
        .unwrap();
    assert_eq!(
        service
            .activate_ui_item(&old, query, false)
            .await
            .unwrap_err()
            .code,
        ErrorCode::RevisionConflict
    );
    assert!(desktop.opened_urls.lock().unwrap().is_empty());
    let fresh = service.search_local(query, 1).unwrap().remove(0);
    assert_eq!(fresh.launch_preview.as_deref(), Some("https://new.example"));
    service
        .activate_ui_item(&fresh, query, false)
        .await
        .unwrap();
    assert_eq!(
        *desktop.opened_urls.lock().unwrap(),
        ["https://new.example/search?token=secret&q=private%20text"]
    );

    let mut payload = IpcPayload::SearchResults { items: vec![fresh] };
    assert!(
        !serde_json::to_string(&payload)
            .unwrap()
            .contains("new.example")
    );
    crate::ipc::project(
        &mut payload,
        &dotools_protocol::ClientPrivacyGrants::conservative_default("client"),
    )
    .unwrap();
    let IpcPayload::SearchResults { items } = payload else {
        panic!()
    };
    assert!(items[0].launch_preview.is_none());
    assert!(items[0].launch_manifest_digest.is_none());
    assert!(items[0].shortcut_label.is_none());
}

#[tokio::test]
async fn template_destination_must_be_fixed_for_the_launcher_only() {
    let (service, desktop, _) = make_service(false);
    let mut manifest = shortcut();
    manifest["action"] = json!({"type":"search_template","url_template":"https://{query}/find"});
    service
        .plugins
        .create_plugin(MutationContext::new("agent"), &manifest.to_string(), false)
        .unwrap();
    service.refresh_index_from_storage().unwrap();

    let item = service.search_local("webex", 1).unwrap().remove(0);
    assert!(item.shortcut_label.as_ref().unwrap().destination.is_none());
    assert!(crate::service::ItemHotkey::for_item(&item).is_none());
    let error = service
        .activate_ui_item(&item, "input.example", false)
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::PermissionDenied);
    assert!(desktop.opened_urls.lock().unwrap().is_empty());

    // An explicit IPC invocation has no native selection and still uses
    // ordinary template expansion and permission checks.
    service
        .dispatch_ipc_command(
            "agent",
            &RequestMeta {
                request_id: "template-ipc".into(),
                timeout_ms: None,
                idempotency_key: None,
            },
            IpcCommand::RunPlugin {
                plugin_id: "tools-url".into(),
                input: Some("input.example".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        *desktop.opened_urls.lock().unwrap(),
        ["https://input.example/find"]
    );
}

#[test]
fn template_destination_covers_all_workflow_steps_without_rendering_parameters() {
    let (service, _, _) = make_service(false);
    let mut manifest = shortcut();
    manifest.as_object_mut().unwrap().remove("action");
    manifest["kind"] = json!("workflow");
    manifest["permissions"] = json!([{"kind":"open_url","schemes":["https","notes"]}]);
    manifest["workflow"] = json!({"steps":[
        {"id":"remote","action":{"type":"search_template","url_template":"https://Api.Example:9443/private/{query}?token=hidden"}},
        {"id":"local","action":{"type":"search_template","url_template":"notes://search/{query}#private"}}
    ]});
    service
        .plugins
        .create_plugin(MutationContext::new("agent"), &manifest.to_string(), false)
        .unwrap();
    service.refresh_index_from_storage().unwrap();
    let item = service.search_local("webex", 1).unwrap().remove(0);
    assert_eq!(
        item.launch_preview.as_deref(),
        Some("AI · https://api.example:9443 → notes://search")
    );
}
