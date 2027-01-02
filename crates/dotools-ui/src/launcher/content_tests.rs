use super::window_tests::{settle_query, setup};
use gpui::{ClipboardItem, TestAppContext, VisualTestContext};
fn click(cx: &mut VisualTestContext, id: &'static str) {
    let p = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"))
        .center();
    cx.simulate_click(p, Default::default());
    cx.run_until_parked();
}
#[gpui::test]
fn pasted_text_offers_local_tools_without_installing_or_uploading(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let svc = view.read_with(cx, |v, _| v.service.clone());
    assert!(!svc.clipboard_policy().enabled);
    let before = svc.list_shortcuts_ui(false).unwrap();
    cx.update(|_, app| app.write_to_clipboard(ClipboardItem::new_string("tree 七".into())));
    cx.simulate_keystrokes("ctrl-v");
    settle_query(cx);
    click(cx, "content-upper");
    cx.update(|_, app| {
        assert_eq!(
            app.read_from_clipboard().unwrap().text().unwrap(),
            "TREE 七"
        )
    });
    click(cx, "content-catalog");
    click(cx, "catalog-try-0");
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("catalog-install-0").is_none());
    assert_eq!(svc.list_shortcuts_ui(false).unwrap(), before);
    cx.simulate_input("x");
    assert!(cx.debug_bounds("content-upper").is_none());
}
#[gpui::test]
fn empty_results_link_to_offline_templates(cx: &mut TestAppContext) {
    let (_view, cx) = setup(cx);
    cx.simulate_input("unmatched-123451zy");
    settle_query(cx);
    click(cx, "content-catalog");
    assert!(cx.debug_bounds("catalog-install-0").is_some());
}

#[gpui::test]
fn offline_catalog_review_install_upgrade_restore_disable_remove(cx: &mut TestAppContext) {
    use super::window_tests::wait_for;
    use dotools_protocol::PluginStatus;
    use gpui::{ScrollDelta, ScrollEvent, point, px};
    let (view, cx) = setup(cx);
    let svc = view.read_with(cx, |v, _| v.service.clone());
    let id = "catalog-github";
    cx.update(|_, app| app.write_to_clipboard(ClipboardItem::new_string("rust".into())));
    cx.simulate_keystrokes("ctrl-v");
    settle_query(cx);
    click(cx, "content-catalog");
    for revision in 1..=2 {
        click(cx, "catalog-install-0");
        wait_for(&view, cx, |v| !v.content.busy);
        let msg = view.read_with(cx, |v, _| v.state.status_message.clone());
        let row = svc
            .plugin_record_ui(id)
            .unwrap_or_else(|e| panic!("{e:?} {msg:?}"));
        assert_eq!(row.active_revision, revision, "{msg:?}");
        assert_eq!(row.status, PluginStatus::Active);
        assert!(cx.debug_bounds("catalog-fill-0").is_some());
        assert!(
            svc.search_local("ghfind rust", 10)
                .unwrap()
                .iter()
                .any(|i| i.title.contains("GitHub"))
        );
    }
    assert!(cx.debug_bounds("catalog-install-0").is_none());
    click(cx, "catalog-manage");
    click(cx, "history-0");
    let area = cx.debug_bounds("shortcut-history").unwrap();
    cx.simulate_event(ScrollEvent {
        position: area.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-5000.))),
        ..Default::default()
    });
    for (action, status) in [
        ("restore-1", PluginStatus::Active),
        ("toggle-0", PluginStatus::Disabled),
        ("delete-0", PluginStatus::Deleted),
    ] {
        click(cx, action);
        click(cx, "confirm-change");
        wait_for(&view, cx, |v| !v.shortcuts.busy);
        let row = svc.plugin_record_ui(id).unwrap();
        assert_eq!(row.status, status);
        if status == PluginStatus::Active {
            assert_eq!(
                row.content_hash,
                svc.shortcut_revision_ui(id, 1).unwrap().content_hash
            );
        } else {
            assert!(
                !svc.search_local("ghfind rust", 10)
                    .unwrap()
                    .iter()
                    .any(|i| i.title.contains("GitHub"))
            );
        }
    }
}

#[gpui::test]
fn catalog_never_upgrades_a_replaced_or_unreviewed_manifest(cx: &mut TestAppContext) {
    use super::window_tests::wait_for;
    use dotools_core::ShortcutChange;
    let (view, cx) = setup(cx);
    let svc = view.read_with(cx, |v, _| v.service.clone());
    cx.simulate_input("unmatched-123451zy");
    settle_query(cx);
    click(cx, "content-catalog");
    click(cx, "catalog-install-0");
    wait_for(&view, cx, |v| !v.content.busy);
    let old = svc.plugin_record_ui("catalog-github").unwrap();
    let mut changed = svc.current_manifest_ui(&old).unwrap();
    changed.name = "Edited by user".into();
    let edited = svc
        .manage_shortcut_ui(&old, ShortcutChange::Edit(Box::new(changed)))
        .unwrap();
    click(cx, "catalog-install-0");
    wait_for(&view, cx, |v| !v.content.busy);
    assert_eq!(svc.plugin_record_ui("catalog-github").unwrap(), edited);
    assert!(cx.debug_bounds("catalog-install-0").is_none());
}

#[gpui::test]
fn pasting_files_offers_explicit_actions_without_auto_open(cx: &mut TestAppContext) {
    use super::window_tests::Fixture;
    let (view, cx) = setup(cx);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("never-indexed.txt");
    std::fs::write(&path, b"test").unwrap();
    let paste = |cx: &mut VisualTestContext, paths: Vec<std::path::PathBuf>| {
        let item = ClipboardItem {
            entries: vec![gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                paths.into(),
            ))],
        };
        cx.update(|_, app| app.write_to_clipboard(item));
        cx.simulate_keystrokes("ctrl-v");
        settle_query(cx);
    };
    paste(cx, vec![path.clone()]);
    assert!(cx.debug_bounds("content-path").is_some());
    cx.read(|app| assert!(app.global::<Fixture>().launches.try_recv().is_err()));
    click(cx, "content-reveal");
    cx.run_until_parked();
    cx.read(|app| {
        assert_eq!(
            app.global::<Fixture>().launches.try_recv().unwrap(),
            format!("reveal:{}", path.display())
        )
    });
    paste(cx, vec![temp.path().to_path_buf()]);
    click(cx, "content-reveal");
    cx.run_until_parked();
    cx.read(|app| {
        assert_eq!(
            app.global::<Fixture>().launches.try_recv().unwrap(),
            format!("reveal:{}", temp.path().display())
        )
    });
    paste(cx, vec![path.clone(), path]);
    assert!(cx.debug_bounds("content-path").is_none());
    view.read_with(cx, |v, app| {
        assert!(v.search_input.read(app).text().is_empty())
    });
}
#[gpui::test]
fn failed_extension_does_not_block_search_toggle_or_reminders(cx: &mut TestAppContext) {
    use super::window_tests::{Fixture, wait_for};
    let (view, cx) = setup(cx);
    let svc = view.read_with(cx, |v, _| v.service.clone());
    let form = crate::state::ShortcutFormState {
        name: "Failure".into(),
        keyword: "controlled-failure".into(),
        url: "https://example.invalid/controlled-error".into(),
        active_field: 0,
    };
    let row = svc
        .create_local_shortcut_ui(&form.build_manifest_json().unwrap())
        .unwrap();
    let result = cx.read(|app| {
        app.global::<Fixture>()
            .runtime
            .block_on(svc.run_plugin_by_id("host_ui", &row.id, ""))
    });
    assert!(!matches!(
        result,
        Ok((_, dotools_protocol::ExecutionOutcome::Succeeded, _))
    ));
    cx.read(|app| {
        assert_eq!(
            app.global::<Fixture>().launches.try_recv().unwrap(),
            "attempt:controlled-error"
        )
    });
    assert!(!svc.recent_plugin_runs_ui().unwrap().is_empty());
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.test_native_active = Some(true);
            crate::handle_launcher_event(crate::ShellEvent::Toggle, v, window, cx);
            assert!(!v.is_visible());
            v.test_native_active = Some(false);
            crate::handle_launcher_event(crate::ShellEvent::Toggle, v, window, cx);
            v.test_native_active = Some(true);
            assert!(v.is_visible());
        })
    });
    cx.run_until_parked();
    cx.simulate_input("12*34");
    settle_query(cx);
    view.read_with(cx, |v, _| assert_eq!(v.state.items[0].title, "408"));
    view.update(cx, |v, cx| {
        v.switch_view(super::LauncherView::Reminders, cx)
    });
    cx.run_until_parked();
    cx.simulate_input("Tea");
    view.read_with(cx, |v, app| {
        assert_eq!(v.active_input().unwrap().read(app).text(), "Tea")
    });
    cx.simulate_keystrokes("enter");
    wait_for(&view, cx, |v| !v.reminder_page.items.is_empty());
}

#[gpui::test]
fn unsupported_paste_never_activates_a_recent_app(cx: &mut TestAppContext) {
    use super::window_tests::Fixture;
    let (view, cx) = setup(cx);
    super::home_tests::seed_recent_apps(&view, cx, 1);
    settle_query(cx);
    assert!(cx.debug_bounds("home-scroll").is_some());
    for kind in [
        crate::input::PasteKind::Image,
        crate::input::PasteKind::Multiple,
    ] {
        view.update(cx, |v, cx| v.receive_paste(kind, cx));
        cx.simulate_keystrokes("enter");
        settle_query(cx);
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-1"
        } else {
            "ctrl-1"
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("home-scroll").is_none());
        assert!(cx.debug_bounds("content-catalog").is_some());
        cx.read(|app| assert!(app.global::<Fixture>().launches.try_recv().is_err()));
        cx.simulate_keystrokes("escape");
        settle_query(cx);
        assert!(cx.debug_bounds("home-scroll").is_some());
    }
}
#[gpui::test]
fn multiple_clipboard_path_groups_are_one_unsupported_paste(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let paths = ["A.txt", "B.txt"].map(|n| {
        gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
            vec![std::env::temp_dir().join(n)].into(),
        ))
    });
    cx.update(|_, app| {
        app.write_to_clipboard(ClipboardItem {
            entries: paths.into(),
        })
    });
    cx.simulate_keystrokes("ctrl-v");
    settle_query(cx);
    view.read_with(cx, |v, app| {
        assert!(v.search_input.read(app).text().is_empty())
    });
    assert!(cx.debug_bounds("content-path").is_none());
}

#[gpui::test]
fn catalog_fill_rechecks_the_reviewed_revision_and_never_dispatches(cx: &mut TestAppContext) {
    use super::window_tests::wait_for;
    use dotools_core::ShortcutChange;
    use dotools_protocol::ActionSpec;

    let (view, cx) = setup(cx);
    let svc = view.read_with(cx, |v, _| v.service.clone());
    cx.update(|_, app| app.write_to_clipboard(ClipboardItem::new_string("private text".into())));
    cx.simulate_keystrokes("ctrl-v");
    settle_query(cx);
    click(cx, "content-catalog");
    click(cx, "catalog-install-0");
    wait_for(&view, cx, |v| !v.content.busy);

    // The reviewed version is replaced with another genuine catalog release.
    let mut row = svc.plugin_record_ui("catalog-github").unwrap();
    let mut next = svc.current_manifest_ui(&row).unwrap();
    next.version = "1.1.0".into();
    next.action = Some(ActionSpec::SearchTemplate {
        url_template: "https://github.com/search?type=repositories&q={query}".into(),
        encode_query: Some(true),
    });
    row = svc
        .manage_shortcut_ui(&row, ShortcutChange::Edit(Box::new(next)))
        .unwrap();
    click(cx, "catalog-fill-0");
    view.read_with(cx, |v, app| {
        assert!(v.content.is_open());
        assert_eq!(
            v.state.status_message.as_deref(),
            Some(crate::messages::content_changed())
        );
        assert_eq!(v.search_input.read(app).text(), "private text");
    });
    // A previously enabled template is disabled while the panel remains open.
    row = svc
        .manage_shortcut_ui(&row, ShortcutChange::Toggle(false))
        .unwrap();
    click(cx, "catalog-fill-0");
    assert!(cx.debug_bounds("catalog-fill-0").is_none());
    row = svc
        .manage_shortcut_ui(&row, ShortcutChange::Toggle(true))
        .unwrap();
    view.update(cx, |v, cx| v.open_catalog(cx));
    cx.run_until_parked();

    // Keep the ID, prefix, and displayed version but replace the destination.
    let mut changed = svc.current_manifest_ui(&row).unwrap();
    changed.action = Some(ActionSpec::SearchTemplate {
        url_template: "https://other.example/?q={query}".into(),
        encode_query: Some(true),
    });
    svc.manage_shortcut_ui(&row, ShortcutChange::Edit(Box::new(changed)))
        .unwrap();
    click(cx, "catalog-fill-0");
    assert!(cx.debug_bounds("catalog-fill-0").is_none());
    click(cx, "catalog-try-0");
    view.read_with(cx, |v, app| {
        assert!(v.content.is_open());
        assert_eq!(v.search_input.read(app).text(), "private text");
        assert!(v.activating.is_empty());
    });
    assert!(svc.recent_plugin_runs_ui().unwrap().is_empty());
}

#[gpui::test]
fn catalog_blocks_a_conflicting_prefix_before_install(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let svc = view.read_with(cx, |v, _| v.service.clone());
    let form = crate::state::ShortcutFormState {
        name: "My existing shortcut".into(),
        keyword: "ghfind".into(),
        url: "https://example.org/".into(),
        active_field: 0,
    };
    svc.create_local_shortcut_ui(&form.build_manifest_json().unwrap())
        .unwrap();
    view.update(cx, |v, cx| v.open_catalog(cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("catalog-install-0").is_none());
    assert!(cx.debug_bounds("catalog-install-1").is_some());
}

#[gpui::test]
fn catalog_fill_only_edits_the_query_after_a_successful_recheck(cx: &mut TestAppContext) {
    use super::window_tests::wait_for;
    let (view, cx) = setup(cx);
    let svc = view.read_with(cx, |v, _| v.service.clone());
    cx.update(|_, app| app.write_to_clipboard(ClipboardItem::new_string("private text".into())));
    cx.simulate_keystrokes("ctrl-v");
    settle_query(cx);
    click(cx, "content-catalog");
    click(cx, "catalog-install-0");
    wait_for(&view, cx, |v| !v.content.busy);
    click(cx, "catalog-try-0");
    click(cx, "catalog-fill-0");
    settle_query(cx);
    view.read_with(cx, |v, app| {
        assert!(!v.content.is_open());
        assert_eq!(v.search_input.read(app).text(), "ghfind private text");
        assert!(v.activating.is_empty());
    });
    assert!(svc.recent_plugin_runs_ui().unwrap().is_empty());
}

#[gpui::test]
fn filled_catalog_template_cannot_be_shadowed_by_a_longer_prefix(cx: &mut TestAppContext) {
    use super::window_tests::{Fixture, wait_for};
    let (view, cx) = setup(cx);
    let svc = view.read_with(cx, |v, _| v.service.clone());
    cx.update(|_, app| app.write_to_clipboard(ClipboardItem::new_string("rust private".into())));
    cx.simulate_keystrokes("ctrl-v");
    settle_query(cx);
    click(cx, "content-catalog");
    click(cx, "catalog-install-0");
    wait_for(&view, cx, |v| !v.content.busy);
    let row = svc.plugin_record_ui("catalog-github").unwrap();
    let mut other = serde_json::to_value(svc.current_manifest_ui(&row).unwrap()).unwrap();
    other["id"] = "other-lookup".into();
    other["name"] = "A".into();
    other["triggers"][0]["keywords"][0] = "ghfind rust".into();
    other["action"]["url_template"] = "https://other.example/?q={query}".into();
    svc.create_local_shortcut_ui(&other.to_string()).unwrap();
    click(cx, "catalog-fill-0");
    settle_query(cx);
    view.read_with(cx, |v, _| {
        assert_eq!(
            v.state.items[0].launch_manifest_digest.as_ref(),
            Some(&row.content_hash)
        );
        assert_eq!(v.state.items.len(), 1);
    });
    svc.manage_shortcut_ui(&row, dotools_core::ShortcutChange::Toggle(false))
        .unwrap();
    view.update(cx, |v, cx| v.refresh_search(cx));
    settle_query(cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert!(v.state.items.is_empty());
        assert!(v.state.status_message.is_some());
    });
    cx.read(|app| assert!(app.global::<Fixture>().launches.try_recv().is_err()));
    // Clearing the entire draft releases its binding. A manually typed
    // query is a new choice, even if it begins with the same words.
    cx.simulate_keystrokes("escape");
    settle_query(cx);
    cx.simulate_input("ghfind rust public");
    settle_query(cx);
    view.read_with(cx, |v, _| assert!(!v.state.items.is_empty()));
}
