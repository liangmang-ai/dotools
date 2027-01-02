use super::{
    AppService,
    window_tests::{setup, wait_for},
};
use dotools_protocol::{DomainResult, ErrorCode, IpcCommand, IpcPayload, RequestMeta};
use gpui::{TestAppContext, VisualTestContext, px, size};

async fn history(service: &AppService, client: &str) -> DomainResult<IpcPayload> {
    service
        .dispatch_ipc_command(
            client,
            &RequestMeta {
                request_id: uuid::Uuid::new_v4().to_string(),
                timeout_ms: None,
                idempotency_key: None,
            },
            IpcCommand::ListRecentHistory { limit: None },
        )
        .await
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"));
    cx.simulate_click(bounds.center(), Default::default());
}

#[gpui::test]
async fn refresh_grant_and_revoke_enforce_history_for_only_one_client(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    // The real SQLite and client detection workers wake GPUI from Tokio threads.
    cx.executor().allow_parking();
    cx.simulate_resize(size(px(900.), px(1200.)));
    let service = launcher.read_with(cx, |view, _| view.service.clone());
    let denied = ErrorCode::PermissionDenied;
    assert_eq!(history(&service, "first").await.unwrap_err().code, denied);
    click(cx, "tab-mcp");
    wait_for(&launcher, cx, |view| view.mcp_grants.len() == 1);
    assert_eq!(history(&service, "second").await.unwrap_err().code, denied);
    assert!(cx.debug_bounds("mcp-grant-second-HistoryRead").is_none());
    click(cx, "mcp-refresh");
    wait_for(&launcher, cx, |view| view.mcp_grants.len() == 2);
    for enabled in [true, false] {
        click(cx, "mcp-grant-second-HistoryRead");
        wait_for(&launcher, cx, |view| {
            view.mcp_grant_in_flight == 0
                && view
                    .mcp_grants
                    .iter()
                    .any(|g| g.client_id == "second" && g.allow_history_read == enabled)
        });
        let result = history(&service, "second").await;
        if enabled {
            assert!(matches!(result, Ok(IpcPayload::History { .. })));
        } else {
            assert_eq!(result.unwrap_err().code, denied);
        }
        assert_eq!(history(&service, "first").await.unwrap_err().code, denied);
    }
}

#[gpui::test]
async fn clipboard_and_file_grants_are_independent_and_reversible(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.executor().allow_parking();
    cx.simulate_resize(size(px(900.), px(1200.)));
    let service = launcher.read_with(cx, |view, _| view.service.clone());
    history(&service, "client").await.unwrap_err();
    click(cx, "tab-mcp");
    wait_for(&launcher, cx, |view| view.mcp_grants.len() == 1);
    let mut expected = dotools_protocol::ClientPrivacyGrants::conservative_default("client");
    for enabled in [true, false] {
        for (selector, field) in [
            (
                "mcp-grant-client-ClipboardRead",
                super::ClientGrantField::ClipboardRead,
            ),
            (
                "mcp-grant-client-ClipboardWrite",
                super::ClientGrantField::ClipboardWrite,
            ),
            (
                "mcp-grant-client-SearchFiles",
                super::ClientGrantField::SearchFiles,
            ),
        ] {
            click(cx, selector);
            wait_for(&launcher, cx, |view| view.mcp_grant_in_flight == 0);
            field.set(&mut expected, enabled);
            assert_eq!(
                service.list_mcp_client_grants_ui().unwrap(),
                [expected.clone()]
            );
        }
    }
}
