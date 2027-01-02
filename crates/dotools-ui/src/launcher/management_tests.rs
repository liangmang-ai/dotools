use super::LauncherWindow;
use super::window_tests::{setup, wait_for};
use dotools_protocol::{ActionSpec, PluginStatus};
use gpui::{Entity, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext, point, px};

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    if selector.starts_with("tab-")
        && cx.debug_bounds(selector).is_none()
        && let Some(toggle) = cx.debug_bounds("nav-menu-toggle")
    {
        cx.simulate_click(toggle.center(), Default::default());
    }
    let target = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"));
    cx.simulate_click(target.center(), Default::default());
}

fn confirm(launcher: &Entity<LauncherWindow>, cx: &mut VisualTestContext) {
    click(cx, "confirm-change");
    wait_for(launcher, cx, |v| !v.shortcuts.busy);
}

fn start(cx: &mut TestAppContext) -> (Entity<LauncherWindow>, &mut VisualTestContext) {
    let (launcher, cx) = setup(cx);
    click(cx, "tab-shortcut");
    cx.simulate_input("Docs");
    click(cx, "sc-kw");
    cx.simulate_input("docs-link");
    click(cx, "sc-url");
    cx.simulate_input("https://example.org/one");
    click(cx, "sc-submit");
    wait_for(&launcher, cx, |v| {
        v.state.view == super::LauncherView::Search
    });
    click(cx, "tab-shortcut");
    click(cx, "manage-shortcuts");
    assert!(cx.debug_bounds("edit-0").is_some());
    (launcher, cx)
}

#[gpui::test]
fn native_shortcut_edit_and_history_preserve_identity_and_add_revisions(cx: &mut TestAppContext) {
    let (launcher, cx) = start(cx);
    let service = launcher.read_with(cx, |v, _| v.service.clone());
    let id = service.list_shortcuts_ui(false).unwrap().remove(0).id;
    click(cx, "edit-0");
    click(cx, "manage-field-2");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("https://example.org/two");
    click(cx, "preview-edit");
    assert_eq!(service.plugin_record_ui(&id).unwrap().active_revision, 1);
    confirm(&launcher, cx);
    let record = service.plugin_record_ui(&id).unwrap();
    assert_eq!(record.active_revision, 2);
    assert_eq!(
        service.current_manifest_ui(&record).unwrap().action,
        Some(ActionSpec::OpenUrl {
            url: "https://example.org/two".into()
        })
    );

    click(cx, "history-0");
    let area = cx.debug_bounds("shortcut-history").unwrap();
    cx.simulate_event(ScrollEvent {
        position: area.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-5000.))),
        ..Default::default()
    });
    click(cx, "restore-1");
    confirm(&launcher, cx);
    let restored = service.plugin_record_ui(&id).unwrap();
    assert_eq!(restored.active_revision, 3);
    assert_eq!(
        service.current_manifest_ui(&restored).unwrap().action,
        Some(ActionSpec::OpenUrl {
            url: "https://example.org/one".into()
        })
    );
}

#[gpui::test]
fn lock_toggle_trash_and_restore_require_confirmation(cx: &mut TestAppContext) {
    let (launcher, cx) = start(cx);
    let service = launcher.read_with(cx, |v, _| v.service.clone());
    let id = service.list_shortcuts_ui(false).unwrap().remove(0).id;
    let current = || service.plugin_record_ui(&id).unwrap();
    click(cx, "lock-0");
    confirm(&launcher, cx);
    assert!(current().locked);
    assert!(cx.debug_bounds("edit-0").is_none());
    assert!(cx.debug_bounds("delete-0").is_none());
    click(cx, "lock-0");
    confirm(&launcher, cx);
    assert!(!current().locked);
    click(cx, "toggle-0");
    confirm(&launcher, cx);
    assert_eq!(current().status, PluginStatus::Disabled);
    assert!(
        !service
            .search_local("docs-link", 9)
            .unwrap()
            .iter()
            .any(|item| item.title == "Docs")
    );
    click(cx, "toggle-0");
    confirm(&launcher, cx);
    assert_eq!(current().status, PluginStatus::Active);
    click(cx, "delete-0");
    click(cx, "manage-back");
    assert_eq!(current().status, PluginStatus::Active);
    click(cx, "delete-0");
    confirm(&launcher, cx);
    assert_eq!(current().status, PluginStatus::Deleted);
    click(cx, "manage-trash");
    click(cx, "history-0");
    click(cx, "restore-4");
    confirm(&launcher, cx);
    assert_eq!(current().status, PluginStatus::Active);
    assert_eq!(current().active_revision, 5);
}

#[gpui::test]
fn stale_confirmation_cannot_delete_a_new_or_locked_revision(cx: &mut TestAppContext) {
    let (launcher, cx) = start(cx);
    let service = launcher.read_with(cx, |v, _| v.service.clone());
    let id = service.list_shortcuts_ui(false).unwrap().remove(0).id;
    let current = || service.plugin_record_ui(&id).unwrap();
    click(cx, "delete-0");
    service
        .manage_shortcut_ui(&current(), dotools_core::ShortcutChange::Toggle(false))
        .unwrap();
    confirm(&launcher, cx);
    assert_eq!(current().status, PluginStatus::Disabled);
    click(cx, "delete-0");
    service
        .manage_shortcut_ui(&current(), dotools_core::ShortcutChange::Lock(true))
        .unwrap();
    confirm(&launcher, cx);
    assert!(current().locked);
    assert_eq!(current().status, PluginStatus::Disabled);
}

#[gpui::test]
async fn manage_an_ai_created_shortcut_without_changing_its_origin(cx: &mut TestAppContext) {
    use dotools_protocol::{IpcCommand, PluginOrigin, RequestMeta};
    let (launcher, cx) = setup(cx);
    let service = launcher.read_with(cx, |v, _| v.service.clone());
    let form = crate::state::ShortcutFormState {
        name: "Docs".into(),
        keyword: "docs-link".into(),
        url: "https://example.org".into(),
        active_field: 0,
    };
    service
        .dispatch_ipc_command(
            "test-shortcut-client",
            &RequestMeta {
                request_id: "create-docs".into(),
                idempotency_key: None,
                timeout_ms: None,
            },
            IpcCommand::CreatePlugin {
                manifest_json: form.build_manifest_json().unwrap(),
                as_draft: false,
            },
        )
        .await
        .unwrap();
    let id = service.list_shortcuts_ui(false).unwrap().remove(0).id;
    service
        .index_discovered_apps(&[dotools_platform::DiscoveredApp {
            app_id: "docs-app".into(),
            name: "Docs".into(),
            path: "/Applications/Docs.app".into(),
            localized_name: None,
            icon: None,
        }])
        .unwrap();
    click(cx, "tab-shortcut");
    click(cx, "manage-shortcuts");
    assert!(cx.debug_bounds("app-conflict-0").is_some());
    assert!(cx.debug_bounds("toggle-0").is_some());
    click(cx, "edit-0");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Help");
    click(cx, "preview-edit");
    confirm(&launcher, cx);
    let record = service.plugin_record_ui(&id).unwrap();
    assert_eq!(record.origin, PluginOrigin::AiCreated);
    assert_eq!(record.name, "Help");
    assert!(cx.debug_bounds("app-conflict-0").is_none());
    click(cx, "delete-0");
    confirm(&launcher, cx);
    assert_eq!(
        service.plugin_record_ui(&id).unwrap().status,
        PluginStatus::Deleted
    );
}

#[gpui::test]
fn editor_enter_previews_changes_and_escape_restores_the_filter(cx: &mut TestAppContext) {
    let (launcher, cx) = start(cx);
    cx.simulate_input("Doc");
    click(cx, "edit-0");
    assert!(cx.debug_bounds("launcher-input").is_none());
    cx.simulate_keystrokes("shift-tab ctrl-a");
    cx.simulate_input("https://example.org/updated");
    cx.simulate_keystrokes("enter");
    assert!(cx.debug_bounds("confirm-change").is_some());
    assert!(cx.debug_bounds("inline-input-2").is_none());
    cx.simulate_keystrokes("enter escape");
    launcher.read_with(cx, |v, app| {
        assert_eq!(
            v.active_input().unwrap().read(app).text(),
            "https://example.org/updated"
        );
        assert_eq!(
            v.service.list_shortcuts_ui(false).unwrap()[0].active_revision,
            1
        );
    });
    cx.simulate_keystrokes("escape");
    launcher.read_with(cx, |v, app| {
        assert_eq!(v.search_input.read(app).text(), "Doc")
    });
    assert!(cx.debug_bounds("edit-0").is_some());
}

fn legacy(cx: &mut TestAppContext) -> (Entity<LauncherWindow>, &mut VisualTestContext) {
    let (view, cx) = setup(cx);
    let storage = super::window_tests::fixture_storage(cx);
    let db = rusqlite::Connection::open(&storage.paths().db_path).unwrap();
    db.execute_batch(include_str!("../../tests/fixtures/legacy-0f2f111.sql"))
        .unwrap();
    click(cx, "tab-shortcut");
    click(cx, "manage-shortcuts");
    (view, cx)
}

#[gpui::test]
fn legacy_shortcut_shows_the_problem_and_can_be_disabled_and_removed(cx: &mut TestAppContext) {
    let (view, cx) = legacy(cx);
    let service = view.read_with(cx, |v, _| v.service.clone());
    let current = || service.plugin_record_ui("legacy-link").unwrap();
    assert!(service.current_manifest_ui(&current()).is_err());
    assert!(cx.debug_bounds("incompatible-0").is_some());
    click(cx, "lock-0");
    confirm(&view, cx);
    assert!(current().locked);
    click(cx, "lock-0");
    confirm(&view, cx);
    click(cx, "toggle-0");
    confirm(&view, cx);
    assert_eq!(current().status, PluginStatus::Disabled);
    assert!(cx.debug_bounds("toggle-0").is_none());
    assert!(
        service
            .manage_shortcut_ui(&current(), dotools_core::ShortcutChange::Toggle(true))
            .is_err()
    );
    click(cx, "delete-0");
    confirm(&view, cx);
    assert_eq!(current().status, PluginStatus::Deleted);
    assert_eq!(current().active_revision, 3);
}

#[gpui::test]
async fn legacy_cleanup_via_ipc_rechecks_revision_and_idempotency(cx: &mut TestAppContext) {
    use dotools_protocol::{IpcCommand, IpcPayload, RequestMeta};
    let (view, cx) = legacy(cx);
    let service = view.read_with(cx, |v, _| v.service.clone());
    let id = "legacy-link";
    let current = || service.plugin_record_ui(id).unwrap();
    let hash = current().content_hash;
    for (index, cmd) in [
        IpcCommand::TogglePlugin {
            plugin_id: id.into(),
            enabled: false,
            expected_revision: 1,
        },
        IpcCommand::DeletePlugin {
            plugin_id: id.into(),
            expected_revision: 2,
        },
    ]
    .into_iter()
    .enumerate()
    {
        let meta = RequestMeta {
            request_id: uuid::Uuid::new_v4().to_string(),
            idempotency_key: Some(format!("legacy-{index}")),
            timeout_ms: None,
        };
        let send = || service.dispatch_ipc_command("legacy-client", &meta, cmd.clone());
        let result = send().await.unwrap();
        assert!(matches!(
            result,
            IpcPayload::PluginMutated {
                rollback_error: Some(dotools_protocol::ErrorCode::ValidationFailed),
                ..
            }
        ));
        assert_eq!(send().await.unwrap(), result);
        let row = current();
        assert_eq!(row.active_revision, index as u64 + 2);
        assert_eq!(
            row.status,
            if index == 1 {
                PluginStatus::Deleted
            } else {
                PluginStatus::Disabled
            }
        );
        assert_eq!(row.content_hash, hash);
        assert!(service.current_manifest_ui(&row).is_err());
    }
}

#[gpui::test]
fn legacy_history_keeps_repaired_revisions_recoverable(cx: &mut TestAppContext) {
    let (view, cx) = legacy(cx);
    let service = view.read_with(cx, |v, _| v.service.clone());
    click(cx, "edit-0");
    click(cx, "preview-edit");
    cx.simulate_keystrokes("tab ctrl-a");
    cx.simulate_input("fixed");
    click(cx, "preview-edit");
    confirm(&view, cx);
    click(cx, "delete-0");
    confirm(&view, cx);
    click(cx, "manage-trash");
    click(cx, "history-0");
    assert!(cx.debug_bounds("restore-2").is_some());
    assert!(cx.debug_bounds("incompatible-revision-1").is_some());
    assert!(cx.debug_bounds("restore-1").is_none());
    click(cx, "restore-2");
    confirm(&view, cx);
    let row = service.plugin_record_ui("legacy-link").unwrap();
    assert_eq!(row.active_revision, 4);
    assert_ne!(row.status, PluginStatus::Deleted);
    assert!(service.current_manifest_ui(&row).is_ok());
}

#[gpui::test]
fn legacy_edit_must_pass_current_validation_and_mismatched_hash_blocks_cleanup(
    cx: &mut TestAppContext,
) {
    let (view, cx) = legacy(cx);
    let service = view.read_with(cx, |v, _| v.service.clone());
    let current = || service.plugin_record_ui("legacy-link").unwrap();
    click(cx, "edit-0");
    click(cx, "preview-edit");
    assert!(cx.debug_bounds("confirm-change").is_none());
    cx.simulate_keystrokes("tab ctrl-a");
    cx.simulate_input("fixed");
    click(cx, "preview-edit");
    confirm(&view, cx);
    assert!(service.current_manifest_ui(&current()).is_ok());
    assert!(cx.debug_bounds("incompatible-0").is_none());
    let storage = super::window_tests::fixture_storage(cx);
    let db = rusqlite::Connection::open(&storage.paths().db_path).unwrap();
    db.execute("UPDATE plugin_revisions SET content_hash='corrupt' WHERE plugin_id='legacy-link' AND revision=2",[]).unwrap();
    assert!(
        service
            .manage_shortcut_ui(&current(), dotools_core::ShortcutChange::Delete)
            .is_err()
    );
    assert_eq!(current().active_revision, 2);
}

#[gpui::test]
async fn list_and_manage_ai_workflows_and_default_kind_plugins(cx: &mut TestAppContext) {
    use dotools_protocol::{IpcCommand, PluginKind, RequestMeta};
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |v, _| v.service.clone());
    for (id, kind) in [
        ("helper", None),
        ("flow", Some("workflow")),
        ("quick", Some("shortcut")),
    ] {
        let mut input = serde_json::json!({
            "schema_version":1, "api_version":1, "id":id, "name":id, "version":"1",
            "runtime":"declarative", "triggers":[{"type":"keyword","keywords":[id]}],
        });
        if let Some(kind) = kind {
            input["kind"] = kind.into();
        }
        if kind == Some("workflow") {
            input["workflow"] = serde_json::json!({"steps":[{"id":"wait","action":{"type":"delay","duration_ms":100}}]});
        } else {
            input["action"] = serde_json::json!({"type":"delay","duration_ms":100});
        }
        service
            .dispatch_ipc_command(
                "creator",
                &RequestMeta {
                    request_id: uuid::Uuid::new_v4().to_string(),
                    idempotency_key: None,
                    timeout_ms: None,
                },
                IpcCommand::CreatePlugin {
                    manifest_json: input.to_string(),
                    as_draft: false,
                },
            )
            .await
            .unwrap();
    }
    let records = service.list_shortcuts_ui(false).unwrap();
    assert_eq!(records.len(), 3);
    click(cx, "tab-shortcut");
    click(cx, "manage-shortcuts");
    for (id, kind) in [
        ("helper", PluginKind::Plugin),
        ("flow", PluginKind::Workflow),
    ] {
        let current = || service.plugin_record_ui(id).unwrap();
        assert_eq!(current().kind, kind);
        assert_eq!(current().created_by_client.as_deref(), Some("creator"));
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input(id);
        click(cx, "toggle-0");
        confirm(&view, cx);
        assert_eq!(current().status, PluginStatus::Disabled);
        click(cx, "delete-0");
        confirm(&view, cx);
        assert_eq!(current().status, PluginStatus::Deleted);
        click(cx, "manage-trash");
        click(cx, "history-0");
        click(cx, "restore-3");
        confirm(&view, cx);
        assert_eq!(current().status, PluginStatus::Disabled);
        click(cx, "manage-trash");
        click(cx, "toggle-0");
        confirm(&view, cx);
        assert_eq!(current().status, PluginStatus::Active);
        assert_eq!(current().kind, kind);
    }
}

#[gpui::test]
fn damaged_shortcut_requires_explicit_local_confirmation(cx: &mut TestAppContext) {
    let (view, cx) = start(cx);
    let storage = super::window_tests::fixture_storage(cx);
    let db = rusqlite::Connection::open(&storage.paths().db_path).unwrap();
    db.execute("UPDATE plugins SET status='broken'", [])
        .unwrap();
    click(cx, "manage-trash");
    click(cx, "manage-trash");
    click(cx, "discard-0");
    click(cx, "manage-back");
    click(cx, "discard-0");
    let service = view.read_with(cx, |v, _| v.service.clone());
    assert_eq!(service.unreadable_shortcuts_ui().unwrap().len(), 1);
    confirm(&view, cx);
    assert!(service.unreadable_shortcuts_ui().unwrap().is_empty());
    assert!(cx.debug_bounds("discard-0").is_none());
}

#[gpui::test]
async fn legacy_author_can_read_metadata_without_exposing_source(cx: &mut TestAppContext) {
    use dotools_protocol::{IpcCommand, RequestMeta};
    let (view, cx) = legacy(cx);
    let service = view.read_with(cx, |v, _| v.service.clone());
    let storage = super::window_tests::fixture_storage(cx);
    let db = rusqlite::Connection::open(&storage.paths().db_path).unwrap();
    db.execute(
        "UPDATE plugin_revisions SET source_client_id='legacy-client'",
        [],
    )
    .unwrap();
    let request = IpcCommand::GetPlugin {
        plugin_id: "legacy-link".into(),
    };
    let meta = RequestMeta {
        request_id: uuid::Uuid::new_v4().to_string(),
        idempotency_key: None,
        timeout_ms: None,
    };
    for client in ["legacy-client", "other"] {
        let detail = service
            .dispatch_ipc_command(client, &meta, request.clone())
            .await
            .unwrap();
        let data = serde_json::to_value(detail).unwrap();
        assert_eq!(data["record"]["active_revision"], 1);
        assert!(data.get("manifest").is_none() && data.get("raw_manifest_json").is_none());
        if client == "legacy-client" {
            assert_eq!(data["compatibility_error"], "validation_failed");
        } else {
            assert!(data.get("compatibility_error").is_none());
        }
    }
    db.execute(
        "UPDATE plugin_revisions SET manifest_json=replace(manifest_json,'Legacy link','Changed')",
        [],
    )
    .unwrap();
    assert!(
        service
            .dispatch_ipc_command("legacy-client", &meta, request)
            .await
            .is_err()
    );
}

#[gpui::test]
fn disabled_keyword_never_auto_selects_a_fuzzy_file(cx: &mut TestAppContext) {
    use super::window_tests::{fixture_storage, settle_query};
    use dotools_protocol::{ItemId, ItemKind, ItemTarget};
    let (launcher, cx) = start(cx);
    let title = "docs-link-notes.txt";
    fixture_storage(cx)
        .record_history_launch(
            &ItemId::new("fixture:fuzzy"),
            ItemKind::File,
            title,
            None,
            &ItemTarget::File { path: title.into() },
        )
        .unwrap();
    click(cx, "toggle-0");
    confirm(&launcher, cx);
    click(cx, "tab-search");
    cx.simulate_input("docs-link");
    settle_query(cx);
    launcher.read_with(cx, |v, _| {
        assert!(v.state.items.iter().any(|item| item.title == title));
        assert_ne!(v.state.selected_item().unwrap().title, title);
        assert_eq!(v.service.search_local("docs-link", 8).unwrap().len(), 1);
        assert!(
            v.service
                .search_local_with_history("docs-link", 8, false)
                .unwrap()
                .is_empty()
        );
    });
    cx.simulate_keystrokes("down");
    launcher.read_with(cx, |v, _| {
        assert_eq!(v.state.selected_item().unwrap().title, title)
    });
    cx.simulate_keystrokes("up enter");
    launcher.read_with(cx, |v, _| {
        assert_eq!(v.state.view, super::LauncherView::Shortcuts)
    });
}

#[gpui::test]
fn completing_https_is_explicit_and_no_success_leaks_to_history(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    click(cx, "tab-shortcut");
    cx.simulate_input("Docs");
    click(cx, "sc-kw");
    cx.simulate_input("docs-link");
    click(cx, "sc-url");
    cx.simulate_input("example.org/one?secret=anonymous");
    click(cx, "sc-complete-https");
    launcher.read_with(cx, |v, _| {
        assert_eq!(
            v.state.shortcut_form.url,
            "https://example.org/one?secret=anonymous"
        )
    });
    click(cx, "sc-submit");
    wait_for(&launcher, cx, |v| {
        v.state.view == super::LauncherView::Search
    });
    launcher.read_with(cx, |v, _| {
        let item = v
            .service
            .search_local("docs-link", 1)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(super::search::search_title(&item), "Docs · docs-link");
        assert_eq!(super::search::search_subtitle(&item), "example.org/one");
        assert!(item.launch_preview.is_none());
        assert!(
            !serde_json::to_string(&item)
                .unwrap()
                .contains("example.org")
        );
    });
    click(cx, "tab-shortcut");
    click(cx, "manage-shortcuts");
    click(cx, "toggle-0");
    confirm(&launcher, cx);
    click(cx, "history-0");
    launcher.read_with(cx, |v, _| assert!(v.state.status_message.is_none()));
    click(cx, "copy-shortcut-id");
    click(cx, "tab-search");
    launcher.read_with(cx, |v, _| assert!(v.state.status_message.is_none()));
    click(cx, "tab-shortcut");
    assert!(cx.debug_bounds("shortcut-history").is_some());
}
