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
fn keyboard_selection_stays_visible_without_actions_or_footer(cx: &mut TestAppContext) {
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
    super::window_tests::settle_query(cx);
    cx.simulate_keystrokes("up");
    let viewport = cx.debug_bounds("search-scroll").unwrap();
    let row = cx.debug_bounds("search-row-8").unwrap();
    // Minimal scrolling aligns the bottom edges exactly. GPUI's point
    // containment excludes that edge, even when the whole row is visible.
    assert!(
        row.top() >= viewport.top() && row.bottom() <= viewport.bottom(),
        "{row:?} outside {viewport:?}"
    );
    cx.simulate_keystrokes("tab");
    view.read_with(cx, |view, _| assert_eq!(view.state.selected_index, 8));
    let last = cx.debug_bounds("search-row-8").unwrap();
    assert!(cx.debug_bounds("search-actions").is_none());
    assert!(cx.debug_bounds("status-bar").is_none());
    assert_eq!(last, row);
    cx.simulate_keystrokes("down");
    let first = cx.debug_bounds("search-row-0").unwrap();
    assert!(first.top() >= cx.debug_bounds("search-scroll").unwrap().top());
    // All nine results fit the normal search window. Restrict its viewport
    // before testing the reveal-first guard for manual scrolling.
    cx.simulate_resize(gpui::size(px(720.), px(260.)));
    cx.run_until_parked();
    scroll_to_end(cx, "search-scroll");
    assert!(
        cx.debug_bounds("search-row-0").unwrap().top()
            < cx.debug_bounds("search-scroll").unwrap().top()
    );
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
    wait_for(&view, cx, |view| view.reminder_page.items.len() == 12);
    scroll_to_end(cx, "reminder-scroll");
    let last = cx.debug_bounds("reminder-delete-11").unwrap();
    assert!(last.is_contained_within(&cx.debug_bounds("reminder-scroll").unwrap()));
    cx.simulate_click(last.center(), Default::default());
    let confirm = cx.debug_bounds("removal-confirm").unwrap().center();
    cx.simulate_click(confirm, Default::default());
    wait_for(&view, cx, |view| view.reminder_page.items.len() == 11);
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
    super::window_tests::settle_query(cx);
    let first = view.read_with(cx, |v, _| {
        assert_eq!(v.clipboard_page.total, 35);
        assert_eq!(v.clipboard_page.items.len(), 30);
        v.clipboard_page.items.clone()
    });
    let next = cx.debug_bounds("clipboard-next").unwrap().center();
    cx.simulate_click(next, Default::default());
    view.read_with(cx, |v, _| {
        assert_eq!(v.clipboard_page.items.len(), 5);
        assert!(v.clipboard_page.items.iter().all(|i| !first.contains(i)));
        assert_eq!(v.clipboard_page.total, 35);
    });
    let prev = cx.debug_bounds("clipboard-prev").unwrap().center();
    cx.simulate_click(prev, Default::default());
    assert_eq!(
        view.read_with(cx, |v, _| v.clipboard_page.items.clone()),
        first
    );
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
    super::window_tests::settle_query(cx);
    for (selector, pinned) in [("cb-pin-0", true), ("cb-toggle", true), ("cb-pin-0", false)] {
        let target = cx.debug_bounds(selector).unwrap().center();
        cx.simulate_click(target, Default::default());
        view.read_with(cx, |v, app| {
            assert_eq!(v.search_input.read(app).text(), "alpha");
            assert_eq!(v.clipboard_page.total, 1);
            assert_eq!(v.clipboard_page.items[0].preview.as_deref(), Some("alpha"));
            assert_eq!(v.clipboard_page.items[0].pinned, pinned);
        });
    }
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    if selector.starts_with("tab-")
        && cx.debug_bounds(selector).is_none()
        && let Some(toggle) = cx.debug_bounds("nav-menu-toggle")
    {
        cx.simulate_click(toggle.center(), Default::default());
    }
    let target = cx.debug_bounds(selector).unwrap().center();
    cx.simulate_click(target, Default::default());
}

#[gpui::test]
fn clipboard_removal_requires_confirmation_and_preserves_unrelated_entries(
    cx: &mut TestAppContext,
) {
    let (view, cx) = setup(cx);
    let storage = super::window_tests::fixture_storage(cx);
    let policy = ClipboardPolicy {
        enabled: true,
        min_free_disk_bytes: 0,
        ..Default::default()
    };
    for text in ["alpha", "beta", "gamma"] {
        storage.record_text_clipboard(&policy, text, None).unwrap();
    }
    view.update(cx, |v, cx| v.switch_view(LauncherView::Clipboard, cx));
    cx.simulate_input("alpha");
    super::window_tests::settle_query(cx);
    click(cx, "cb-pin-0");
    click(cx, "cb-clear");
    assert_eq!(storage.list_clipboard(None, 20).unwrap().len(), 3);
    cx.simulate_keystrokes("escape");
    assert_eq!(storage.list_clipboard(None, 20).unwrap().len(), 3);
    click(cx, "cb-clear");
    click(cx, "removal-confirm");
    let items = storage.list_clipboard(None, 20).unwrap();
    assert_eq!(items.len(), 1);
    assert!(items[0].pinned);
    storage
        .record_text_clipboard(&policy, "keep", None)
        .unwrap();
    click(cx, "cb-delete-0");
    click(cx, "removal-cancel");
    assert_eq!(storage.list_clipboard(None, 20).unwrap().len(), 2);
    click(cx, "cb-delete-0");
    click(cx, "removal-confirm");
    let remaining = storage.list_clipboard(None, 20).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].text_content.as_deref(), Some("keep"));
    view.read_with(cx, |v, app| {
        assert_eq!(v.search_input.read(app).text(), "alpha");
        assert!(v.clipboard_page.items.is_empty());
    });
}

#[gpui::test]
fn stale_clipboard_pin_reports_the_error(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let storage = super::window_tests::fixture_storage(cx);
    let policy = ClipboardPolicy {
        enabled: true,
        min_free_disk_bytes: 0,
        ..Default::default()
    };
    storage
        .record_text_clipboard(&policy, "alpha", None)
        .unwrap();
    view.update(cx, |v, cx| v.switch_view(LauncherView::Clipboard, cx));
    cx.run_until_parked();
    storage.clear_clipboard(false).unwrap();
    click(cx, "cb-pin-0");
    view.read_with(cx, |v, _| {
        assert!(v.state.status_message.as_ref().unwrap().contains("失败"));
        assert!(v.clipboard_page.items.is_empty());
    });
}

#[gpui::test]
fn paused_reminders_can_be_removed_or_rescheduled_with_a_new_time(cx: &mut TestAppContext) {
    use dotools_protocol::{ReminderDefinition, ReminderDefinitionStatus};
    let (view, cx) = setup(cx);
    let storage = super::window_tests::fixture_storage(cx);
    let now = chrono::Utc::now();
    for id in ["remove", "resume", "damaged"] {
        storage
            .insert_reminder_with_occurrence(
                &ReminderDefinition {
                    id: id.into(),
                    title: id.into(),
                    status: ReminderDefinitionStatus::Paused,
                    schedule: ScheduleSpec::RelativeSeconds { delay_seconds: 60 },
                    revision: 1,
                    body: None,
                    missed_policy: Default::default(),
                    on_click_action: None,
                    created_by_client: None,
                    created_at: now,
                    updated_at: now,
                },
                None,
            )
            .unwrap();
    }
    rusqlite::Connection::open(&storage.paths().db_path)
        .unwrap()
        .execute(
            "UPDATE reminders SET schedule_json='broken' WHERE id='damaged'",
            [],
        )
        .unwrap();
    view.update(cx, |v, cx| v.switch_view(LauncherView::Reminders, cx));
    wait_for(&view, cx, |v| v.reminder_page.items.len() == 2);
    assert!(cx.debug_bounds("reminder-degraded").is_some());
    view.read_with(cx, |v, _| {
        let info = &v.reminder_page.info["resume"];
        assert!(
            info.contains("已暂停") && info.contains("时间无效"),
            "{info}"
        );
    });
    click(cx, "reminder-delete-0");
    click(cx, "removal-confirm");
    wait_for(&view, cx, |v| v.reminder_page.items.len() == 1);
    assert_eq!(
        storage.get_reminder("remove").unwrap().unwrap().status,
        ReminderDefinitionStatus::Cancelled
    );
    click(cx, "reminder-edit-0");
    click(cx, "rem-save");
    assert!(cx.debug_bounds("rem-save").is_some());
    assert!(storage.list_reminders(false).unwrap().is_empty());
    click(cx, "rem-field-1");
    cx.simulate_input("5m");
    click(cx, "rem-save");
    wait_for(&view, cx, |v| {
        v.reminder_page.items[0].status == ReminderDefinitionStatus::Enabled
    });
    let active = storage.list_reminders(false).unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].revision, 2);
    assert_eq!(
        active[0].schedule,
        ScheduleSpec::RelativeSeconds { delay_seconds: 300 }
    );
    let events = storage.list_occurrences(Some("resume")).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].definition_revision, 2);
}

#[gpui::test]
async fn stale_reminder_cancellation_leaves_new_revision_intact(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |v, _| v.service.clone());
    let def = service
        .create_reminder_ui(
            "Walk".into(),
            ScheduleSpec::RelativeSeconds { delay_seconds: 600 },
        )
        .await
        .unwrap();
    view.update(cx, |v, cx| v.switch_view(LauncherView::Reminders, cx));
    wait_for(&view, cx, |v| v.reminder_page.items.len() == 1);
    click(cx, "reminder-delete-0");
    super::window_tests::fixture_storage(cx)
        .update_reminder_cas_with_occurrence(
            dotools_storage::reminders::ReminderMutation {
                id: &def.id,
                expected_revision: def.revision,
                actor: "host_ui",
            },
            Some("Walk later".into()),
            None,
            None,
            |_, _| Ok(None),
        )
        .unwrap();
    click(cx, "removal-confirm");
    wait_for(&view, cx, |v| {
        v.reminder_page
            .items
            .first()
            .is_some_and(|r| r.title == "Walk later")
    });
    view.read_with(cx, |v, _| {
        assert!(v.state.status_message.as_ref().unwrap().contains("更新"))
    });
}

#[gpui::test]
fn schedule_and_edit_a_daily_reminder_from_the_window(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    view.update(cx, |v, cx| v.switch_view(LauncherView::Reminders, cx));
    cx.simulate_input("Dinner");
    click(cx, "rem-new");
    click(cx, "rem-field-1");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("19:45");
    cx.simulate_keystrokes("tab ctrl-a");
    cx.simulate_input("Asia/Shanghai");
    click(cx, "rem-save");
    wait_for(&view, cx, |v| v.reminder_page.items.len() == 1);
    view.read_with(cx, |v, _| {
        let def = &v.reminder_page.items[0];
        assert_eq!(def.title, "Dinner");
        assert_eq!(
            def.schedule,
            ScheduleSpec::Daily {
                hour: 19,
                minute: 45,
                timezone: "Asia/Shanghai".into(),
                follow_current_timezone: false
            }
        );
    });
    click(cx, "reminder-edit-0");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Tea");
    cx.simulate_keystrokes("tab ctrl-a");
    cx.simulate_input("25:99");
    click(cx, "rem-save");
    assert!(cx.debug_bounds("rem-save").is_some());
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("16:15");
    cx.simulate_keystrokes("ctrl-enter");
    wait_for(&view, cx, |v| v.reminder_page.items[0].revision == 2);
    view.read_with(cx, |v, _| {
        assert_eq!(v.reminder_page.items[0].title, "Tea");
        assert_eq!(
            v.reminder_page.items[0].schedule,
            ScheduleSpec::Daily {
                hour: 16,
                minute: 15,
                timezone: "Asia/Shanghai".into(),
                follow_current_timezone: false
            }
        );
    });
}

#[gpui::test]
async fn interrupted_reminder_shows_terminal_uncertainty_and_user_check(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let svc = view.read_with(cx, |v, _| v.service.clone());
    let mut def = svc
        .create_reminder_ui(
            "Meeting".into(),
            ScheduleSpec::RelativeSeconds { delay_seconds: 1 },
        )
        .await
        .unwrap();
    let storage = super::window_tests::fixture_storage(cx);
    let mut event = storage
        .list_occurrences(Some(&def.id))
        .unwrap()
        .pop()
        .unwrap();
    event.status = dotools_protocol::OccurrenceStatus::OutcomeUnknown;
    def.status = dotools_protocol::ReminderDefinitionStatus::Completed;
    let (info, _) = super::reminder_details::descriptions(std::slice::from_ref(&def), &[event]);
    let line = &info[&def.id];
    assert!(
        line.contains("结果未知") && line.contains("已结束") && line.contains("请确认"),
        "{line}"
    );
    assert!(!line.contains("下次"));
}

#[gpui::test]
async fn reminder_list_uses_current_schedule_and_last_delivery_result(cx: &mut TestAppContext) {
    use dotools_protocol::OccurrenceStatus;
    let (view, cx) = setup(cx);
    let svc = view.read_with(cx, |v, _| v.service.clone());
    let def = svc
        .create_reminder_ui(
            "Meeting".into(),
            ScheduleSpec::Daily {
                hour: 8,
                minute: 30,
                timezone: "Asia/Shanghai".into(),
                follow_current_timezone: false,
            },
        )
        .await
        .unwrap();
    let storage = super::window_tests::fixture_storage(cx);
    let mut previous = storage
        .list_occurrences(Some(&def.id))
        .unwrap()
        .pop()
        .unwrap();
    previous.occurrence_id = "previous".into();
    previous.scheduled_for -= chrono::Duration::days(1);
    previous.updated_at = previous.scheduled_for;
    previous.status = OccurrenceStatus::Submitted;
    storage.upsert_occurrence(&previous).unwrap();
    let mut later = previous.clone();
    later.occurrence_id = "later".into();
    later.status = OccurrenceStatus::Scheduled;
    later.scheduled_for += chrono::Duration::hours(28);
    storage.upsert_occurrence(&later).unwrap();
    view.update(cx, |v, cx| v.switch_view(LauncherView::Reminders, cx));
    wait_for(&view, cx, |v| v.reminder_page.items.len() == 1);
    view.read_with(cx, |v, _| {
        let line = &v.reminder_page.info[&def.id];
        assert!(
            line.contains("每天 08:30")
                && line.contains("08:30:00 Asia/Shanghai")
                && line.contains("UTC+08"),
            "{line}"
        );
        assert!(line.contains("上次已提交系统，未确认送达"), "{line}");
    });
    previous.status = OccurrenceStatus::Failed;
    previous.error_message = Some("private text".into());
    let mut exhausted = previous.clone();
    exhausted.daily_retry = 2;
    exhausted.scheduled_for = chrono::Utc::now();
    let describe = |events: &[dotools_protocol::ReminderOccurrence]| {
        super::reminder_details::descriptions(std::slice::from_ref(&def), events).0[&def.id].clone()
    };
    assert!(describe(&[exhausted]).contains("今天未送达"));
    let mut retry = later.clone();
    retry.daily_retry = 1;
    assert!(describe(&[previous.clone(), retry]).contains("等待重试"));
    storage.upsert_occurrence(&previous).unwrap();
    click(cx, "reminder-edit-0");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Meeting renamed");
    click(cx, "rem-save");
    wait_for(&view, cx, |v| v.reminder_page.items[0].revision == 2);
    view.read_with(cx, |v, _| {
        let line = &v.reminder_page.info[&def.id];
        assert!(
            line.contains("08:30:00 Asia/Shanghai") && line.contains("上次发送失败"),
            "{line}"
        );
        assert!(!line.contains("private text"));
    });
}

#[gpui::test]
fn absolute_reminder_uses_the_selected_zone_and_detects_revision_conflicts(
    cx: &mut TestAppContext,
) {
    let (view, cx) = setup(cx);
    click(cx, "tab-reminders");
    click(cx, "rem-new");
    cx.simulate_input("Meeting");
    let date = (chrono::Utc::now() + chrono::Duration::days(3)).date_naive();
    cx.simulate_keystrokes("tab ctrl-a");
    cx.simulate_input(&format!("{date} 14:15"));
    cx.simulate_keystrokes("tab ctrl-a");
    cx.simulate_input("Asia/Shanghai");
    click(cx, "rem-save");
    wait_for(&view, cx, |v| v.reminder_page.items.len() == 1);
    let def = view.read_with(cx, |v, _| v.reminder_page.items[0].clone());
    assert_eq!(
        def.schedule,
        ScheduleSpec::Absolute {
            fire_at: date.and_hms_opt(6, 15, 0).unwrap().and_utc(),
            timezone: "Asia/Shanghai".into()
        }
    );
    click(cx, "reminder-edit-0");
    super::window_tests::fixture_storage(cx)
        .update_reminder_cas_with_occurrence(
            dotools_storage::reminders::ReminderMutation {
                id: &def.id,
                expected_revision: def.revision,
                actor: "host_ui",
            },
            Some("Changed remotely".into()),
            None,
            None,
            |_, _| Ok(None),
        )
        .unwrap();
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Stale edit");
    click(cx, "rem-save");
    wait_for(&view, cx, |v| v.reminder_page.items[0].revision == 2);
    view.read_with(cx, |v, app| {
        assert_eq!(v.reminder_page.items[0].title, "Changed remotely");
        assert!(
            v.state
                .status_message
                .as_ref()
                .unwrap()
                .contains("记录已更新")
        );
        assert_eq!(v.active_input().unwrap().read(app).text(), "Stale edit");
    });
}
