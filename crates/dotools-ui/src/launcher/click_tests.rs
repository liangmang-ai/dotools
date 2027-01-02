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
            assert_eq!(v.search_input.read(app).text(), query)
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
        assert!(v.search_input.read(app).text().is_empty());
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
        assert!(v.search_input.read(app).text().is_empty());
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
        assert_eq!(v.search_input.read(app).text(), "send later")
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
