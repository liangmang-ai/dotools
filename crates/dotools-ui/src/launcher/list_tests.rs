use super::{
    LauncherView,
    window_tests::{setup, wait_for},
};
use dotools_platform::DiscoveredApp;
use dotools_protocol::{ClipboardPolicy, ScheduleSpec};
use gpui::{ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext, point, px};

fn scroll_to_end(cx: &mut VisualTestContext, panel: &'static str) {
    let area = cx.debug_bounds(panel).unwrap();
    cx.simulate_event(ScrollEvent {
        position: area.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-5000.))),
        ..Default::default()
    });
}

#[gpui::test]
fn keyboard_selection_and_actions_stay_visible_above_the_footer(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let apps: Vec<_> = (1..=9)
        .map(|i| DiscoveredApp {
            app_id: format!("notes-{i}"),
            name: format!("Notes {i}"),
            path: format!("Notes {i}"),
            icon: None,
            localized_name: None,
        })
        .collect();
    view.read_with(cx, |view, _| {
        view.service.index_discovered_apps(&apps).unwrap()
    });
    cx.simulate_input("notes");
    cx.simulate_keystrokes("up tab");
    view.read_with(cx, |view, _| assert_eq!(view.state.selected_index, 8));
    let last = cx.debug_bounds("search-row-8").unwrap();
    let actions = cx.debug_bounds("search-actions").unwrap();
    let footer = cx.debug_bounds("status-bar").unwrap();
    assert!(
        last.bottom() <= actions.top(),
        "last {last:?} actions {actions:?}"
    );
    assert!(actions.bottom() <= footer.top(), "{actions:?} {footer:?}");
    assert!(footer.bottom() <= px(480.));
    cx.simulate_keystrokes("escape down");
    let first = cx.debug_bounds("search-row-0").unwrap();
    assert!(first.top() >= cx.debug_bounds("search-scroll").unwrap().top());
    scroll_to_end(cx, "search-scroll");
    cx.simulate_keystrokes("enter");
    assert!(view.read_with(cx, |view, _| view.is_visible()));
    assert!(
        cx.debug_bounds("search-row-0").unwrap().top()
            >= cx.debug_bounds("search-scroll").unwrap().top()
    );
}

#[gpui::test]
async fn long_clipboard_and_reminder_lists_scroll_to_their_last_row(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |view, _| view.service.clone());
    let policy = ClipboardPolicy {
        enabled: true,
        min_free_disk_bytes: 0,
        ..Default::default()
    };
    for i in 0..12 {
        let text = format!("entry {i}\n{}", "line\n".repeat(24));
        super::window_tests::fixture_storage(cx)
            .record_text_clipboard(&policy, &text, None)
            .unwrap();
        service
            .create_reminder_ui(
                format!("Reminder {i}"),
                ScheduleSpec::RelativeSeconds { delay_seconds: 600 },
            )
            .await
            .unwrap();
    }
    view.update(cx, |view, cx| view.switch_view(LauncherView::Clipboard, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("clipboard-row-0").unwrap().size.height < px(60.));
    scroll_to_end(cx, "clipboard-scroll");
    let clip = cx.debug_bounds("clipboard-row-11").unwrap();
    assert_eq!(
        clip.intersect(&cx.debug_bounds("clipboard-scroll").unwrap()),
        clip
    );
    assert!(cx.debug_bounds("status-bar").unwrap().bottom() <= px(480.));

    view.update(cx, |view, cx| view.switch_view(LauncherView::Reminders, cx));
    wait_for(&view, cx, |view| view.reminders.len() == 12);
    scroll_to_end(cx, "reminder-scroll");
    let last = cx.debug_bounds("reminder-delete-11").unwrap();
    assert!(last.is_contained_within(&cx.debug_bounds("reminder-scroll").unwrap()));
    cx.simulate_click(last.center(), Default::default());
    wait_for(&view, cx, |view| view.reminders.len() == 11);
}

#[gpui::test]
fn clipboard_paging_preserves_the_query_and_reaches_older_matches(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let policy = ClipboardPolicy {
        enabled: true,
        min_free_disk_bytes: 0,
        ..Default::default()
    };
    for i in 0..35 {
        super::window_tests::fixture_storage(cx)
            .record_text_clipboard(&policy, &format!("Entry {i}"), None)
            .unwrap();
    }
    super::window_tests::fixture_storage(cx)
        .record_text_clipboard(&policy, "unrelated", None)
        .unwrap();
    view.update(cx, |view, cx| view.switch_view(LauncherView::Clipboard, cx));
    cx.simulate_input("entry");
    let first = view.read_with(cx, |v, _| {
        assert_eq!(v.clipboard_total, 35);
        assert_eq!(v.clipboard_items.len(), 30);
        v.clipboard_items.clone()
    });
    let next = cx.debug_bounds("clipboard-next").unwrap().center();
    cx.simulate_click(next, Default::default());
    view.read_with(cx, |v, _| {
        assert_eq!(v.clipboard_items.len(), 5);
        assert!(v.clipboard_items.iter().all(|i| !first.contains(i)));
        assert_eq!(v.clipboard_total, 35);
    });
    let prev = cx.debug_bounds("clipboard-prev").unwrap().center();
    cx.simulate_click(prev, Default::default());
    assert_eq!(view.read_with(cx, |v, _| v.clipboard_items.clone()), first);
}

#[gpui::test]
fn clipboard_pin_and_capture_toggle_keep_the_current_filter(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let storage = super::window_tests::fixture_storage(cx);
    let policy = ClipboardPolicy {
        enabled: true,
        min_free_disk_bytes: 0,
        ..Default::default()
    };
    for text in ["alpha", "beta"] {
        storage.record_text_clipboard(&policy, text, None).unwrap();
    }
    view.update(cx, |v, cx| v.switch_view(LauncherView::Clipboard, cx));
    cx.simulate_input("alpha");
    for (selector, pinned) in [("cb-pin-0", true), ("cb-toggle", true), ("cb-pin-0", false)] {
        let target = cx.debug_bounds(selector).unwrap().center();
        cx.simulate_click(target, Default::default());
        view.read_with(cx, |v, app| {
            assert_eq!(v.search_input.read(app).text(), "alpha");
            assert_eq!(v.clipboard_total, 1);
            assert_eq!(v.clipboard_items[0].text_content.as_deref(), Some("alpha"));
            assert_eq!(v.clipboard_items[0].pinned, pinned);
        });
    }
}
