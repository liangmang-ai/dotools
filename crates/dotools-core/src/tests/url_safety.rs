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
    for patch in [
        json!({"name":" nOtes "}),
        json!({"triggers":[{"type":"keyword","keywords":["备忘录"]}]}),
        json!({"metadata":{"aliases":"stuff, NOTES"}}),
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

#[test]
fn later_app_discovery_removes_ai_conflicts_from_search() {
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
    assert!(service.search_local("webex", 10).unwrap().is_empty());
}
