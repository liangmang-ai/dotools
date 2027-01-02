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
async fn first_url_run_waits_for_the_user_and_is_scoped_to_the_client() {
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
    let IpcPayload::ApprovalPending { approval, .. } = run("agent").await.unwrap() else {
        panic!("first run must wait")
    };
    assert!(desktop.opened_urls.lock().unwrap().is_empty());
    assert!(matches!(
        run("agent").await.unwrap(),
        IpcPayload::ApprovalPending { .. }
    ));
    assert_eq!(service.list_pending_approvals_ui().unwrap().len(), 1);
    service
        .decide_approval_ui(&approval.operation_id, true)
        .unwrap();
    assert!(desktop.opened_urls.lock().unwrap().is_empty());
    assert!(matches!(
        run("agent").await.unwrap(),
        IpcPayload::RunResult { .. }
    ));
    let IpcPayload::ApprovalPending { approval, .. } = run("another").await.unwrap() else {
        panic!("second client must wait")
    };
    service
        .decide_approval_ui(&approval.operation_id, false)
        .unwrap();
    assert!(matches!(
        run("another").await.unwrap(),
        IpcPayload::ApprovalPending { .. }
    ));
    let mut updated = shortcut();
    updated["action"]["url"] = json!("https://example.org/updated");
    let IpcPayload::ApprovalPending { approval, .. } = service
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
    service
        .decide_approval_ui(&approval.operation_id, true)
        .unwrap();
    assert!(matches!(
        run("agent").await.unwrap(),
        IpcPayload::ApprovalPending { .. }
    ));
    assert_eq!(desktop.opened_urls.lock().unwrap().len(), 1);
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

#[tokio::test]
async fn expired_approval_disappears_before_the_next_query_without_restart() {
    use dotools_storage::PluginStore;
    let (svc, _, _) = make_service(false);
    svc.create_local_shortcut_ui(&shortcut().to_string())
        .unwrap();
    let Some(IpcPayload::ApprovalPending {
        mut approval,
        mut operation,
        ..
    }) = svc.plugins.request_url_run("agent", "tools-url").unwrap()
    else {
        panic!()
    };
    let expired = uuid::Uuid::new_v4().to_string();
    approval.operation_id = expired.clone();
    operation.operation_id = expired.clone();
    approval.expires_at = chrono::Utc::now() - chrono::Duration::seconds(1);
    svc.storage
        .save_approval_and_operation(&approval, &operation)
        .unwrap();
    let result = svc
        .dispatch_ipc_command(
            "agent",
            &RequestMeta {
                request_id: "expiry".into(),
                idempotency_key: None,
                timeout_ms: None,
            },
            IpcCommand::GetOperation {
                operation_id: expired,
            },
        )
        .await
        .unwrap();
    let IpcPayload::Operation { operation } = result else {
        panic!()
    };
    assert_eq!(operation.status, dotools_protocol::OperationStatus::Expired);
    assert_eq!(svc.list_pending_approvals_ui().unwrap().len(), 1);
}
