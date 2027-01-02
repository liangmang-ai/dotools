use super::window_tests::setup;
use gpui::{ClipboardItem, EntityInputHandler, Modifiers, MouseButton, TestAppContext, point, px};

#[gpui::test]
fn inline_editing_and_selection_replace_at_the_caret(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.simulate_input("abc");
    cx.simulate_keystrokes("left left");
    cx.simulate_input("X");
    launcher.read_with(cx, |v, app| {
        assert_eq!(v.search_input.read(app).text(), "aXbc")
    });
    cx.simulate_keystrokes("delete home shift-right");
    cx.simulate_input("A");
    cx.simulate_keystrokes("end shift-left shift-left shift-right");
    launcher.read_with(cx, |v, app| {
        let input = v.search_input.read(app);
        assert_eq!(input.text(), "AXc");
        assert_eq!(input.buffer.selected_range_utf16(), 2..3);
    });
    cx.simulate_input("🙂");
    cx.simulate_keystrokes("left backspace right");
    cx.simulate_input("Z");
    launcher.read_with(cx, |v, app| {
        assert_eq!(v.search_input.read(app).text(), "A🙂Z")
    });
}

#[gpui::test]
fn platform_and_control_clipboard_shortcuts_edit_the_active_field(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    launcher.update(cx, |v, cx| {
        v.switch_view(super::LauncherView::QuickShortcutForm, cx)
    });
    cx.simulate_input("abc");
    cx.simulate_keystrokes("cmd-a cmd-c end ctrl-v");
    launcher.read_with(cx, |v, _| assert_eq!(v.state.shortcut_form.name, "abcabc"));
    cx.simulate_keystrokes("home shift-right ctrl-x end cmd-v");
    launcher.read_with(cx, |v, _| assert_eq!(v.state.shortcut_form.name, "bcabca"));
    cx.update(|_, app| {
        app.write_to_clipboard(ClipboardItem::new_string("https://example.org".into()))
    });
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    launcher.read_with(cx, |v, _| {
        assert_eq!(v.state.shortcut_form.name, "https://example.org")
    });
}

#[gpui::test]
fn click_and_drag_set_the_edit_position_and_selection(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.simulate_input("abc");
    let bounds = cx.debug_bounds("launcher-input").unwrap();
    let start = point(bounds.left() + px(2.), bounds.center().y);
    cx.simulate_click(start, Modifiers::none());
    cx.simulate_input("x");
    launcher.read_with(cx, |v, app| {
        assert_eq!(v.search_input.read(app).text(), "xabc")
    });
    cx.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(start, MouseButton::Left, Modifiers::none());
    cx.simulate_input("换");
    launcher.read_with(cx, |v, app| {
        assert_eq!(v.search_input.read(app).text(), "换")
    });
}

#[gpui::test]
fn long_paste_scrolls_the_caret_and_home_moves_it_back(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    let input = launcher.read_with(cx, |v, _| v.search_input.clone());
    let url = format!("https://example.org/{}", "wide".repeat(100));
    cx.update(|_, app| app.write_to_clipboard(ClipboardItem::new_string(url.clone())));
    cx.simulate_keystrokes("ctrl-v");
    let bounds = cx.debug_bounds("launcher-input").unwrap();
    let query = |cx: &mut gpui::VisualTestContext, index| {
        cx.update(|window, app| {
            input.update(app, |input, cx| {
                input
                    .bounds_for_range(index..index, bounds, window, cx)
                    .unwrap()
                    .left()
            })
        })
    };
    let end = query(cx, url.len());
    assert!(
        end > bounds.center().x && end < bounds.right(),
        "{end:?} {bounds:?}"
    );
    cx.simulate_keystrokes("home");
    assert_eq!(query(cx, 0), bounds.left());
    cx.simulate_keystrokes("end shift-home");
    cx.simulate_input("a");
    input.read_with(cx, |input, _| assert_eq!(input.text(), "a"));
}

#[gpui::test]
fn system_unmark_commits_once_and_updates_the_active_query(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    view.update(cx, |v, cx| {
        v.switch_view(super::LauncherView::QuickShortcutForm, cx)
    });
    let input = view.read_with(cx, |v, _| v.active_input().unwrap().clone());
    cx.update(|window, app| {
        input.update(app, |i, cx| {
            i.replace_and_mark_text_in_range(None, "xiang", None, window, cx);
            i.replace_and_mark_text_in_range(None, "项目", None, window, cx);
        })
    });
    cx.run_until_parked();
    view.read_with(cx, |v, _| assert_eq!(v.state.shortcut_form.name, ""));
    let before = view.read_with(cx, |v, _| v.activation_epoch);
    cx.update(|window, app| {
        input.update(app, |i, cx| {
            i.unmark_text(window, cx);
            i.unmark_text(window, cx);
        })
    });
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert_eq!(v.state.shortcut_form.name, "项目");
        assert_eq!(v.activation_epoch, before + 1);
    });
}

#[gpui::test]
fn backspace_removes_one_entire_composed_grapheme(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    cx.simulate_input("文👨‍👩‍👧🇨🇳");
    for expected in ["文👨‍👩‍👧", "文"] {
        cx.simulate_keystrokes("backspace");
        view.read_with(cx, |v, app| {
            assert_eq!(v.search_input.read(app).text(), expected)
        });
    }
}

#[gpui::test]
fn marked_text_after_a_long_prefix_uses_the_scrolled_layout(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let input = view.read_with(cx, |v, _| v.search_input.clone());
    cx.update(|_, app| app.write_to_clipboard(ClipboardItem::new_string("Wi".repeat(150))));
    cx.simulate_keystrokes("ctrl-v");
    cx.update(|window, app| {
        input.update(app, |i, cx| {
            i.replace_and_mark_text_in_range(None, "项目", None, window, cx)
        })
    });
    cx.run_until_parked();
    let mut bounds = cx.debug_bounds("launcher-input").unwrap();
    bounds.origin.x += px(8.);
    bounds.size.width -= px(16.);
    cx.update(|window, app| {
        input.update(app, |i, cx| {
            let range = i.marked_text_range(window, cx).unwrap();
            let anchor = i
                .bounds_for_range(range.clone(), bounds, window, cx)
                .unwrap();
            assert!(anchor.left() > bounds.center().x && anchor.right() <= bounds.right());
            assert_eq!(
                i.character_index_for_point(anchor.origin, window, cx),
                Some(range.start)
            );
        })
    });
}
