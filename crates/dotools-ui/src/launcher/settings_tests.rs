use super::home_tests::click;
use super::window_tests::{accessibility_nodes, settle_query, setup, wait_for};
use dotools_protocol::{CURRENT_API_VERSION, CURRENT_SCHEMA_VERSION, IpcCommand, RequestMeta};
use gpui::{ScrollDelta, ScrollEvent, TestAppContext, point, px};

fn shortcut(keyword: &str, url: &str) -> String {
    serde_json::json!({
        "schema_version": CURRENT_SCHEMA_VERSION, "api_version": CURRENT_API_VERSION,
        "version": "1.0.0", "kind": "shortcut", "runtime": "declarative",
        "id": "docs-shortcut", "name": "文档", "triggers": [{"type": "keyword", "keywords": [keyword]}],
        "permissions": [{"kind": "open_url", "schemes": ["https"]}],
        "action": {"type": "open_url", "url": url}
    }).to_string()
}

#[gpui::test]
fn english_shortcut_status_actions_and_review_are_distinct(cx: &mut TestAppContext) {
    use crate::i18n::{self, Language};
    let (view, cx) = setup(cx);
    cx.simulate_accessibility_activation();
    i18n::apply(Language::English);
    view.update(cx, |view, cx| {
        let mut manifest: serde_json::Value =
            serde_json::from_str(&shortcut("docs", "https://example.org")).unwrap();
        manifest["name"] = serde_json::json!(r#"Docs "link""#);
        manifest["triggers"][0]["keywords"] = serde_json::json!(["docs", "docs2"]);
        manifest["permissions"] =
            serde_json::json!([{"kind":"open_url","schemes":["https"]},{"kind":"notify"}]);
        view.service
            .create_local_shortcut_ui(&manifest.to_string())
            .unwrap();
        view.switch_view(super::LauncherView::Shortcuts, cx);
    });
    fn labels(cx: &mut gpui::VisualTestContext) -> String {
        let nodes = accessibility_nodes(cx);
        let text = nodes
            .iter()
            .filter_map(|node| node["label"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !text
                .chars()
                .any(|c| matches!(c, '\u{4e00}'..='\u{9fff}' | '「' | '」' | '、' | '；')),
            "{text}"
        );
        text
    }
    let list = labels(cx);
    assert!(
        list.contains(" · Enabled · ") && list.lines().any(|s| s == "Disable"),
        "{list}"
    );
    click(cx, "delete-0");
    let details = labels(cx);
    assert!(
        details.contains(r#""docs", "docs2""#) && details.contains(r#""Docs \"link\"""#),
        "{details}"
    );
    click(cx, "confirm-change");
    wait_for(&view, cx, |v| !v.shortcuts.busy);
    click(cx, "manage-trash");
    click(cx, "history-0");
    click(cx, "restore-1");
    let restore = labels(cx);
    assert!(restore.contains("as a new revision · Enabled"), "{restore}");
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
    assert!(cx.delivered_system_notifications().is_empty());
    let undo = cx.debug_bounds("undo-shortcut").unwrap();
    cx.simulate_click(undo.center(), Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("undo-shortcut").is_none());
    assert!(service.search_local("docs-added", 5).unwrap().is_empty());
    assert!(service.undo_auto_shortcut_ui("docs-shortcut", 1).is_err());
}

#[gpui::test]
async fn authorized_ai_changes_have_a_visible_revision_bound_undo(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |view, _| view.service.clone());
    let original = service
        .create_local_shortcut_ui(&shortcut("original", "https://example.org"))
        .unwrap();
    let meta = RequestMeta {
        request_id: "edit".into(),
        idempotency_key: None,
        timeout_ms: None,
    };
    let update = || IpcCommand::UpdatePlugin {
        plugin_id: original.id.clone(),
        manifest_json: shortcut("changed", "https://example.net"),
        expected_revision: 1,
        draft_id: None,
    };
    assert!(
        service
            .dispatch_ipc_command("writer", &meta, update())
            .await
            .is_err()
    );
    service
        .update_client_grant_field_ui("writer", super::ClientGrantField::ManualPluginWrite, true)
        .unwrap();
    service
        .dispatch_ipc_command("writer", &meta, update())
        .await
        .unwrap();
    cx.run_until_parked();
    assert!(
        service
            .search_local("changed", 5)
            .unwrap()
            .iter()
            .any(|i| i.subtitle.as_deref().is_some_and(|s| s.starts_with("AI")))
    );
    assert!(view.read_with(cx, |v, _| v.new_shortcut.as_ref().unwrap().modified_by_ai));
    click(cx, "undo-shortcut");
    let restored = service.plugin_record_ui(&original.id).unwrap();
    assert_eq!(restored.content_hash, original.content_hash);
    assert_eq!(restored.active_revision, 3);
    assert!(!restored.modified_by_ai);
    service
        .dispatch_ipc_command(
            "writer",
            &meta,
            IpcCommand::DeletePlugin {
                plugin_id: original.id.clone(),
                expected_revision: 3,
            },
        )
        .await
        .unwrap();
    cx.run_until_parked();
    assert!(service.search_local("original", 5).unwrap().is_empty());
    click(cx, "undo-shortcut");
    assert_eq!(
        service.plugin_record_ui(&original.id).unwrap().status,
        dotools_protocol::PluginStatus::Active
    );
}

#[test]
fn plugin_preflight_explains_unavailable_triggers_and_offline_js_before_saving() {
    let mut m = dotools_protocol::parse_strict_plugin_str(include_str!(
        "../../../../examples/plugins/temperature-converter/plugin.json"
    ))
    .unwrap();
    let summary = super::plugin_details::describe(None, &m);
    assert!(
        summary.contains("本机无法激活")
            && summary.contains("dotools-plugin-worker")
            && summary.contains("未试跑")
    );
    m = dotools_protocol::parse_strict_plugin_str(include_str!(
        "../../../../examples/plugins/dotools-repo/plugin.json"
    ))
    .unwrap();
    m.triggers.push(dotools_protocol::TriggerSpec::Regex {
        pattern: "^abc$".into(),
    });
    let summary = super::plugin_details::preflight_summary(&m);
    assert!(
        summary.contains("keyword 可用")
            && summary.contains("regex 不可用")
            && summary.contains("关键词或前缀"),
        "{summary}"
    );
}

#[test]
fn workflow_preview_explains_rules_and_escapes_untrusted_text() {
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
    let manifest = serde_json::from_str(&manifest_json).unwrap();
    let summary = super::plugin_details::describe(None, &manifest);
    assert!(super::plugin_details::permissions(&manifest).contains("写入剪贴板"));
    for expected in [
        "9000 毫秒",
        "1800 毫秒",
        "仅 Windows",
        "转人工接管",
        "写入剪贴板",
        "\\u{202e}",
    ] {
        assert!(
            summary.contains(expected),
            "missing {expected}: {}",
            summary
        );
    }
    assert!(!summary.contains("\n原动作"));
    assert!(!summary.contains('\u{202e}'));
}

#[gpui::test]
fn screen_reader_sees_the_selected_result_and_settings_tab(cx: &mut TestAppContext) {
    let (_view, cx) = setup(cx);
    cx.simulate_accessibility_activation();
    cx.simulate_input("=1+2");
    settle_query(cx);
    let nodes = accessibility_nodes(cx);
    assert!(
        nodes
            .iter()
            .any(|n| n["role"] == "Button" && n["label"] == "功能菜单与设置")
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
    // Opening the grid menu exposes the TabList and active Search tab to screen readers.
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
    assert!(
        menu_nodes
            .iter()
            .any(|n| n["role"] == "Tab" && n["label"] == "设置")
    );
    assert!(
        menu_nodes
            .iter()
            .filter(|n| n["role"] == "Tab")
            .all(|n| !matches!(n["label"].as_str(), Some("审批" | "诊断" | "MCP")))
    );
}

#[gpui::test]
fn settings_replaces_approval_mcp_and_diagnostics_tabs(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.executor().allow_parking();
    cx.simulate_accessibility_activation();
    click(cx, "nav-menu-toggle");
    for removed in ["tab-approvals", "tab-mcp", "tab-diag"] {
        assert!(cx.debug_bounds(removed).is_none(), "obsolete tab {removed}");
    }
    click(cx, "tab-settings");
    for selector in [
        "hotkey-input",
        "theme-light",
        "mcp-ro-toggle",
        "mcp-refresh",
        "toggle-status",
    ] {
        assert!(cx.debug_bounds(selector).is_some(), "missing {selector}");
    }
    assert!(cx.debug_bounds("settings-status").is_none());
    let viewport = cx.debug_bounds("settings-scroll").unwrap();
    cx.simulate_event(ScrollEvent {
        position: viewport.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-5000.))),
        ..Default::default()
    });
    assert!(
        cx.debug_bounds("toggle-status")
            .unwrap()
            .is_contained_within(&viewport)
    );
    click(cx, "toggle-status");
    wait_for(&launcher, cx, |v| v.diagnostics.is_some());
    assert!(cx.debug_bounds("settings-status").is_some());
    assert!(cx.debug_bounds("process-snapshot").is_some());
    assert!(cx.debug_bounds("refresh-processes").is_some());
    assert!(
        cx.debug_bounds("copy-build")
            .unwrap()
            .is_contained_within(&viewport)
    );
    click(cx, "copy-build");
    let copied = cx.read(|app| app.read_from_clipboard().unwrap().text().unwrap());
    assert!(copied.contains(crate::BUILD_VERSION));
    assert!(!copied.contains(['/', '\\']));
    click(cx, "toggle-status");
    assert!(cx.debug_bounds("settings-status").is_none());
    assert!(
        cx.debug_bounds("toggle-status")
            .unwrap()
            .is_contained_within(&viewport)
    );
    cx.simulate_keystrokes("escape ctrl-shift-tab");
    assert!(cx.debug_bounds("settings-status").is_none());
    assert!(cx.debug_bounds("hotkey-input").is_some());
}

#[gpui::test]
fn settings_can_enable_and_disable_mcp_read_only(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.executor().allow_parking();
    click(cx, "tab-settings");
    let current = launcher.read_with(cx, |v, _| v.service.mcp_write_guard());
    if current.enforced_by_env {
        click(cx, "mcp-ro-toggle");
        assert!(launcher.read_with(cx, |v, _| v.service.mcp_write_guard().read_only));
        return;
    }
    for expected in [!current.read_only, current.read_only] {
        click(cx, "mcp-ro-toggle");
        wait_for(&launcher, cx, |v| v.mcp.guard_in_flight == 0);
        launcher.read_with(cx, |v, _| {
            assert_eq!(v.mcp.guard.read_only, expected);
            assert_eq!(v.service.persisted_mcp_read_only(), expected);
        });
    }
}

#[gpui::test]
fn language_changes_live_across_views_and_survives_reload(cx: &mut TestAppContext) {
    use crate::i18n::{self, Language};
    let (launcher, cx) = setup(cx);
    cx.executor().allow_parking();
    cx.simulate_accessibility_activation();
    let service = launcher.read_with(cx, |view, _| view.service.clone());
    assert_eq!(i18n::saved(&service), Language::System);
    click(cx, "tab-shortcut");
    cx.simulate_input("Sample");
    click(cx, "tab-settings");
    click(cx, "language-en");
    assert!(i18n::english());
    assert_eq!(
        service.launcher_language_ui().unwrap().as_deref(),
        Some("en-US")
    );
    assert!(service.set_launcher_language_ui("bad").is_err());
    i18n::apply(Language::Chinese);
    i18n::load(&service);
    assert!(i18n::english());
    let viewport = cx.debug_bounds("settings-scroll").unwrap();
    for selector in [
        "theme-light",
        "language-system",
        "language-zh",
        "language-en",
        "hotkey-input",
    ] {
        let button = cx.debug_bounds(selector).unwrap();
        assert!(
            button.is_contained_within(&viewport),
            "{selector}: {button:?} in {viewport:?}"
        );
    }
    let nodes = accessibility_nodes(cx);
    for label in ["Launcher hotkey", "English", "Sections"] {
        assert!(nodes.iter().any(|n| n["label"] == label), "{label}");
    }
    for tab in [
        "tab-reminders",
        "tab-clipboard",
        "tab-shortcut",
        "tab-search",
    ] {
        click(cx, tab);
        let nodes = accessibility_nodes(cx);
        for node in &nodes {
            if let Some(label) = node["label"].as_str() {
                assert!(
                    !label
                        .chars()
                        .any(|c| ('\u{3400}'..='\u{9fff}').contains(&c)),
                    "untranslated accessibility label on {tab}: {label}"
                );
            }
        }
        if tab == "tab-search" {
            assert!(
                nodes
                    .iter()
                    .any(|n| n["label"] == "Navigation and settings")
            );
        }
        if tab == "tab-shortcut" {
            launcher.read_with(cx, |view, _| {
                assert_eq!(view.state.shortcut_form.name, "Sample")
            });
            assert!(nodes.iter().any(|n| n["label"] == "Shortcut name"));
        }
    }
    assert!(
        accessibility_nodes(cx)
            .iter()
            .any(|n| n["role"] == "SearchInput" && n["label"] == "Search")
    );
    click(cx, "tab-settings");
    click(cx, "language-system");
    assert_eq!(i18n::saved(&service), Language::System);
    click(cx, "language-zh");
    assert!(!i18n::english());
    assert_eq!(i18n::saved(&service), Language::Chinese);
    assert!(
        accessibility_nodes(cx)
            .iter()
            .any(|n| n["label"] == "启动热键")
    );
}

#[gpui::test]
fn changing_language_refreshes_login_errors_and_long_footer_messages(cx: &mut TestAppContext) {
    use crate::login::LoginState;
    let (launcher, cx) = setup(cx);
    cx.executor().allow_parking();
    click(cx, "tab-settings");
    click(cx, "language-en");
    launcher.read_with(cx, |view, _| {
        assert_eq!(
            view.login_state,
            LoginState::Unavailable("Login items unavailable")
        );
    });
    click(cx, "tab-clipboard");
    click(cx, "cb-toggle");
    launcher.read_with(cx, |view, _| {
        assert_eq!(
            view.state.status_message.as_deref(),
            Some(crate::messages::clipboard_enabled())
        );
    });
    let footer = cx.debug_bounds("status-bar").unwrap();
    let message = cx.debug_bounds("footer-message").unwrap();
    let keys = cx.debug_bounds("footer-keys").unwrap();
    assert!(message.is_contained_within(&footer) && keys.is_contained_within(&footer));
    assert!(
        message.size.width >= px(680.) && message.bottom() <= keys.top(),
        "{message:?} vs {keys:?}"
    );
    assert!(footer.right() <= px(720.) && footer.bottom() <= px(480.));
    click(cx, "tab-settings");
    let previous = launcher.update(cx, |view, _| {
        view.reminder_page
            .info
            .insert("a".into(), "Tomorrow".into());
        view.reminder_page.refresh
    });
    click(cx, "language-zh");
    launcher.read_with(cx, |view, _| {
        assert!(view.reminder_page.info.is_empty());
        assert_ne!(previous, view.reminder_page.refresh);
        assert_eq!(view.login_state, LoginState::Unavailable("登录项不可用"));
    });
}

#[test]
fn localized_builtin_hints_keep_approximate_results_distinct() {
    use super::search::search_subtitle;
    use crate::i18n::{self, Language};
    let item = |query| dotools_core::evaluate_instant_builtins(query).remove(0);
    let approx = item("=1/3");
    let exact = item("=1/2");
    let now = item("now");
    for (mode, marker, local) in [
        (Language::English, "Approximate", "Local"),
        (Language::Chinese, "近似值", "本地"),
    ] {
        i18n::apply(mode);
        assert!(search_subtitle(&approx).contains(marker));
        assert!(!search_subtitle(&exact).contains(marker));
        let clock = search_subtitle(&now);
        assert!(clock.contains(local) && clock.contains("UTC"), "{clock}");
    }
}

#[test]
fn run_history_localizes_operation_and_step_statuses() {
    use crate::i18n::{self, Language};
    use dotools_protocol::{
        ErrorCode, ExecutionOutcome, OperationRecord, OperationStatus, WorkflowStepResult,
    };
    let now = chrono::Utc::now();
    let run = OperationRecord {
        operation_id: "op".into(),
        client_id: "client".into(),
        kind: "run_plugin:task".into(),
        status: OperationStatus::HandoverRequired,
        summary: None,
        result_json: None,
        steps: vec![
            WorkflowStepResult {
                step_id: "copy".into(),
                attempts: 1,
                outcome: Some(ExecutionOutcome::Succeeded),
                error_code: None,
            },
            WorkflowStepResult {
                step_id: "send".into(),
                attempts: 2,
                outcome: Some(ExecutionOutcome::Failed),
                error_code: Some(ErrorCode::PermissionDenied),
            },
        ],
        error: None,
        created_at: now,
        updated_at: now,
    };
    for (mode, expected) in [
        (
            Language::English,
            ["User action required", "Succeeded", "Access denied"],
        ),
        (Language::Chinese, ["需手动处理", "已成功", "权限不足"]),
    ] {
        i18n::apply(mode);
        let history = super::settings::run_summary(&run);
        for marker in expected {
            assert!(history.contains(marker), "{history}");
        }
    }
}

#[gpui::test]
async fn handover_feedback_wraps_stays_accessible_and_survives_in_local_history(
    cx: &mut TestAppContext,
) {
    let (view, cx) = setup(cx);
    cx.simulate_accessibility_activation();
    let service = view.read_with(cx, |view, _| view.service.clone());
    let detail = format!(
        "{}\n确认完成后提交。",
        "请先打开本地文件并核对内容。".repeat(8)
    );
    let manifest = serde_json::json!({
        "schema_version": CURRENT_SCHEMA_VERSION, "api_version": CURRENT_API_VERSION,
        "version": "1", "kind": "workflow", "runtime": "declarative",
        "id": "handover", "name": "核对", "triggers": [{"type":"keyword","keywords":["verify"]}],
        "permissions": [],
        "workflow": {"steps": [{"id":"ask","action":{"type":"prompt_handover","message":detail}}]}
    });
    service
        .dispatch_ipc_command(
            "agent",
            &RequestMeta {
                request_id: "create".into(),
                idempotency_key: None,
                timeout_ms: None,
            },
            IpcCommand::CreatePlugin {
                manifest_json: manifest.to_string(),
                as_draft: false,
            },
        )
        .await
        .unwrap();
    cx.simulate_input("verify");
    settle_query(cx);
    cx.simulate_keystrokes("enter");
    wait_for(&view, cx, |v| {
        v.state
            .status_message
            .as_ref()
            .is_some_and(|s| s.contains(&detail))
    });
    let message = cx.debug_bounds("search-feedback").unwrap();
    assert!(
        message.size.height > px(32.),
        "one-line feedback: {message:?}"
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(10));
    cx.run_until_parked();
    assert!(
        accessibility_nodes(cx)
            .iter()
            .any(|n| n["role"] == "Alert"
                && n["label"].as_str().is_some_and(|s| s.contains(&detail)))
    );
    click(cx, "dismiss-feedback");
    assert!(cx.debug_bounds("search-feedback").is_none());
    assert!(
        super::settings::run_summary(&service.recent_plugin_runs_ui().unwrap()[0])
            .contains(&detail)
    );
}

#[gpui::test]
fn failed_search_feedback_stays_until_a_new_query(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    view.update(cx, |v, cx| {
        v.show_success("done".into(), cx);
        v.state.status_message = Some(crate::messages::run_interrupted().into());
        cx.notify();
    });
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(10));
    cx.run_until_parked();
    assert!(cx.debug_bounds("search-feedback").is_some());
    cx.simulate_input("next");
    settle_query(cx);
    assert!(cx.debug_bounds("search-feedback").is_none());
}

#[gpui::test]
fn explicit_hotkey_recording_does_not_switch_tabs_or_submit_modified_enter(
    cx: &mut TestAppContext,
) {
    let (view, cx) = setup(cx);
    click(cx, "tab-settings");
    for (keys, label) in [
        ("ctrl-tab", "Ctrl+Tab"),
        ("ctrl-shift-tab", "Ctrl+Shift+Tab"),
        ("ctrl-enter", "Ctrl+Enter"),
        ("alt-enter", "Alt+Enter"),
    ] {
        click(cx, "record-hotkey");
        cx.simulate_keystrokes(keys);
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(keys).unwrap(),
            is_held: true,
            prefer_character_input: false,
        });
        view.read_with(cx, |v, app| {
            assert_eq!(v.state.view, super::LauncherView::Settings, "{keys}");
            assert_eq!(v.active_input().unwrap().read(app).text(), label, "{keys}");
            assert!(v.service.launcher_hotkey_ui().unwrap().is_none());
        });
        cx.simulate_keystrokes("escape");
    }
    cx.simulate_keystrokes("ctrl-tab");
    view.read_with(cx, |v, _| {
        assert_eq!(v.state.view, super::LauncherView::Search)
    });
}

#[gpui::test]
fn explicit_theme_choices_do_not_move_language_or_cycle(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    click(cx, "tab-settings");
    let first = cx.debug_bounds("language-system").unwrap();
    for id in ["theme-dark", "theme-light", "theme-system", "theme-system"] {
        click(cx, id);
        assert_eq!(first, cx.debug_bounds("language-system").unwrap());
        assert_eq!(
            view.read_with(cx, |v, _| v.theme_mode.as_str()),
            id.strip_prefix("theme-").unwrap()
        );
    }
}

#[gpui::test]
fn file_settings_show_complete_index_locations_and_only_remove_still_missing_paths(
    cx: &mut TestAppContext,
) {
    let (view, cx) = setup(cx);
    let files = tempfile::Builder::new()
        .prefix("dotools-file-settings-")
        .tempdir()
        .unwrap();
    let file = files.path().join("星橙预算.txt");
    std::fs::write(&file, []).unwrap();
    let service = view.read_with(cx, |v, _| v.service.clone());
    service.scan_user_directory(files.path()).unwrap();
    let target = service.search_local("星橙预算", 1).unwrap().remove(0);
    let storage = super::window_tests::fixture_storage(cx);
    storage
        .record_history_launch(&target.id, target.kind, &target.title, None, &target.target)
        .unwrap();
    std::fs::remove_file(&file).unwrap();
    service.scan_user_directory(files.path()).unwrap();
    view.update(cx, |v, cx| v.switch_view(super::LauncherView::Settings, cx));
    settle_query(cx);
    let viewport = cx.debug_bounds("settings-scroll").unwrap();
    cx.simulate_event(ScrollEvent {
        position: viewport.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-5000.))),
        ..Default::default()
    });
    click(cx, "manage-files");
    settle_query(cx);
    assert!(cx.debug_bounds("file-index-root-0").is_some());
    assert!(cx.debug_bounds("clean-reference-0").is_some());
    std::fs::write(&file, []).unwrap();
    click(cx, "clean-reference-0");
    settle_query(cx);
    assert_eq!(storage.list_recent_history(10).unwrap().len(), 1);
    click(cx, "file-settings-refresh");
    settle_query(cx);
    assert!(cx.debug_bounds("clean-reference-0").is_none());
    std::fs::remove_file(&file).unwrap();
    click(cx, "file-settings-refresh");
    settle_query(cx);
    click(cx, "clean-reference-0");
    settle_query(cx);
    assert!(storage.list_recent_history(10).unwrap().is_empty());
    assert!(cx.debug_bounds("clean-reference-0").is_none());
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("manage-files").is_some());
}

#[gpui::test]
fn explorer_paste_only_replaces_the_file_alias_path_and_waits_for_save(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("财务 & 预算 2027.txt");
    std::fs::write(&path, []).unwrap();
    let service = view.read_with(cx, |v, _| v.service.clone());
    let paste = |cx: &mut gpui::VisualTestContext, paths: Vec<std::path::PathBuf>| {
        cx.update(|_, app| {
            app.write_to_clipboard(gpui::ClipboardItem {
                entries: vec![gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                    paths.into(),
                ))],
            })
        });
        cx.simulate_keystrokes("ctrl-v");
        cx.run_until_parked();
    };
    view.update(cx, |v, cx| {
        v.switch_view(super::LauncherView::Settings, cx);
        v.open_file_settings(cx);
    });
    settle_query(cx);
    click(cx, "add-file-alias");
    cx.simulate_input("finance-draft");
    paste(cx, vec![path.clone()]);
    click(cx, "file-alias-path");
    cx.simulate_input("old-path");
    paste(cx, vec![path.clone(), path.clone()]);
    paste(cx, vec![folder.path().join("invalid\nname.txt")]);
    view.read_with(cx, |v, app| {
        assert_eq!(v.active_input().unwrap().read(app).text(), "old-path");
        assert_eq!(
            v.settings_ui.files.draft.as_ref().unwrap().name,
            "finance-draft"
        );
    });
    paste(cx, vec![path.clone()]);
    view.read_with(cx, |v, app| {
        assert_eq!(
            v.active_input().unwrap().read(app).text(),
            path.to_str().unwrap()
        );
        assert_eq!(
            v.settings_ui.files.draft.as_ref().unwrap().path,
            path.to_str().unwrap()
        );
        assert!(v.search_input.read(app).text().is_empty());
    });
    assert!(service.file_aliases_ui().unwrap().is_empty());
    click(cx, "save-file-alias");
    settle_query(cx);
    let saved = service.file_aliases_ui().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].name, "finance-draft");
    assert_eq!(saved[0].path, path.to_str().unwrap());
    view.update(cx, |v, cx| {
        v.switch_view(super::LauncherView::QuickShortcutForm, cx)
    });
    cx.simulate_keystrokes("tab");
    cx.simulate_input("keyword");
    paste(cx, vec![path]);
    view.read_with(cx, |v, app| {
        assert_eq!(v.active_input().unwrap().read(app).text(), "keyword");
        assert_eq!(v.state.shortcut_form.keyword, "keyword");
    });
}

#[gpui::test]
fn file_aliases_are_independent_of_home_and_never_published_to_client_search(
    cx: &mut TestAppContext,
) {
    let (view, cx) = setup(cx);
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("报销 & 付款.txt");
    std::fs::write(&file, []).unwrap();
    let service = view.read_with(cx, |v, _| v.service.clone());
    view.update(cx, |v, cx| {
        v.switch_view(super::LauncherView::Settings, cx);
        v.open_file_settings(cx);
    });
    settle_query(cx);
    click(cx, "add-file-alias");
    cx.simulate_input("finance-notes");
    click(cx, "file-alias-path");
    cx.simulate_input(&format!(r#""{}""#, file.display()));
    click(cx, "save-file-alias");
    settle_query(cx);
    assert!(cx.debug_bounds("remove-file-alias-0").is_some());
    assert!(
        service
            .search_local("finance-notes", 10)
            .unwrap()
            .is_empty()
    );
    cx.simulate_keystrokes("escape escape");
    cx.simulate_input("finance-notes");
    settle_query(cx);
    view.read_with(cx, |v, _| {
        let item = v.state.selected_item().unwrap();
        assert!(item.title.contains("报销"));
        assert_eq!(item.subtitle.as_deref(), file.to_str());
    });
    std::fs::remove_file(&file).unwrap();
    cx.simulate_keystrokes("f5");
    settle_query(cx);
    view.read_with(cx, |v, _| assert!(v.state.items.is_empty()));
    view.update(cx, |v, cx| {
        v.switch_view(super::LauncherView::Settings, cx);
        v.open_file_settings(cx);
    });
    settle_query(cx);
    click(cx, "remove-file-alias-0");
    settle_query(cx);
    assert!(cx.debug_bounds("remove-file-alias-0").is_none());
}
