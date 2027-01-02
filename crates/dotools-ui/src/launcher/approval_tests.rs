use super::{AppService, LauncherView, window_tests::setup};
use dotools_protocol::{
    CURRENT_API_VERSION, CURRENT_SCHEMA_VERSION, IpcCommand, IpcPayload, RequestMeta,
};
use gpui::{ScrollDelta, ScrollEvent, TestAppContext, point, px, size};

async fn request_path_approval(service: &AppService, id: &str) {
    request_path_of_length(service, id, 220).await;
}

async fn request_path_of_length(service: &AppService, id: &str, length: usize) {
    let root = std::env::temp_dir();
    let manifest_json = serde_json::json!({
        "schema_version": CURRENT_SCHEMA_VERSION, "api_version": CURRENT_API_VERSION,
        "version": "1.0.0", "kind": "shortcut", "runtime": "declarative",
        "id": id, "name": id, "triggers": [{"type": "keyword", "keywords": [id]}],
        "permissions": [{"kind": "open_path", "allowed_roots": [root]}],
        "action": {"type": "open_path", "path": root.join("w".repeat(length))}
    })
    .to_string();
    let meta = RequestMeta {
        request_id: id.into(),
        idempotency_key: None,
        timeout_ms: None,
    };
    let result = service
        .dispatch_ipc_command(
            "approval-layout-test",
            &meta,
            IpcCommand::CreatePlugin {
                manifest_json,
                as_draft: false,
            },
        )
        .await
        .unwrap();
    assert!(matches!(result, IpcPayload::ApprovalPending { .. }));
}

#[gpui::test]
async fn long_path_keeps_both_decisions_visible_and_clickable(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    cx.simulate_resize(size(px(720.), px(480.)));
    let service = view.read_with(cx, |view, _| view.service.clone());
    request_path_approval(&service, "long-path").await;
    view.update(cx, |view, cx| view.switch_view(LauncherView::Approvals, cx));
    cx.run_until_parked();

    let viewport = cx.debug_bounds("approval-scroll").unwrap();
    let accept = cx.debug_bounds("approval-accept-0").unwrap();
    let reject = cx.debug_bounds("approval-reject-0").unwrap();
    let preview = cx.debug_bounds("approval-preview-0").unwrap();
    assert!(preview.right() < accept.left() && preview.size.height > px(36.));
    assert!(viewport.right() <= px(720.) && viewport.bottom() <= px(480.));
    assert!(
        !accept.is_empty() && accept.is_contained_within(&viewport),
        "{accept:?}"
    );
    assert!(
        !reject.is_empty() && reject.is_contained_within(&viewport),
        "{reject:?}"
    );
    assert!(accept.right() < reject.left());
    cx.simulate_click(accept.center(), Default::default());
    assert!(service.list_pending_approvals_ui().unwrap().is_empty());
    assert!(service.get_active_manifest_ui("long-path").is_ok());
}

#[gpui::test]
async fn a_single_oversized_preview_can_be_read_to_the_end(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |view, _| view.service.clone());
    request_path_of_length(&service, "oversized", 4000).await;
    view.update(cx, |view, cx| {
        view.switch_view(LauncherView::Approvals, cx);
    });
    cx.run_until_parked();
    let viewport = cx.debug_bounds("approval-scroll").unwrap();
    assert!(cx.debug_bounds("approval-preview-0").unwrap().bottom() > viewport.bottom());
    cx.simulate_event(ScrollEvent {
        position: viewport.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-5000.))),
        ..Default::default()
    });
    let end = cx.debug_bounds("approval-preview-0").unwrap().bottom();
    assert!(end <= viewport.bottom() && end > viewport.top());
}

#[gpui::test]
async fn scrolling_reaches_decisions_beyond_the_fourth_request(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    cx.simulate_resize(size(px(720.), px(480.)));
    let service = view.read_with(cx, |view, _| view.service.clone());
    for i in 0..5 {
        request_path_approval(&service, &format!("long-path-{i}")).await;
    }
    view.update(cx, |view, cx| view.switch_view(LauncherView::Approvals, cx));
    cx.run_until_parked();

    let viewport = cx.debug_bounds("approval-scroll").unwrap();
    let last_id = view.read_with(cx, |view, _| view.approvals[4].record.plugin_id.clone());
    cx.simulate_event(ScrollEvent {
        position: viewport.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-5000.))),
        ..Default::default()
    });
    let reject = cx.debug_bounds("approval-reject-4").unwrap();
    assert!(
        reject.is_contained_within(&viewport),
        "{reject:?} outside {viewport:?}"
    );
    cx.simulate_click(reject.center(), Default::default());
    let pending = service.list_pending_approvals_ui().unwrap();
    assert_eq!(pending.len(), 4);
    assert!(pending.iter().all(|record| record.plugin_id != last_id));
    assert!(service.get_active_manifest_ui(&last_id).is_err());
}

#[gpui::test]
async fn repeated_clicks_do_not_decide_the_next_request(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |view, _| view.service.clone());
    request_path_approval(&service, "pending-one").await;
    request_path_approval(&service, "pending-two").await;
    view.update(cx, |view, cx| view.switch_view(LauncherView::Approvals, cx));
    cx.run_until_parked();
    let first = view.read_with(cx, |view, _| view.approvals[0].record.plugin_id.clone());
    let pos = cx.debug_bounds("approval-accept-0").unwrap().center();
    cx.simulate_click(pos, Default::default());
    assert!(service.get_active_manifest_ui(&first).is_ok());
    cx.simulate_click(pos, Default::default());
    let remaining = service.list_pending_approvals_ui().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_ne!(remaining[0].plugin_id, first);

    // The OS may still classify a click as part of a multi-click sequence
    // even if the UI has already re-enabled the controls.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    let position = cx.debug_bounds("approval-reject-0").unwrap().center();
    cx.simulate_event(gpui::MouseDownEvent {
        position,
        click_count: 2,
        ..Default::default()
    });
    cx.simulate_event(gpui::MouseUpEvent {
        position,
        click_count: 2,
        ..Default::default()
    });
    assert_eq!(service.list_pending_approvals_ui().unwrap(), remaining);
    cx.simulate_click(position, Default::default());
    assert!(service.list_pending_approvals_ui().unwrap().is_empty());
    assert!(
        service
            .get_active_manifest_ui(&remaining[0].plugin_id)
            .is_err()
    );
}

async fn submit(service: &AppService, command: IpcCommand) -> String {
    let result = service
        .dispatch_ipc_command(
            "review-client",
            &RequestMeta {
                request_id: uuid::Uuid::new_v4().to_string(),
                idempotency_key: None,
                timeout_ms: None,
            },
            command,
        )
        .await
        .unwrap();
    let IpcPayload::ApprovalPending { approval, .. } = result else {
        panic!("expected a pending approval");
    };
    approval.operation_id
}

fn shortcut(keyword: &str, url: &str) -> String {
    serde_json::json!({
        "schema_version": CURRENT_SCHEMA_VERSION, "api_version": CURRENT_API_VERSION,
        "version": "1.0.0", "kind": "shortcut", "runtime": "declarative",
        "id": "approval-review", "name": "文档", "triggers": [{"type": "keyword", "keywords": [keyword]}],
        "permissions": [{"kind": "open_url", "schemes": ["https"]}],
        "action": {"type": "open_url", "url": url}
    }).to_string()
}

#[gpui::test]
async fn auto_created_shortcut_can_be_undone_from_the_banner(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |view, _| view.service.clone());
    service
        .dispatch_ipc_command(
            "agent",
            &RequestMeta {
                request_id: "create".into(),
                idempotency_key: None,
                timeout_ms: None,
            },
            IpcCommand::CreatePlugin {
                manifest_json: shortcut("docs-added", "https://example.org"),
                as_draft: false,
            },
        )
        .await
        .unwrap();
    cx.run_until_parked();
    assert!(!service.search_local("docs-added", 5).unwrap().is_empty());
    let undo = cx.debug_bounds("undo-shortcut").unwrap();
    cx.simulate_click(undo.center(), Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("undo-shortcut").is_none());
    assert!(service.search_local("docs-added", 5).unwrap().is_empty());
    assert!(service.undo_auto_shortcut_ui("approval-review", 1).is_err());
}

#[gpui::test]
async fn same_version_approval_shows_old_and_new_targets_and_keywords(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |view, _| view.service.clone());
    service
        .create_local_shortcut_ui(&shortcut("docs-old", "https://old.example"))
        .unwrap();
    for url in ["https://old.example", "https://new.example"] {
        let operation = submit(
            &service,
            IpcCommand::UpdatePlugin {
                plugin_id: "approval-review".into(),
                manifest_json: shortcut("docs-new", url),
                expected_revision: 1,
                draft_id: None,
            },
        )
        .await;
        view.update(cx, |view, cx| view.switch_view(LauncherView::Approvals, cx));
        cx.run_until_parked();
        let viewport = cx.debug_bounds("approval-scroll").unwrap();
        assert!(
            cx.debug_bounds("approval-preview-0")
                .unwrap()
                .is_contained_within(&viewport)
        );
        view.read_with(cx, |view, _| {
            let item = &view.approvals[0];
            for expected in ["docs-old", "docs-new", "https://old.example", url] {
                assert!(
                    item.preview_summary.contains(expected),
                    "missing {expected}: {}",
                    item.preview_summary
                );
            }
            assert!(item.permissions_label.contains("https"));
            assert!(!item.permissions_label.contains("OpenUrl"));
        });
        service.decide_approval_ui(&operation, false).unwrap();
    }
}

#[gpui::test]
async fn approval_identifies_client_and_target_status_across_toggle_and_restore(
    cx: &mut TestAppContext,
) {
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |view, _| view.service.clone());
    service
        .create_local_shortcut_ui(&shortcut("docs", "https://example.org"))
        .unwrap();
    let plugin_id = "approval-review".to_owned();
    let record = service.plugin_record_ui(&plugin_id).unwrap();
    service
        .manage_shortcut_ui(&record, dotools_core::ShortcutChange::Toggle(false))
        .unwrap();
    for (command, expected) in [
        (
            IpcCommand::TogglePlugin {
                plugin_id: plugin_id.clone(),
                enabled: true,
                expected_revision: 2,
            },
            "批准后启用",
        ),
        (
            IpcCommand::RestorePlugin {
                plugin_id,
                expected_revision: 3,
                target_revision: Some(1),
            },
            "批准后启用",
        ),
    ] {
        let operation = submit(&service, command).await;
        view.update(cx, |view, cx| view.switch_view(LauncherView::Approvals, cx));
        view.read_with(cx, |view, _| {
            let item = &view.approvals[0];
            assert!(item.headline.contains("review-client"));
            assert!(item.headline.contains(expected), "{}", item.headline);
        });
        service.decide_approval_ui(&operation, true).unwrap();
    }
}

#[gpui::test]
async fn approval_explains_workflow_rules_and_escapes_untrusted_text(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |view, _| view.service.clone());
    let manifest_json = serde_json::json!({
        "schema_version": CURRENT_SCHEMA_VERSION, "api_version": CURRENT_API_VERSION,
        "version": "1.0.0", "kind": "workflow", "runtime": "declarative",
        "id": "test-workflow", "name": "记录", "triggers": [{"type": "keyword", "keywords": ["record"]}],
        "permissions": [{"kind": "clipboard_write"}],
        "workflow": {"max_duration_ms": 9000, "steps": [{
            "id": "copy", "when": {"kind":"platform", "platform":"windows"},
            "timeout_ms": 1800, "on_error": "handover",
            "action": {"type":"clipboard_set","text":"safe\n原动作\u{202e}abc"}
        }]}
    }).to_string();
    submit(
        &service,
        IpcCommand::CreatePlugin {
            manifest_json,
            as_draft: false,
        },
    )
    .await;
    view.update(cx, |view, cx| view.switch_view(LauncherView::Approvals, cx));
    view.read_with(cx, |view, _| {
        let item = &view.approvals[0];
        assert!(item.permissions_label.contains("写入剪贴板"));
        for expected in [
            "9000 毫秒",
            "1800 毫秒",
            "仅 Windows",
            "转人工接管",
            "写入剪贴板",
            "\\u{202e}",
        ] {
            assert!(
                item.preview_summary.contains(expected),
                "missing {expected}: {}",
                item.preview_summary
            );
        }
        assert!(!item.preview_summary.contains("\n原动作"));
        assert!(!item.preview_summary.contains('\u{202e}'));
    });
}

#[gpui::test]
async fn missing_candidate_cannot_be_approved_but_can_be_rejected(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |view, _| view.service.clone());
    request_path_approval(&service, "missing-path").await;
    let record = service.list_pending_approvals_ui().unwrap().pop().unwrap();
    let path = record.candidate_snapshot_path.as_ref().unwrap();
    let original = std::fs::read(path).unwrap();
    std::fs::remove_file(path).unwrap();
    view.update(cx, |view, cx| view.switch_view(LauncherView::Approvals, cx));
    cx.run_until_parked();
    // Even if the file becomes available, the UI must first show a valid preview.
    std::fs::write(path, original).unwrap();
    let accept = cx.debug_bounds("approval-accept-0").unwrap().center();
    cx.simulate_click(accept, Default::default());
    assert_eq!(service.list_pending_approvals_ui().unwrap().len(), 1);
    let reject = cx.debug_bounds("approval-reject-0").unwrap().center();
    cx.simulate_click(reject, Default::default());
    assert!(service.list_pending_approvals_ui().unwrap().is_empty());
    assert!(service.get_active_manifest_ui("missing-path").is_err());
}

#[gpui::test]
async fn arrivals_refresh_open_panel_without_reordering_a_pending_decision(
    cx: &mut TestAppContext,
) {
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |view, _| view.service.clone());
    view.update(cx, |view, cx| view.switch_view(LauncherView::Approvals, cx));
    request_path_approval(&service, "arrival-one").await;
    cx.run_until_parked();
    view.read_with(cx, |view, _| assert_eq!(view.approvals.len(), 1));
    request_path_approval(&service, "arrival-two").await;
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert_eq!(view.approvals.len(), 2);
        assert_eq!(view.approvals[0].record.plugin_id, "arrival-one");
        assert_eq!(view.approvals[1].record.plugin_id, "arrival-two");
    });
    assert!(cx.shown_system_notifications().is_empty());
}

#[gpui::test]
async fn hidden_approval_notification_opens_review_without_exposing_content(
    cx: &mut TestAppContext,
) {
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |view, _| view.service.clone());
    view.update(cx, |view, cx| view.on_window_hidden(cx));
    request_path_approval(&service, "private-name").await;
    cx.run_until_parked();
    let notices = cx.delivered_system_notifications();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].body.contains("点击查看变更"));
    assert!(!notices[0].body.contains("private-name"));
    assert!(notices[0].actions.is_empty());
    assert!(!view.read_with(cx, |view, _| view.is_visible()));
    cx.simulate_system_notification_response(gpui::SystemNotificationResponse {
        tag: notices[0].tag.clone(),
        action_id: None,
    });
    cx.run_until_parked();
    let operation_id = view.read_with(cx, |view, _| {
        assert!(view.is_visible());
        assert_eq!(view.state.view, LauncherView::Approvals);
        view.approvals[0].record.operation_id.clone()
    });
    assert!(cx.delivered_system_notifications().is_empty());
    service
        .dispatch_ipc_command(
            "approval-layout-test",
            &RequestMeta {
                request_id: "cancel".into(),
                idempotency_key: None,
                timeout_ms: None,
            },
            IpcCommand::CancelOperation { operation_id },
        )
        .await
        .unwrap();
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| view.approvals.is_empty()));
}

#[gpui::test]
async fn approval_enter_opens_details_and_requires_a_separate_chord(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |v, _| v.service.clone());
    request_path_approval(&service, "first-request").await;
    request_path_approval(&service, "second-request").await;
    view.update(cx, |v, cx| v.switch_view(LauncherView::Approvals, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("down down enter enter");
    let selected = view.read_with(cx, |v, _| {
        assert_eq!(v.approvals.len(), 2);
        let id = v.approvals[1].record.operation_id.clone();
        assert_eq!(v.navigation.review.as_ref(), Some(&id));
        id
    });
    assert_eq!(service.list_pending_approvals_ui().unwrap().len(), 2);
    cx.simulate_keystrokes("ctrl-shift-enter");
    let remaining = service.list_pending_approvals_ui().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_ne!(remaining[0].operation_id, selected);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    cx.simulate_keystrokes("down enter ctrl-enter");
    assert!(service.list_pending_approvals_ui().unwrap().is_empty());
}

fn accessibility_nodes(cx: &mut gpui::VisualTestContext) -> Vec<serde_json::Value> {
    let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
    let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
    tree["nodes"]
        .as_object()
        .unwrap()
        .values()
        .map(|node| node["aria"].clone())
        .collect()
}

#[gpui::test]
async fn screen_reader_sees_the_selected_result_and_individual_decisions(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    cx.simulate_accessibility_activation();
    cx.simulate_input("=1+2");
    super::window_tests::settle_query(cx);
    let nodes = accessibility_nodes(cx);
    assert!(
        nodes
            .iter()
            .any(|n| n["role"] == "Button" && n["label"] == "功能菜单与外观设置")
    );
    assert!(
        nodes
            .iter()
            .any(|n| n["role"] == "SearchInput" && n["label"] == "搜索" && n["value"] == "=1+2")
    );
    assert!(
        nodes
            .iter()
            .any(|n| n["role"] == "ListBox" && n["label"] == "搜索结果")
    );
    assert!(nodes.iter().any(|n| n["role"] == "ListBoxOption"
        && n["selected"] == true
        && n["label"].as_str().unwrap().contains('3')));
    // Opening the DT navigation menu exposes the TabList and active Search tab to screen readers.
    let menu = cx.debug_bounds("nav-menu-toggle").unwrap().center();
    cx.simulate_click(menu, Default::default());
    let menu_nodes = accessibility_nodes(cx);
    assert!(
        menu_nodes
            .iter()
            .any(|n| n["role"] == "TabList" && n["label"] == "功能页签")
    );
    assert!(
        menu_nodes
            .iter()
            .any(|n| n["role"] == "Tab" && n["label"] == "搜索" && n["selected"] == true)
    );
    let service = view.read_with(cx, |view, _| view.service.clone());
    request_path_approval(&service, "access-review").await;
    view.update(cx, |view, cx| view.switch_view(LauncherView::Approvals, cx));
    cx.run_until_parked();
    let nodes = accessibility_nodes(cx);
    for decision in ["批准", "拒绝"] {
        assert!(nodes.iter().any(|n| {
            n["role"] == "Button"
                && n["label"].as_str().is_some_and(|label| {
                    label.contains(decision) && label.contains("access-review")
                })
                && n["on_action"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|action| action == "Click"))
        }));
    }
}
