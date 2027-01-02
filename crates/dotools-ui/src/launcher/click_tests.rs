use super::LauncherView;
use super::window_tests::setup;
use gpui::{Modifiers, TestAppContext, VisualTestContext, point, px};

fn click(cx: &mut VisualTestContext, selector: &'static str) {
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
