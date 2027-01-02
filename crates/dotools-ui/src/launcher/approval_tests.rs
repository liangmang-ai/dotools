use super::{AppService, LauncherView, window_tests::setup};
use dotools_protocol::{
    CURRENT_API_VERSION, CURRENT_SCHEMA_VERSION, IpcCommand, IpcPayload, RequestMeta,
};
use gpui::{ScrollDelta, ScrollEvent, TestAppContext, point, px, size};

async fn request_path_approval(service: &AppService, id: &str) {
    let root = std::env::temp_dir();
    let manifest_json = serde_json::json!({
        "schema_version": CURRENT_SCHEMA_VERSION, "api_version": CURRENT_API_VERSION,
        "version": "1.0.0", "kind": "shortcut", "runtime": "declarative",
        "id": id, "name": id, "triggers": [{"type": "keyword", "keywords": [id]}],
        "permissions": [{"kind": "open_path", "allowed_roots": [root]}],
        "action": {"type": "open_path", "path": root.join("w".repeat(220))}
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
    request_path_approval(&service, "oversized").await;
    view.update(cx, |view, cx| {
        view.switch_view(LauncherView::Approvals, cx);
        view.approvals[0].preview_summary = "a".repeat(4000);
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
