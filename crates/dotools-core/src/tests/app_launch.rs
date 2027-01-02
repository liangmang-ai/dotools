use super::*;
use dotools_platform::DiscoveredApp;
use dotools_plugin::MutationContext;
use dotools_protocol::{ExecutionOutcome, ItemTarget};

fn manifest(app_id: &str) -> String {
    serde_json::json!({
        "schema_version":1,"api_version":1,"id":"quick-notes","name":"My notebook",
        "version":"1","kind":"shortcut","runtime":"declarative",
        "triggers":[{"type":"keyword","keywords":["notebook"]}],
        "permissions":[{"kind":"launch_app","allowed_apps":[app_id]}],
        "action":{"type":"launch_app","app_id":app_id}
    })
    .to_string()
}

#[tokio::test]
async fn an_app_from_search_can_be_approved_and_launched_by_id() {
    let (service, desktop, _) = make_service(false);
    let app = DiscoveredApp {
        app_id: "app:notes".into(),
        name: "Notes".into(),
        localized_name: None,
        path: "/private/Notes.app".into(),
        icon: None,
    };
    service
        .index_discovered_apps(std::slice::from_ref(&app))
        .unwrap();
    let mut results = IpcPayload::SearchResults {
        items: service.search_local("Notes", 1).unwrap(),
    };
    crate::ipc::project(
        &mut results,
        &dotools_protocol::ClientPrivacyGrants::conservative_default("client"),
    )
    .unwrap();
    assert!(
        !serde_json::to_string(&results)
            .unwrap()
            .contains("/private")
    );
    let IpcPayload::SearchResults { items: hits } = results else {
        unreachable!()
    };
    let ItemTarget::Application { app_id, path } = &hits[0].target else {
        panic!()
    };
    assert!(path.is_empty());
    assert_eq!(app_id, "app:notes");
    let IpcPayload::ApprovalPending { approval, .. } = service
        .plugins
        .create_plugin(MutationContext::new("client"), &manifest(app_id), false)
        .unwrap()
    else {
        panic!()
    };
    service
        .decide_approval_ui(&approval.operation_id, true)
        .unwrap();
    let (_, outcome, _) = service
        .run_plugin_by_id("host_ui", "quick-notes", "")
        .await
        .unwrap();
    assert_eq!(outcome, ExecutionOutcome::Succeeded);
    assert_eq!(*desktop.launched.lock().unwrap(), [app.path]);
}

#[test]
fn unknown_app_never_reaches_the_approval_queue() {
    let (service, _, _) = make_service(false);
    assert!(
        service
            .plugins
            .create_plugin(
                MutationContext::new("client"),
                &manifest("app:missing"),
                false
            )
            .is_err()
    );
    assert!(service.list_pending_approvals_ui().unwrap().is_empty());
}
