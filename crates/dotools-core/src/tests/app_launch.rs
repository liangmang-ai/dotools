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
fn manual_keyword_beats_exact_app_name_after_reloading_active_plugins() {
    let (service, _, _) = make_service(false);
    service
        .index_discovered_apps(&[DiscoveredApp {
            app_id: "app:notes".into(),
            name: "Notes".into(),
            localized_name: None,
            path: "/apps/Notes.app".into(),
            icon: None,
        }])
        .unwrap();
    service.create_local_shortcut_ui(r#"{
        "schema_version":1,"api_version":1,"version":"1","id":"team-notes","name":"团队笔记",
        "runtime":"declarative","kind":"shortcut","triggers":[{"type":"keyword","keywords":["notes"]}],
        "action":{"type":"open_url","url":"https://example.com"},
        "permissions":[{"kind":"open_url","schemes":["https"]}]}"#).unwrap();
    let manual = service.plugins.get_plugin("team-notes").unwrap();
    let disabled = service
        .manage_shortcut_ui(&manual, crate::ShortcutChange::Toggle(false))
        .unwrap();
    service
        .manage_shortcut_ui(&disabled, crate::ShortcutChange::Toggle(true))
        .unwrap();
    service.refresh_index_from_storage().unwrap();
    for include_history in [true, false] {
        let hits = service
            .search_local_with_history(" NOTES ", 5, include_history)
            .unwrap();
        assert_eq!(hits[0].title, "团队笔记");
        assert_eq!(hits[1].title, "Notes");
    }
}

#[test]
fn application_refresh_replaces_removed_apps_but_keeps_files() {
    let (service, _, _) = make_service(false);
    let dir = service.storage.paths().root.join("indexed");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("Budget.txt"), []).unwrap();
    service.scan_user_directory(&dir).unwrap();
    let app = |name: &str| DiscoveredApp {
        app_id: format!("app:{name}"),
        name: name.into(),
        localized_name: None,
        path: format!("/apps/{name}.app"),
        icon: None,
    };
    service.index_discovered_apps(&[app("Notes")]).unwrap();
    assert_eq!(service.search_local("Notes", 10).unwrap().len(), 1);
    service.index_discovered_apps(&[app("Mail")]).unwrap();
    assert!(service.search_local("Notes", 10).unwrap().is_empty());
    assert_eq!(service.search_local("Mail", 10).unwrap().len(), 1);
    assert_eq!(service.search_local("Budget", 10).unwrap().len(), 1);
}

#[tokio::test]
async fn diagnostics_show_truncation_only_to_clients_with_file_access() {
    let (service, _, _) = make_service(false);
    let dir = service.storage.paths().root.join("docs");
    std::fs::create_dir(&dir).unwrap();
    for name in ["one", "two"] {
        std::fs::write(dir.join(name), []).unwrap();
    }
    *service.search_index.write().unwrap() =
        dotools_search::SearchIndex::new(dotools_search::IndexConfig {
            max_indexed_files: 1,
            ..Default::default()
        });
    service.scan_user_directory(&dir).unwrap();
    let report = service.diagnostics_report().await.unwrap();
    assert!(report.file_index_truncated);
    assert_eq!(report.indexed_files, 1);
    let mut payload = IpcPayload::Diagnostics { report };
    crate::ipc::project(
        &mut payload,
        &dotools_protocol::ClientPrivacyGrants::conservative_default("client"),
    )
    .unwrap();
    let IpcPayload::Diagnostics { report } = payload else {
        unreachable!()
    };
    assert!(!report.file_index_truncated);
    assert_eq!(report.indexed_files, 0);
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

#[test]
fn interpreter_and_script_targets_are_rejected_before_approval() {
    let (service, _, _) = make_service(false);
    let mut interpreter = manifest("app:terminal");
    let app = DiscoveredApp {
        app_id: "app:terminal".into(),
        name: "Terminal".into(),
        localized_name: None,
        path: "/System/Applications/Utilities/Terminal.app".into(),
        icon: None,
    };
    service.index_discovered_apps(&[app]).unwrap();
    let create = |json: &str| {
        service
            .plugins
            .create_plugin(MutationContext::new("client"), json, false)
    };
    assert!(create(&interpreter).is_err());
    for ext in ["command", "bat", "Ps1", "lnk", "vbs", "exe", "app", "sh"] {
        let path = std::env::temp_dir().join(format!("test.{ext}"));
        let mut value: serde_json::Value = serde_json::from_str(&interpreter).unwrap();
        value["action"] = serde_json::json!({"type":"open_path","path":path});
        value["permissions"] =
            serde_json::json!([{"kind":"open_path","allowed_roots":[std::env::temp_dir()]}]);
        interpreter = value.to_string();
        assert!(create(&interpreter).is_err(), "{ext}");
    }
    assert!(service.list_pending_approvals_ui().unwrap().is_empty());
}

#[test]
fn application_arguments_are_part_of_the_exact_grant() {
    let mut value: serde_json::Value = serde_json::from_str(&manifest("app:notes")).unwrap();
    value["action"]["args"] = serde_json::json!(["two words", "a"]);
    let parse = |v: &serde_json::Value| dotools_protocol::parse_strict_plugin_str(&v.to_string());
    assert!(parse(&value).is_err());
    value["permissions"][0]["allowed_args"] = serde_json::json!(["two words", "a"]);
    assert!(parse(&value).is_ok());
    value["action"]["args"] = serde_json::json!(["a", "two words"]);
    assert!(parse(&value).is_err());
}

#[tokio::test]
async fn running_app_policies_continue_to_the_next_workflow_step() {
    for (policy, expected) in [
        (None, Some("focus")),
        (Some("launch_new"), Some("new")),
        (Some("skip"), None),
    ] {
        let (service, desktop, notifier) = make_service(false);
        desktop
            .running
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let app = DiscoveredApp {
            app_id: "app:notes".into(),
            name: "Notes".into(),
            localized_name: None,
            path: if cfg!(windows) {
                std::env::current_exe()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            } else {
                "/System/Applications/Notes.app".into()
            },
            icon: None,
        };
        service
            .index_discovered_apps(std::slice::from_ref(&app))
            .unwrap();
        let mut m: serde_json::Value = serde_json::from_str(&manifest(&app.app_id)).unwrap();
        let mut launch = m.as_object_mut().unwrap().remove("action").unwrap();
        if let Some(policy) = policy {
            launch["if_running"] = serde_json::json!(policy);
        }
        m["permissions"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"kind":"notify"}));
        m["kind"] = serde_json::json!("workflow");
        m["workflow"] = serde_json::json!({"steps":[
            {"id":"launch", "action":launch},
            {"id":"continue", "action":{"type":"notify","title":"ready","body":"ok"}}
        ]});
        let IpcPayload::ApprovalPending { approval, .. } = service
            .plugins
            .create_plugin(MutationContext::new("client"), &m.to_string(), false)
            .unwrap()
        else {
            panic!("approval required")
        };
        service
            .decide_approval_ui(&approval.operation_id, true)
            .unwrap();
        let (_, outcome, _) = service
            .run_plugin_by_id("host_ui", "quick-notes", "")
            .await
            .unwrap();
        assert_eq!(outcome, ExecutionOutcome::Succeeded, "{policy:?}");
        assert!(desktop.launched.lock().unwrap().is_empty());
        let calls = expected
            .map(|method| (method.to_string(), app.path))
            .into_iter()
            .collect::<Vec<_>>();
        assert_eq!(*desktop.controls.lock().unwrap(), calls);
        assert_eq!(notifier.sent.lock().unwrap().len(), 1);
    }
}
