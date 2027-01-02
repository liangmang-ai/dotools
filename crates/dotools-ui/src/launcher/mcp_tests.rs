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
    if selector.starts_with("tab-")
        && cx.debug_bounds(selector).is_none()
        && let Some(toggle) = cx.debug_bounds("nav-menu-toggle")
    {
        cx.simulate_click(toggle.center(), Default::default());
    }
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"));
    cx.simulate_click(bounds.center(), Default::default());
}

#[gpui::test]
async fn refresh_grant_and_revoke_enforce_history_for_only_one_client(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    crate::i18n::apply(crate::i18n::Language::English);
    // The real SQLite and client detection workers wake GPUI from Tokio threads.
    cx.executor().allow_parking();
    cx.simulate_resize(size(px(900.), px(1200.)));
    let service = launcher.read_with(cx, |view, _| view.service.clone());
    let denied = ErrorCode::PermissionDenied;
    assert_eq!(history(&service, "first").await.unwrap_err().code, denied);
    click(cx, "tab-settings");
    assert!(cx.debug_bounds("launcher-input").is_none());
    assert!(cx.debug_bounds("hotkey-input").is_some());
    wait_for(&launcher, cx, |view| view.mcp.grants.len() == 1);
    assert_eq!(history(&service, "second").await.unwrap_err().code, denied);
    assert!(cx.debug_bounds("mcp-grant-second-HistoryRead").is_none());
    click(cx, "mcp-refresh");
    wait_for(&launcher, cx, |view| view.mcp.grants.len() == 2);
    for enabled in [true, false] {
        click(cx, "mcp-grant-second-HistoryRead");
        wait_for(&launcher, cx, |view| {
            view.mcp.grant_in_flight == 0
                && view.mcp.grants.iter().any(|g| {
                    g.grants.client_id == "second" && g.grants.allow_history_read == enabled
                })
        });
        let status = if enabled { "Enabled" } else { "Disabled" };
        assert_eq!(
            launcher.read_with(cx, |v, _| v.state.status_message.clone()),
            Some(format!("Read history and pins for `second` · {status}"))
        );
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
    click(cx, "tab-settings");
    wait_for(&launcher, cx, |view| view.mcp.grants.len() == 1);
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
            (
                "mcp-grant-client-ManualPluginWrite",
                super::ClientGrantField::ManualPluginWrite,
            ),
        ] {
            click(cx, selector);
            wait_for(&launcher, cx, |view| view.mcp.grant_in_flight == 0);
            field.set(&mut expected, enabled);
            assert_eq!(
                service.list_mcp_client_grants_ui().unwrap(),
                [expected.clone()]
            );
        }
    }
}

#[gpui::test]
fn self_reported_names_keep_host_ids_and_connection_times_separate(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.executor().allow_parking();
    cx.simulate_resize(size(px(900.), px(1200.)));
    let service = launcher.read_with(cx, |view, _| view.service.clone());
    for (id, name) in [
        ("mcp-01", "codex"),
        ("mcp-02", "cursor"),
        ("mcp-03", "other\u{202e}」"),
    ] {
        super::window_tests::fixture_storage(cx)
            .record_mcp_connection(id, name)
            .unwrap();
    }
    super::window_tests::fixture_storage(cx)
        .get_or_create_client_grants("mcp-04")
        .unwrap();
    click(cx, "tab-settings");
    wait_for(&launcher, cx, |view| view.mcp.grants.len() == 4);
    launcher.read_with(cx, |view, _| {
        for (row, expected) in
            view.mcp
                .grants
                .iter()
                .zip(["Codex", "Cursor", r"other\u{202e}\」", "未知"])
        {
            let (label, connection) = super::mcp::mcp_client_heading(row);
            assert!(label.contains(expected), "{label}");
            assert!(connection.starts_with(&row.grants.client_id));
            if row.display_label.is_some() {
                assert!(label.contains("自报"));
                assert!(!connection.contains("未知"));
            } else {
                assert!(connection.contains("未知"));
            }
        }
    });
    click(cx, "mcp-grant-mcp-02-HistoryRead");
    wait_for(&launcher, cx, |view| view.mcp.grant_in_flight == 0);
    let list = service.list_mcp_client_access_ui().unwrap();
    assert_eq!(list[1].display_label.as_deref(), Some("cursor"));
    assert!(list[1].grants.allow_history_read);
    assert!(!list[0].grants.allow_history_read);
}

#[gpui::test]
fn long_config_paths_and_many_clients_keep_mcp_controls_reachable(cx: &mut TestAppContext) {
    check_mcp_controls(cx);
}

#[gpui::test]
fn english_mcp_buttons_fit_beside_long_config_paths(cx: &mut TestAppContext) {
    crate::i18n::apply(crate::i18n::Language::English);
    check_mcp_controls(cx);
}

fn check_mcp_controls(cx: &mut TestAppContext) {
    use super::{
        LauncherView, McpClientAccess, McpClientInstallState, McpClientStatus, McpClientTarget,
    };
    use gpui::{ScrollDelta, ScrollEvent, point};

    let (launcher, cx) = setup(cx);
    cx.simulate_resize(size(px(720.), px(480.)));
    launcher.update(cx, |view, cx| {
        // Synthetic paths only. Never modify any installed AI client.
        view.state.view = LauncherView::Settings;
        view.restore_tab_input(cx);
        view.mcp.guard.enforced_by_env = true;
        view.mcp.clients = vec![McpClientStatus {
            target: McpClientTarget::ClaudeDesktop,
            display_name: "Claude Desktop".into(),
            config_path: format!(
                "/Users/{}/Library/Application Support/Claude/claude_desktop_config.json",
                "long-user".repeat(25)
            ),
            binary_path: String::new(),
            state: McpClientInstallState::Configured,
            directory_present: true,
            client_found: true,
            preflight: dotools_core::McpConfigPreflight::Ready,
            needs_identity_slot: false,
            snippet: String::new(),
        }];
        view.mcp.grants = (0..12)
            .map(|idx| McpClientAccess {
                grants: dotools_protocol::ClientPrivacyGrants::conservative_default(format!(
                    "mcp-{idx:016}"
                )),
                display_label: Some("long-label".repeat(25)),
                paired_with: None,
                last_seen_at: Some(chrono::Utc::now()),
            })
            .collect();
        cx.notify();
    });
    cx.run_until_parked();
    let viewport = cx.debug_bounds("settings-scroll").unwrap();
    let footer = cx.debug_bounds("status-bar").unwrap();
    assert!(viewport.bottom() <= footer.top() && footer.bottom() <= px(480.));
    let path = cx.debug_bounds("mcp-path-0").unwrap();
    let install = cx.debug_bounds("mcp-install-0").unwrap();
    let copy = cx.debug_bounds("mcp-copy-0").unwrap();
    let remove = cx.debug_bounds("mcp-remove-0").unwrap();
    for bounds in [
        cx.debug_bounds("mcp-ro-toggle").unwrap(),
        cx.debug_bounds("mcp-credential-0").unwrap(),
        path,
        install,
        copy,
        remove,
    ] {
        assert!(
            !bounds.is_empty()
                && bounds.right() <= px(720.)
                && bounds.is_contained_within(&viewport),
            "{bounds:?} outside {viewport:?}"
        );
    }
    assert!(
        path.right() < install.left()
            && install.right() < copy.left()
            && copy.right() < remove.left()
    );
    assert!(path.size.height <= px(24.), "{path:?}");
    assert!(cx.debug_bounds("mcp-identity-update-0").is_none());

    click(cx, "mcp-remove-0");
    assert!(launcher.read_with(cx, |view, _| matches!(&view.pending_removal, Some(super::Removal::Mcp { options, .. }) if !options.delete_backups)));
    assert!(launcher.read_with(cx, |view, _| matches!(&view.pending_removal, Some(super::Removal::Mcp { options, .. }) if !options.forget_identity)));
    click(cx, "remove-mcp-identity");
    assert!(launcher.read_with(cx, |view, _| matches!(&view.pending_removal, Some(super::Removal::Mcp { options, .. }) if options.forget_identity && !options.delete_backups)));
    click(cx, "remove-mcp-backups");
    assert!(launcher.read_with(cx, |view, _| matches!(&view.pending_removal, Some(super::Removal::Mcp { options, .. }) if options.delete_backups)));
    click(cx, "removal-cancel");
    assert!(launcher.read_with(cx, |view, _| view.pending_removal.is_none()));
    // Inject probe responses. A settings test must never open a real vault.
    cx.executor().allow_parking();
    cx.simulate_accessibility_activation();
    let target = McpClientTarget::ClaudeDesktop;
    for (answer, expected) in [
        (Ok(true), crate::messages::vault_available()),
        (Ok(false), crate::messages::vault_missing()),
        (
            Err(dotools_protocol::DomainError::new(
                ErrorCode::CredentialUnavailable,
                "denied",
            )),
            crate::messages::vault_unavailable(),
        ),
    ] {
        launcher.update(cx, |view, cx| {
            view.check_mcp_credential(target, std::future::ready(answer), cx);
        });
        wait_for(&launcher, cx, |view| {
            !view.mcp.busy_targets.contains(&target)
        });
        let nodes = super::window_tests::accessibility_nodes(cx);
        let label = format!("{expected} Claude Desktop");
        assert!(nodes.iter().any(|node| node["label"] == label), "{label}");
        assert!(
            cx.debug_bounds("mcp-credential-0")
                .unwrap()
                .is_contained_within(&viewport)
        );
    }
    launcher.update(cx, |view, cx| {
        view.state.status_message = None;
        cx.notify();
    });
    cx.run_until_parked();

    // A legacy client must show why updating is useful without obscuring
    // the existing update control, including for screen-reader users.
    launcher.update(cx, |view, cx| {
        let client = &mut view.mcp.clients[0];
        client.state = McpClientInstallState::NeedsUpdate;
        client.needs_identity_slot = true;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("mcp-credential-0").is_none());
    let hint = cx.debug_bounds("mcp-identity-update-0").unwrap();
    let update = cx.debug_bounds("mcp-install-0").unwrap();
    assert!(
        hint.is_contained_within(&viewport) && hint.right() < update.left(),
        "hint {hint:?}, update {update:?}, viewport {viewport:?}"
    );
    assert!(update.is_contained_within(&viewport));
    let updated_path = cx.debug_bounds("mcp-path-0").unwrap();
    assert!(
        updated_path.is_contained_within(&viewport),
        "updated path {updated_path:?}"
    );
    let nodes = super::window_tests::accessibility_nodes(cx);
    let label = format!("{} Claude Desktop", crate::messages::update_config());
    let description = format!(
        "{} · {}",
        crate::messages::needs_update(),
        crate::messages::identity_update_hint(),
    );
    assert!(
        nodes
            .iter()
            .any(|node| node["label"] == label && node["description"] == description)
    );

    launcher.update(cx, |view, cx| {
        let client = &mut view.mcp.clients[0];
        client.state = McpClientInstallState::NotDetected;
        client.client_found = false;
        client.needs_identity_slot = false;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("mcp-install-0").is_none());
    assert!(cx.debug_bounds("mcp-copy-0").is_some());
    assert!(cx.debug_bounds("mcp-manual").is_some());
    launcher.update(cx, |view, cx| {
        let client = &mut view.mcp.clients[0];
        client.client_found = true;
        client.preflight = dotools_core::McpConfigPreflight::UnsafePath;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("mcp-install-0").is_none());
    assert!(cx.debug_bounds("mcp-preflight-0").is_some());
    cx.simulate_event(ScrollEvent {
        position: viewport.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-5000.))),
        ..Default::default()
    });
    let last = cx
        .debug_bounds("mcp-grant-mcp-0000000000000011-SearchFiles")
        .unwrap();
    assert!(
        last.is_contained_within(&viewport),
        "{last:?} outside {viewport:?}"
    );
    assert_eq!(cx.debug_bounds("status-bar").unwrap(), footer);
}

#[gpui::test]
fn pairing_requires_confirmation_and_can_be_revoked(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.executor().allow_parking();
    cx.simulate_resize(size(px(950.), px(1400.)));
    let storage = super::window_tests::fixture_storage(cx);
    for id in ["mcp-old", "mcp-new"] {
        storage.record_mcp_connection(id, "codex").unwrap();
    }
    click(cx, "tab-settings");
    wait_for(&launcher, cx, |view| view.mcp.grants.len() == 2);
    click(cx, "mcp-pair-mcp-new");
    cx.run_until_parked();
    assert_eq!(storage.mcp_identity("mcp-new").unwrap(), "mcp-new");
    click(cx, "mcp-confirm-mcp-new-mcp-old");
    wait_for(&launcher, cx, |view| {
        view.mcp.grants[0].paired_with.is_some()
    });
    assert_eq!(storage.mcp_identity("mcp-new").unwrap(), "mcp-old");
    assert!(cx.debug_bounds("mcp-grant-mcp-new-HistoryRead").is_none());
    assert!(cx.debug_bounds("mcp-grant-mcp-old-HistoryRead").is_some());
    click(cx, "mcp-unpair-mcp-new");
    wait_for(&launcher, cx, |view| {
        view.mcp.grants[0].paired_with.is_none()
    });
    assert_eq!(storage.mcp_identity("mcp-new").unwrap(), "mcp-new");
}

#[gpui::test]
fn unlabelled_legacy_link_shows_both_ids_and_requires_confirmation(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.executor().allow_parking();
    cx.simulate_resize(size(px(950.), px(1400.)));
    let storage = super::window_tests::fixture_storage(cx);
    cx.simulate_accessibility_activation();
    storage.get_or_create_client_grants("mcp-legacy").unwrap();
    storage.record_mcp_connection("mcp-new", "codex").unwrap();
    click(cx, "tab-settings");
    wait_for(&launcher, cx, |view| view.mcp.grants.len() == 2);
    assert!(cx.debug_bounds("mcp-pair-mcp-legacy").is_none());
    click(cx, "mcp-pair-mcp-new");
    cx.run_until_parked();
    assert_eq!(storage.mcp_identity("mcp-new").unwrap(), "mcp-new");
    let warning = crate::messages::confirm_legacy_link("mcp-new", "mcp-legacy");
    assert!(
        super::window_tests::accessibility_nodes(cx)
            .iter()
            .any(|node| node["label"] == warning)
    );
    click(cx, "mcp-confirm-mcp-new-mcp-legacy");
    wait_for(&launcher, cx, |view| {
        view.mcp.grants[1].paired_with.is_some()
    });
    assert_eq!(storage.mcp_identity("mcp-new").unwrap(), "mcp-legacy");
}
