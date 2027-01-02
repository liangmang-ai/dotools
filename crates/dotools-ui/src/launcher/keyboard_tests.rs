use super::{
    LauncherView, LauncherWindow,
    home_tests::click,
    window_tests::{setup, wait_for},
};
use dotools_protocol::PluginStatus;
use gpui::{Entity, TestAppContext, VisualTestContext};

const CONFIRM: &str = if cfg!(target_os = "macos") {
    "cmd-enter"
} else {
    "ctrl-enter"
};

fn open(cx: &mut TestAppContext) -> (Entity<LauncherWindow>, &mut VisualTestContext) {
    let (view, cx) = setup(cx);
    cx.simulate_accessibility_activation();
    view.read_with(cx, |v, _| {
        v.service.create_local_shortcut_ui(&serde_json::json!({
            "schema_version":1, "api_version":1, "version":"1.0", "id":"local", "name":"Docs",
            "kind":"shortcut", "runtime":"declarative", "triggers":[{"type":"keyword","keywords":["docs"]}],
            "permissions":[{"kind":"open_url","schemes":["https"]}],
            "action":{"type":"open_url","url":"https://example.org"}
        }).to_string()).unwrap();
    });
    (view, cx)
}

pub(super) fn tab_to(cx: &mut VisualTestContext, label: &str) {
    let mut seen = Vec::new();
    for _ in 0..24 {
        cx.simulate_keystrokes("tab");
        let tree: serde_json::Value = cx.update(|window, _| {
            serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap()
        });
        if let Some(focused) = tree["gpui_focus"].as_str() {
            let node = &tree["nodes"][focused]["aria"];
            if node["role"] == "Button" && node["label"] == label {
                return;
            }
            seen.push(node["label"].clone());
        }
    }
    panic!("could not focus {label}, saw {seen:?}");
}

#[gpui::test]
fn shortcut_review_accepts_only_explicit_confirmation(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    view.update(cx, |v, cx| v.switch_view(LauncherView::Shortcuts, cx));
    click(cx, "edit-0");
    let input = view.read_with(cx, |v, _| v.active_input().unwrap().clone());
    cx.update(|window, app| {
        use gpui::EntityInputHandler;
        input.update(app, |i, cx| {
            i.replace_and_mark_text_in_range(None, "pin", None, window, cx)
        });
    });
    for key in ["tab", CONFIRM] {
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held: false,
            prefer_character_input: true,
        });
    }
    assert!(cx.debug_bounds("confirm-change").is_none());
    view.read_with(cx, |v, app| assert!(v.is_composing(app)));
    input.update(cx, |i, cx| i.cancel_composition(cx));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("New title");
    cx.simulate_keystrokes("enter");
    assert!(cx.debug_bounds("confirm-change").is_some());
    cx.simulate_keystrokes("enter");
    let service = view.read_with(cx, |v, _| v.service.clone());
    assert_eq!(
        service.plugin_record_ui("local").unwrap().active_revision,
        1
    );
    cx.simulate_keystrokes(CONFIRM);
    wait_for(&view, cx, |v| !v.shortcuts.busy);
    assert_eq!(service.plugin_record_ui("local").unwrap().name, "New title");
}

#[gpui::test]
fn keyboard_reveals_offscreen_management_rows(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    view.update(cx, |v,cx| {
        for idx in 1..8 {
            v.service.create_local_shortcut_ui(&serde_json::json!({
                "schema_version":1, "api_version":1, "version":"1.0", "id":format!("other{idx}"), "name":format!("Item {idx}"),
                "kind":"shortcut", "runtime":"declarative", "triggers":[{"type":"keyword","keywords":[format!("other{idx}")]}],
                "permissions":[{"kind":"open_url","schemes":["https"]}],
                "action":{"type":"open_url","url":"https://example.org"}
            }).to_string()).unwrap();
        }
        v.switch_view(LauncherView::Shortcuts,cx);
    });
    cx.simulate_keystrokes("shift-tab");
    let area = cx.debug_bounds("shortcut-list").unwrap();
    let last = cx.debug_bounds("history-7").unwrap();
    assert!(
        last.bottom() <= area.bottom() && last.top() >= area.top(),
        "{area:?} {last:?}"
    );
    cx.simulate_keystrokes("enter");
    assert!(cx.debug_bounds("shortcut-history").is_some());
}

#[gpui::test]
fn keyboard_manages_locked_deleted_and_restored_shortcuts(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let service = view.read_with(cx, |v, _| v.service.clone());
    let current = || service.plugin_record_ui("local").unwrap();
    cx.simulate_keystrokes("ctrl-shift-tab ctrl-shift-tab");
    tab_to(cx, crate::messages::manage());
    cx.simulate_keystrokes("enter");
    tab_to(cx, crate::messages::lock());
    cx.simulate_keystrokes("space");
    assert!(cx.debug_bounds("confirm-change").is_some());
    cx.simulate_keystrokes("tab enter");
    wait_for(&view, cx, |v| !v.shortcuts.busy);
    assert!(current().locked);
    for label in [crate::messages::unlock(), crate::messages::delete()] {
        tab_to(cx, label);
        cx.simulate_keystrokes("enter");
        cx.simulate_keystrokes(CONFIRM);
        wait_for(&view, cx, |v| !v.shortcuts.busy);
    }
    assert_eq!(current().status, PluginStatus::Deleted);
    for label in [
        crate::messages::trash(),
        crate::messages::history(),
        crate::messages::preview_restore(),
    ] {
        tab_to(cx, label);
        cx.simulate_keystrokes("enter");
    }
    cx.simulate_keystrokes(CONFIRM);
    wait_for(&view, cx, |v| !v.shortcuts.busy);
    assert_eq!(current().status, PluginStatus::Active);
}

#[gpui::test]
fn keyboard_selects_language_without_saving_a_hotkey(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    cx.simulate_keystrokes("ctrl-shift-tab");
    tab_to(cx, "English");
    cx.simulate_keystrokes("shift-tab tab enter");
    view.read_with(cx, |v, _| {
        assert_eq!(v.language, crate::i18n::Language::English);
        assert!(v.service.launcher_hotkey_ui().unwrap().is_none());
    });
    tab_to(cx, crate::messages::chinese());
    cx.simulate_keystrokes("space");
    view.read_with(cx, |v, _| {
        assert_eq!(v.language, crate::i18n::Language::Chinese)
    });
}
