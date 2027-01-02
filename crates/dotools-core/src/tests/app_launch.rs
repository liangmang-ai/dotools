use super::*;
use dotools_platform::DiscoveredApp;
use dotools_plugin::MutationContext;
use dotools_protocol::{ExecutionOutcome, ItemTarget};

#[tokio::test]
async fn missing_file_marks_existing_history_until_a_successful_relaunch() {
    use std::sync::atomic::Ordering;
    let (service, actions, _) = make_service(false);
    let docs = service.storage.paths().root.join("docs");
    let path = docs.join("manual.txt");
    std::fs::create_dir(&docs).unwrap();
    std::fs::write(&path, []).unwrap();
    service.scan_user_directory(&docs).unwrap();
    let item = service.search_local("manual", 1).unwrap().remove(0);
    service.activate_ui_item(&item, "", false).await.unwrap();
    std::fs::remove_file(&path).unwrap();
    actions.missing_file.store(true, Ordering::Relaxed);
    assert!(service.activate_ui_item(&item, "", true).await.is_err());
    assert!(!service.list_recent_history_ui(1).unwrap()[0].stale);
    assert!(service.activate_ui_item(&item, "", false).await.is_err());
    let entry = service.list_recent_history_ui(1).unwrap().remove(0);
    assert!(entry.stale);
    assert_eq!(entry.use_count, 1);
    let stale = service.search_local("", 1).unwrap().remove(0);
    assert!(stale.stale);
    std::fs::write(&path, []).unwrap();
    actions.missing_file.store(false, Ordering::Relaxed);
    service.activate_ui_item(&stale, "", false).await.unwrap();
    let entry = service.list_recent_history_ui(1).unwrap().remove(0);
    assert!(!entry.stale);
    assert_eq!(entry.use_count, 2);
    assert!(!service.search_local("", 1).unwrap()[0].stale);
}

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
async fn an_app_from_search_can_be_installed_and_launched_by_id() {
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
    let IpcPayload::PluginMutated { .. } = service
        .plugins
        .create_plugin(MutationContext::new("client"), &manifest(app_id), false)
        .unwrap()
    else {
        panic!()
    };
    let (_, outcome, _) = service
        .run_plugin_by_id("host_ui", "quick-notes", "")
        .await
        .unwrap();
    assert_eq!(outcome, ExecutionOutcome::Succeeded);
    assert_eq!(*desktop.launched.lock().unwrap(), [app.path]);
}

#[tokio::test]
async fn launcher_never_runs_a_replacement_for_an_already_displayed_target() {
    let (service, desktop, _) = make_service(false);
    let apps = ["Alpha", "Beta"].map(|name| DiscoveredApp {
        app_id: format!("app:{name}"),
        name: name.into(),
        localized_name: None,
        path: format!("/private/{name}.app"),
        icon: None,
    });
    service.index_discovered_apps(&apps).unwrap();
    let actor = || MutationContext::new("client");
    service
        .plugins
        .create_plugin(actor(), &manifest(&apps[0].app_id), false)
        .unwrap();
    service.refresh_index_from_storage().unwrap();
    let old = service.search_local("notebook", 1).unwrap().remove(0);
    assert!(old.launch_preview.as_ref().unwrap().contains("Alpha.app"));
    service
        .storage
        .record_history_launch(&old.id, old.kind, &old.title, None, &old.target)
        .unwrap();
    let recent = service.home_grid_snapshot_ui(10).unwrap().remove(0);

    // The client commits after the row was drawn but before the launch worker starts.
    service
        .plugins
        .update_plugin(actor(), "quick-notes", &manifest(&apps[1].app_id), 1, None)
        .unwrap();
    for selected in [&old, &recent] {
        let result = service.activate_ui_item(selected, "", false).await;
        assert!(
            matches!(result, Err(ref error) if error.code == ErrorCode::RevisionConflict),
            "{result:?}"
        );
        assert!(desktop.launched.lock().unwrap().is_empty());
        assert_eq!(service.list_recent_history_ui(1).unwrap()[0].use_count, 1);
    }
    service.refresh_index_from_storage().unwrap();
    let fresh = service.search_local("notebook", 1).unwrap().remove(0);
    assert!(fresh.launch_preview.as_ref().unwrap().contains("Beta.app"));
    let mut unbound = fresh.clone();
    unbound.launch_manifest_digest = None;
    assert_eq!(
        service
            .activate_ui_item(&unbound, "", false)
            .await
            .unwrap_err()
            .code,
        ErrorCode::RevisionConflict
    );
    assert!(desktop.launched.lock().unwrap().is_empty());
    service.activate_ui_item(&fresh, "", false).await.unwrap();
    assert_eq!(*desktop.launched.lock().unwrap(), [apps[1].path.clone()]);
}

#[test]
fn legacy_history_id_shows_the_current_verified_launch_target() {
    let (service, _, _) = make_service(false);
    let app = DiscoveredApp {
        app_id: "app:alpha".into(),
        name: "Alpha".into(),
        localized_name: None,
        path: "/private/Alpha.app".into(),
        icon: None,
    };
    service
        .index_discovered_apps(std::slice::from_ref(&app))
        .unwrap();
    service
        .plugins
        .create_plugin(
            MutationContext::new("client"),
            &manifest(&app.app_id),
            false,
        )
        .unwrap();
    service.refresh_index_from_storage().unwrap();
    let legacy = dotools_protocol::ItemId::new("legacy-history");
    service
        .storage
        .record_history_launch(
            &legacy,
            dotools_protocol::ItemKind::Shortcut,
            "Old label",
            None,
            &ItemTarget::Plugin {
                plugin_id: "quick-notes".into(),
            },
        )
        .unwrap();
    // Cover both the direct storage fallback and the reloaded history index.
    for reloaded in [false, true] {
        if reloaded {
            service.refresh_index_from_storage().unwrap();
        }
        let recent = service.home_grid_snapshot_ui(10).unwrap().remove(0);
        assert_eq!(recent.id, legacy);
        assert_eq!(recent.title, "My notebook");
        assert!(recent.launch_manifest_digest.is_some());
        assert!(
            recent
                .launch_preview
                .as_deref()
                .is_some_and(|s| s.contains("Alpha.app"))
        );
    }
}

#[test]
fn launch_policy_shows_ai_workflow_targets_only_in_local_results() {
    use serde_json::json;
    let (service, _, _) = make_service(false);
    let app = DiscoveredApp {
        app_id: "app:editor".into(),
        name: "Editor".into(),
        localized_name: None,
        path: "/private/Editor.app".into(),
        icon: None,
    };
    service
        .index_discovered_apps(std::slice::from_ref(&app))
        .unwrap();
    let root = service.storage.paths().root.clone();
    let path = root.join("private-project.pdf");
    let mut m: serde_json::Value = serde_json::from_str(&manifest("app:editor")).unwrap();
    let launch = m.as_object_mut().unwrap().remove("action").unwrap();
    m["description"] = json!("friendly description");
    m["kind"] = json!("workflow");
    m["permissions"].as_array_mut().unwrap().extend([
        json!({"kind":"open_path","allowed_roots":[root]}),
        json!({"kind":"open_url","schemes":["notes"]}),
    ]);
    m["workflow"] = json!({"steps":[
        {"id":"launch","action":launch},
        {"id":"open","action":{"type":"open_path","path":path}},
        {"id":"search","action":{"type":"open_url","url":"notes://search/meeting"}}
    ]});
    service
        .plugins
        .create_plugin(MutationContext::new("client"), &m.to_string(), false)
        .unwrap();
    service.refresh_index_from_storage().unwrap();
    let item = service.search_local("notebook", 1).unwrap().remove(0);
    let digest = item.launch_manifest_digest.clone().unwrap();
    let preview = item.launch_preview.as_ref().unwrap();
    assert!(preview.starts_with("AI · Editor (/private/Editor.app)"));
    assert!(preview.contains("private-project.pdf") && preview.contains("notes://search/meeting"));
    assert!(!preview.contains("friendly description"));
    service
        .storage
        .record_history_launch(
            &item.id,
            item.kind,
            &item.title,
            item.subtitle.as_deref(),
            &item.target,
        )
        .unwrap();
    assert!(
        !serde_json::to_string(&service.storage.list_recent_history(10).unwrap())
            .unwrap()
            .contains("private-project.pdf")
    );
    let mut payload = IpcPayload::SearchResults { items: vec![item] };
    assert!(!serde_json::to_string(&payload).unwrap().contains(&digest));
    assert!(
        !serde_json::to_string(&payload)
            .unwrap()
            .contains("private-project.pdf")
    );
    crate::ipc::project(
        &mut payload,
        &dotools_protocol::ClientPrivacyGrants::conservative_default("client"),
    )
    .unwrap();
    let IpcPayload::SearchResults { items } = payload else {
        unreachable!()
    };
    assert!(items[0].launch_preview.is_none());
    assert!(items[0].launch_manifest_digest.is_none());
    assert!(items[0].shortcut_label.is_none());
    service.index_discovered_apps(&[]).unwrap();
    let refreshed = service.search_local("notebook", 1).unwrap().remove(0);
    assert!(
        !refreshed
            .launch_preview
            .unwrap()
            .contains("/private/Editor.app")
    );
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
fn unknown_app_cannot_be_installed() {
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
    assert!(service.list_shortcuts_ui(false).unwrap().is_empty());
}

#[test]
fn interpreter_and_script_targets_are_rejected_before_installation() {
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
    let mut with_args: serde_json::Value = serde_json::from_str(&interpreter).unwrap();
    with_args["action"]["args"] = serde_json::json!(["arg"]);
    with_args["permissions"][0]["allowed_args"] = serde_json::json!(["arg"]);
    assert_eq!(
        create(&with_args.to_string()).unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    for ext in ["command", "bat", "Ps1", "lnk", "vbs", "exe", "app", "sh"] {
        let path = std::env::temp_dir().join(format!("test.{ext}"));
        let mut value: serde_json::Value = serde_json::from_str(&interpreter).unwrap();
        value["action"] = serde_json::json!({"type":"open_path","path":path});
        value["permissions"] =
            serde_json::json!([{"kind":"open_path","allowed_roots":[std::env::temp_dir()]}]);
        interpreter = value.to_string();
        assert!(create(&interpreter).is_err(), "{ext}");
    }
    assert!(service.list_shortcuts_ui(false).unwrap().is_empty());
}

#[tokio::test]
async fn launch_policy_rejects_untrusted_candidates_before_preview_or_install() {
    use dotools_protocol::TestPluginTarget;
    use serde_json::json;
    for (action, permission) in [
        (
            json!({"type":"launch_app","app_id":"app:editor","args":["sample"]}),
            json!({"kind":"launch_app","allowed_apps":["app:editor"],"allowed_args":["sample"]}),
        ),
        (
            json!({"type":"open_path","path":std::env::temp_dir().join("report.docm")}),
            json!({"kind":"open_path","allowed_roots":[std::env::temp_dir()]}),
        ),
        (
            json!({"type":"open_url","url":"vscode://example"}),
            json!({"kind":"open_url","schemes":["vscode"]}),
        ),
    ] {
        let (service, desktop, _) = make_service(false);
        service
            .index_discovered_apps(&[DiscoveredApp {
                app_id: "app:editor".into(),
                name: "Emacs".into(),
                localized_name: None,
                path: "/apps/Emacs.app".into(),
                icon: None,
            }])
            .unwrap();
        let mut m: serde_json::Value = serde_json::from_str(&manifest("app:editor")).unwrap();
        m["action"] = action;
        m["permissions"] = json!([permission]);
        let preview = service
            .plugins
            .test_plugin(
                "client",
                TestPluginTarget::CandidateJson {
                    manifest_json: m.to_string(),
                },
                None,
            )
            .await
            .unwrap();
        assert!(!preview.valid && !preview.issues.is_empty(), "{m}");
        let result =
            service
                .plugins
                .create_plugin(MutationContext::new("client"), &m.to_string(), false);
        assert!(result.is_err(), "{m}");
        assert!(desktop.launched.lock().unwrap().is_empty());
        assert!(service.list_shortcuts_ui(false).unwrap().is_empty());
    }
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
        let IpcPayload::PluginMutated { .. } = service
            .plugins
            .create_plugin(MutationContext::new("client"), &m.to_string(), false)
            .unwrap()
        else {
            panic!("direct mutation required")
        };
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

#[cfg(windows)]
#[tokio::test]
async fn ai_search_excludes_unverifiable_shortcuts_but_keeps_packaged_apps() {
    let (service, _, _) = make_service(false);
    let app = |name: &str, path: &str| DiscoveredApp {
        app_id: format!("app:{name}"),
        name: name.into(),
        localized_name: None,
        path: path.to_owned(),
        icon: None,
    };
    let missing = service.storage.paths().root.join("Test Link.lnk");
    service
        .index_discovered_apps(&[
            app("Test Link", missing.to_str().unwrap()),
            app(
                "Test Store",
                r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
            ),
        ])
        .unwrap();
    assert_eq!(service.search_local("Test", 10).unwrap().len(), 2);
    let payload = service
        .dispatch_ipc_command(
            "client",
            &RequestMeta {
                request_id: "test-links".into(),
                idempotency_key: None,
                timeout_ms: None,
            },
            IpcCommand::SearchItems {
                query: "Test".into(),
                limit: Some(10),
            },
        )
        .await
        .unwrap();
    let IpcPayload::SearchResults { items } = payload else {
        panic!()
    };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].title, "Test Store");
}
