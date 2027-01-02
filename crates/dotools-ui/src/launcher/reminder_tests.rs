use super::{
    LauncherView, ScheduleSpec,
    home_tests::click,
    keyboard_tests::tab_to,
    window_tests::{accessibility_nodes, setup, wait_for},
};
use gpui::TestAppContext;

#[gpui::test]
fn reminder_empty_title_is_an_example_not_a_default(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    click(cx, "tab-reminders");
    view.read_with(cx, |v, _| {
        assert_eq!(v.reminder_footer(), crate::messages::reminder_keys())
    });
    cx.simulate_keystrokes("enter");
    view.read_with(cx, |v, _| {
        assert_eq!(
            v.state.status_message.as_deref(),
            Some(crate::messages::title_required())
        )
    });
    click(cx, "rem-quick-add");
    assert!(cx.debug_bounds("rem-quick-error").is_some());
    cx.simulate_input("Tea");
    assert!(cx.debug_bounds("rem-quick-error").is_none());
    view.read_with(cx, |v, _| {
        assert_eq!(v.reminder_footer(), crate::messages::reminder_quick_keys())
    });
    cx.simulate_keystrokes("enter");
    wait_for(&view, cx, |v| v.reminder_page.items.len() == 1);
    view.read_with(cx, |v, _| assert_eq!(v.reminder_page.items[0].title, "Tea"));
}

#[gpui::test]
async fn reminder_enter_edits_and_explicit_cancel_still_needs_confirmation(
    cx: &mut TestAppContext,
) {
    let (view, cx) = setup(cx);
    cx.simulate_accessibility_activation();
    let svc = view.read_with(cx, |v, _| v.service.clone());
    for title in ["Tea", "Dinner"] {
        svc.create_reminder_ui(
            title.into(),
            ScheduleSpec::RelativeSeconds { delay_seconds: 600 },
        )
        .await
        .unwrap();
    }
    click(cx, "tab-reminders");
    wait_for(&view, cx, |v| v.reminder_page.items.len() == 2);
    cx.simulate_keystrokes("down");
    view.read_with(cx, |v, _| {
        assert_eq!(v.reminder_footer(), crate::messages::reminder_edit_keys())
    });
    cx.simulate_keystrokes("enter");
    assert!(cx.debug_bounds("rem-save").is_some());
    view.read_with(cx, |v, _| {
        assert_eq!(v.reminder_footer(), crate::messages::reminder_save_keys())
    });
    assert!(cx.debug_bounds("removal-confirm").is_none());
    cx.simulate_keystrokes("enter enter");
    wait_for(&view, cx, |v| !v.reminder_page.busy);
    view.read_with(cx, |v, _| assert!(v.pending_removal.is_none()));
    tab_to(cx, crate::messages::schedule());
    tab_to(cx, "更多");
    tab_to(cx, crate::messages::edit());
    tab_to(cx, &crate::messages::cancel_item("Tea"));
    cx.simulate_keystrokes("enter enter");
    assert!(cx.debug_bounds("removal-confirm").is_some());
    cx.simulate_keystrokes("escape");
    view.read_with(cx, |v, _| assert_eq!(v.reminder_page.items.len(), 2));
}

#[gpui::test]
async fn reminder_soonest_first_with_recent_edits_available(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let svc = view.read_with(cx, |v, _| v.service.clone());
    for (title, delay) in [("Soon", 600), ("Later", 86400)] {
        svc.create_reminder_ui(
            title.into(),
            ScheduleSpec::RelativeSeconds {
                delay_seconds: delay,
            },
        )
        .await
        .unwrap();
    }
    view.update(cx, |v, cx| v.switch_view(LauncherView::Reminders, cx));
    wait_for(&view, cx, |v| v.reminder_page.items.len() == 2);
    view.read_with(cx, |v, _| {
        assert_eq!(v.reminder_page.items[0].title, "Soon")
    });
    click(cx, "rem-sort-edited");
    view.read_with(cx, |v, _| {
        assert_eq!(v.reminder_page.items[0].title, "Later")
    });
    click(cx, "rem-sort-next");
    view.read_with(cx, |v, _| {
        assert_eq!(v.reminder_page.items[0].title, "Soon")
    });
}

#[gpui::test]
fn reminder_presets_validate_the_correct_field_and_preview_the_schedule(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    cx.simulate_accessibility_activation();
    click(cx, "tab-reminders");
    cx.simulate_input("Tea");
    click(cx, "rem-new");
    cx.simulate_keystrokes("tab ctrl-a");
    cx.simulate_input("25:99");
    click(cx, "rem-save");
    view.read_with(cx, |v, _| assert!(v.state.status_message.is_some()));
    click(cx, "rem-preset-09:00");
    cx.simulate_keystrokes("tab");
    view.read_with(cx, |v, _| assert!(v.state.status_message.is_none()));
    assert!(accessibility_nodes(cx).iter().any(|n| {
        n["label"]
            .as_str()
            .is_some_and(|s| s.contains("每天") && s.contains("周末") && s.contains("09:00"))
    }));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("bad-zone");
    click(cx, "rem-save");
    click(cx, "rem-preset-09:00");
    view.read_with(cx, |v, _| {
        assert_eq!(
            v.state.status_message.as_deref(),
            Some(crate::messages::invalid_zone())
        )
    });
    click(cx, "rem-field-2");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("北京");
    click(cx, "rem-zone-Asia/Shanghai");
    click(cx, "rem-weekdays");
    for id in [
        "rem-save",
        "rem-date-6",
        "rem-preview",
        "rem-preset-09:00",
        "rem-zone-Asia/Shanghai",
    ] {
        let bounds = cx.debug_bounds(id).unwrap();
        assert!(
            bounds.bottom() <= gpui::px(480.) && bounds.right() <= gpui::px(720.),
            "{id}: {bounds:?}"
        );
    }
    click(cx, "rem-save");
    wait_for(&view, cx, |v| v.reminder_page.items.len() == 1);
    view.read_with(cx, |v, _| {
        let rem = &v.reminder_page.items[0];
        assert_eq!(
            serde_json::to_value(&rem.schedule).unwrap()["kind"],
            "weekdays"
        );
        assert!(v.reminder_page.info[&rem.id].contains("周一至周五"));
    });
}

#[gpui::test]
fn reminder_tomorrow_and_named_zone_show_the_date_before_save(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    cx.simulate_accessibility_activation();
    click(cx, "tab-reminders");
    cx.simulate_input("Tea");
    click(cx, "rem-new");
    cx.simulate_keystrokes("tab ctrl-a");
    cx.simulate_input("明天 9:00");
    cx.simulate_keystrokes("tab ctrl-a");
    cx.simulate_input("北京时间");
    let tomorrow = jiff::tz::TimeZone::get("Asia/Shanghai")
        .unwrap()
        .to_datetime(jiff::Timestamp::now())
        .date()
        .tomorrow()
        .unwrap();
    assert!(
        accessibility_nodes(cx).iter().any(|n| n["label"]
            .as_str()
            .is_some_and(|s| s.contains(&format!("{tomorrow} 09:00"))
                && s.contains("Asia/Shanghai")
                && s.contains("一次")))
    );
    view.read_with(cx, |v, _| assert!(v.reminder_page.items.is_empty()));
    click(cx, "rem-next-week");
    click(cx, "rem-prev-week");
    click(cx, "rem-date-2");
    click(cx, "rem-save");
    wait_for(&view, cx, |v| v.reminder_page.items.len() == 1);
    view.read_with(cx, |v, _| {
        let ScheduleSpec::Absolute { fire_at, timezone } = &v.reminder_page.items[0].schedule
        else {
            panic!()
        };
        assert_eq!(timezone, "Asia/Shanghai");
        assert_eq!(
            fire_at.format("%Y-%m-%d %H:%M").to_string(),
            format!("{} 01:00", tomorrow.tomorrow().unwrap())
        );
    });
}

#[gpui::test]
fn reminder_notification_test_is_explicit_and_submission_is_not_delivery(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    cx.simulate_accessibility_activation();
    click(cx, "tab-reminders");
    assert!(
        accessibility_nodes(cx)
            .iter()
            .any(|n| n["label"].as_str().is_some_and(|s| s.contains("权限未知")))
    );
    click(cx, "rem-more");
    assert!(cx.debug_bounds("rem-troubleshooting").is_some());
    click(cx, "rem-test-notification");
    wait_for(&view, cx, |v| {
        v.state
            .status_message
            .as_deref()
            .is_some_and(|m| m.contains("已提交系统，未确认送达"))
    });
}
