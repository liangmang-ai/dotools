use super::LauncherView;
use super::window_tests::{setup, wait_for};
use gpui::{Modifiers, TestAppContext, VisualTestContext, point, px};

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    if selector.starts_with("tab-")
        && cx.debug_bounds(selector).is_none()
        && let Some(toggle) = cx.debug_bounds("nav-menu-toggle")
    {
        cx.simulate_click(toggle.center(), Modifiers::none());
    }
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"));
    cx.simulate_click(bounds.center(), Modifiers::none());
}

#[gpui::test]
fn shortcut_tab_and_fields_keep_accepting_text(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    click(cx, "tab-shortcut");
    cx.simulate_input("Q");
    launcher.read_with(cx, |view, _| {
        assert_eq!(view.state.view, LauncherView::QuickShortcutForm);
        assert_eq!(view.state.shortcut_form.name, "Q");
    });

    // A click on the margin, outside any interactive element, must also be safe.
    cx.simulate_click(point(px(3.), px(24.)), Modifiers::none());
    cx.simulate_input("uick");
    click(cx, "sc-url");
    cx.simulate_input("https://example.org");
    click(cx, "sc-kw");
    cx.simulate_input("ex");
    click(cx, "sc-name");
    cx.simulate_input("Link");
    launcher.read_with(cx, |view, _| {
        let form = &view.state.shortcut_form;
        assert_eq!(form.name, "QuickLink");
        assert_eq!(form.keyword, "ex");
        assert_eq!(form.url, "https://example.org");
    });
}

#[gpui::test]
fn clipboard_tab_keeps_accepting_filter_text(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    click(cx, "tab-clipboard");
    cx.simulate_input("filter");
    launcher.read_with(cx, |view, cx| {
        assert_eq!(view.state.view, LauncherView::Clipboard);
        assert_eq!(view.search_input.read(cx).text(), "filter");
    });
}

#[gpui::test]
fn each_tab_keeps_its_own_draft(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.simulate_input("weixin");
    click(cx, "tab-shortcut");
    cx.simulate_input("A");
    launcher.read_with(cx, |v, _| assert_eq!(v.state.shortcut_form.name, "A"));
    click(cx, "sc-kw");
    cx.simulate_input("alpha");
    click(cx, "tab-reminders");
    cx.simulate_input("water");
    click(cx, "tab-clipboard");
    cx.simulate_input("notes");
    for (tab, query) in [
        ("tab-search", "weixin"),
        ("tab-shortcut", "alpha"),
        ("tab-reminders", "water"),
        ("tab-clipboard", "notes"),
    ] {
        click(cx, tab);
        launcher.read_with(cx, |v, app| {
            assert_eq!(v.active_input().unwrap().read(app).text(), query)
        });
    }
}

#[gpui::test]
fn consecutive_reminder_clicks_create_only_one_and_clear_input(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.simulate_input("weixin");
    click(cx, "tab-reminders");
    click(cx, "rem-quick-add");
    click(cx, "rem-quick-add");
    wait_for(&launcher, cx, |v| !v.reminder_page.items.is_empty());
    launcher.read_with(cx, |v, app| {
        assert_eq!(v.reminder_page.items.len(), 1);
        assert_eq!(v.reminder_page.items[0].title, "站起来喝水休息");
        assert!(v.active_input().unwrap().read(app).text().is_empty());
        assert_eq!(v.search_input.read(app).text(), "weixin");
    });
    // Even a fast completion should not permit the second click.
    click(cx, "rem-quick-add");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    cx.simulate_input("walk");
    click(cx, "rem-quick-add");
    wait_for(&launcher, cx, |v| v.reminder_page.items.len() > 1);
    launcher.read_with(cx, |v, app| {
        assert_eq!(v.reminder_page.items.len(), 2);
        assert!(v.reminder_page.items.iter().any(|r| r.title == "walk"));
        assert!(v.active_input().unwrap().read(app).text().is_empty());
        assert_eq!(v.search_input.read(app).text(), "weixin");
    });
}

#[gpui::test]
fn submitting_shortcut_clears_form_and_resets_visible_search(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    click(cx, "tab-shortcut");
    cx.simulate_input("Example");
    click(cx, "sc-kw");
    cx.simulate_input("examplelink");
    click(cx, "sc-url");
    cx.simulate_input("https://example.org");
    click(cx, "sc-submit");
    wait_for(&launcher, cx, |v| v.state.view == LauncherView::Search);
    launcher.read_with(cx, |v, app| {
        assert!(v.search_input.read(app).text().is_empty());
        assert!(v.state.shortcut_form.url.is_empty());
        assert!(
            v.service
                .search_local("examplelink", 9)
                .unwrap()
                .iter()
                .any(|i| i.title.contains("Example"))
        );
    });
}

#[gpui::test]
fn reminder_completion_leaves_new_drafts_intact(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    click(cx, "tab-reminders");
    cx.simulate_input("send");
    click(cx, "rem-quick-add");
    cx.simulate_input(" later");
    click(cx, "tab-clipboard");
    cx.simulate_input("work");
    wait_for(&launcher, cx, |v| !v.reminder_page.items.is_empty());
    launcher.read_with(cx, |v, app| {
        assert_eq!(v.reminder_page.items[0].title, "send");
        assert_eq!(v.search_input.read(app).text(), "work");
    });
    click(cx, "tab-reminders");
    launcher.read_with(cx, |v, app| {
        assert_eq!(v.active_input().unwrap().read(app).text(), "send later")
    });
}

#[gpui::test]
fn shortcut_ids_preserve_mixed_and_non_ascii_keywords_and_report_duplicates(
    cx: &mut TestAppContext,
) {
    let (view, cx) = setup(cx);
    for keyword in ["github仓库", "github", "日历", "日期"] {
        click(cx, "tab-shortcut");
        cx.simulate_input("同名");
        click(cx, "sc-kw");
        cx.simulate_input(keyword);
        click(cx, "sc-url");
        cx.simulate_input("https://example.org");
        click(cx, "sc-submit");
        wait_for(&view, cx, |v| !v.shortcut_busy);
        assert_eq!(
            view.read_with(cx, |v, _| v.state.view),
            LauncherView::Search
        );
    }
    click(cx, "tab-shortcut");
    cx.simulate_input("Other");
    click(cx, "sc-kw");
    cx.simulate_input("GITHUB");
    click(cx, "sc-url");
    cx.simulate_input("https://example.org");
    click(cx, "sc-submit");
    wait_for(&view, cx, |v| !v.shortcut_busy);
    view.read_with(cx, |v, _| {
        assert_eq!(v.service.list_shortcuts_ui(false).unwrap().len(), 4);
        assert!(
            v.state
                .status_message
                .as_ref()
                .unwrap()
                .contains("关键词或指令已存在")
        );
    });
}

#[gpui::test]
fn only_search_and_filter_views_show_the_top_input(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.simulate_input("query");
    for tab in ["tab-shortcut", "tab-reminders", "tab-diag", "tab-approvals"] {
        click(cx, tab);
        assert!(cx.debug_bounds("launcher-input").is_none(), "{tab}");
        if tab == "tab-approvals" {
            assert!(cx.debug_bounds("inline-input-0").is_none());
        } else {
            assert!(cx.debug_bounds("inline-input-0").is_some());
        }
    }
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("launcher-input").is_some());
    launcher.read_with(cx, |v, app| {
        assert_eq!(v.state.view, LauncherView::Search);
        assert_eq!(v.search_input.read(app).text(), "query");
    });
    click(cx, "tab-clipboard");
    assert!(cx.debug_bounds("launcher-input").is_some());
    click(cx, "tab-shortcut");
    click(cx, "manage-shortcuts");
    assert!(cx.debug_bounds("launcher-input").is_some());
}

#[gpui::test]
fn fields_keep_separate_carets_and_preedit_does_not_submit_or_move_focus(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler;
    let (launcher, cx) = setup(cx);
    cx.simulate_input("query");
    click(cx, "tab-shortcut");
    for (row, selector) in [
        ("sc-name", "inline-input-0"),
        ("sc-kw", "inline-input-1"),
        ("sc-url", "inline-input-2"),
    ] {
        let field = cx.debug_bounds(selector).unwrap();
        assert!(cx.debug_bounds(row).unwrap().contains(&field.center()));
    }
    cx.simulate_input("AC");
    cx.simulate_keystrokes("left tab");
    cx.simulate_input("Keyx");
    cx.simulate_keystrokes("backspace shift-tab");
    cx.simulate_input("B");
    let input = launcher.read_with(cx, |v, app| {
        assert_eq!(v.state.shortcut_form.name, "ABC");
        assert_eq!(v.state.shortcut_form.keyword, "Key");
        assert_eq!(v.search_input.read(app).text(), "query");
        v.active_input().unwrap().clone()
    });
    cx.update(|window, app| {
        input.update(app, |input, cx| {
            input.replace_and_mark_text_in_range(None, "ni", None, window, cx);
        })
    });
    cx.run_until_parked();
    // Send the hardware events only. simulate_keystrokes also synthesizes
    // committed characters, which a real IME with marked text does not do.
    for key in ["tab", "enter", "escape"] {
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held: false,
            prefer_character_input: true,
        });
    }
    click(cx, "sc-submit");
    launcher.read_with(cx, |v, app| {
        assert_eq!(v.state.view, LauncherView::QuickShortcutForm);
        assert_eq!(v.active_input(), Some(&input));
        assert_eq!(v.state.shortcut_form.name, "ABC");
        assert!(v.state.status_message.is_none());
        assert!(v.is_composing(app));
    });
    cx.update(|window, app| {
        input.update(app, |input, cx| {
            input.replace_text_in_range(None, "你", window, cx);
        })
    });
    cx.run_until_parked();
    launcher.read_with(cx, |v, _| assert_eq!(v.state.shortcut_form.name, "AB你C"));
    cx.simulate_keystrokes("escape");
    launcher.read_with(cx, |v, app| {
        assert!(v.state.shortcut_form.name.is_empty());
        assert_eq!(v.active_input().unwrap().read(app).text(), "query");
    });
}

#[gpui::test]
fn reminder_form_validates_saves_and_cancels_in_place(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    click(cx, "tab-reminders");
    click(cx, "rem-new");
    cx.simulate_keystrokes("enter");
    launcher.read_with(cx, |v, _| {
        assert_eq!(v.state.status_message.as_deref(), Some("请填写提醒标题"))
    });
    cx.simulate_input("午餐");
    cx.simulate_keystrokes("shift-tab");
    launcher.read_with(cx, |v, app| {
        assert_eq!(v.active_input().unwrap().read(app).accessible_label, "时区");
    });
    cx.simulate_keystrokes("shift-tab ctrl-a");
    cx.simulate_input("12:30");
    cx.simulate_keystrokes("enter");
    wait_for(&launcher, cx, |v| v.reminder_page.items.len() == 1);
    click(cx, "reminder-edit-0");
    cx.simulate_input("还没提交");
    cx.simulate_keystrokes("escape");
    launcher.read_with(cx, |v, app| {
        assert!(v.reminder_page.editor.is_none());
        assert_eq!(v.reminder_page.items[0].title, "午餐");
        assert!(v.active_input().unwrap().read(app).text().is_empty());
    });
}
