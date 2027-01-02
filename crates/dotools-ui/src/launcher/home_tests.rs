use super::LauncherView;
use super::window_tests::{Fixture, fixture_storage, settle_query, setup, wait_for};
use crate::theme::LauncherThemeMode;
use dotools_platform::DiscoveredApp;
use dotools_protocol::{ItemId, ItemKind, ItemTarget, ScheduleSpec, sha256_hex};
use gpui::{
    EntityInputHandler, KeyDownEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent,
    MouseUpEvent, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext, point, px, size,
};

pub(super) fn click(cx: &mut VisualTestContext, selector: &'static str) {
    if selector.starts_with("tab-")
        && cx.debug_bounds(selector).is_none()
        && let Some(toggle) = cx.debug_bounds("nav-menu-toggle")
    {
        cx.simulate_click(toggle.center(), Modifiers::none());
    }
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing selector `{selector}`"));
    cx.simulate_click(bounds.center(), Modifiers::none());
}

fn right_click(cx: &mut VisualTestContext, selector: &'static str) {
    let position = cx.debug_bounds(selector).unwrap().center();
    cx.simulate_event(MouseDownEvent {
        position,
        button: MouseButton::Right,
        click_count: 1,
        ..Default::default()
    });
    cx.simulate_event(MouseUpEvent {
        position,
        button: MouseButton::Right,
        click_count: 1,
        ..Default::default()
    });
}

fn drive_tokio(cx: &mut VisualTestContext) {
    for _ in 0..8 {
        cx.read(|app| {
            app.global::<Fixture>()
                .runtime
                .block_on(tokio::task::yield_now())
        });
        cx.run_until_parked();
    }
}

fn assert_no_launches(cx: &mut VisualTestContext) {
    drive_tokio(cx);
    cx.read(|app| {
        assert!(
            app.global::<Fixture>().launches.try_recv().is_err(),
            "unexpected application activation"
        );
    });
}

fn seed_recent_apps(
    launcher: &gpui::Entity<super::LauncherWindow>,
    cx: &mut VisualTestContext,
    count: usize,
) {
    let apps: Vec<DiscoveredApp> = (1..=count)
        .map(|i| {
            let path = format!("/Applications/App{i:02}.app");
            DiscoveredApp {
                app_id: format!("app:{}", sha256_hex(path.as_bytes())),
                name: format!("App{i:02}"),
                localized_name: None,
                path,
                icon: None,
            }
        })
        .collect();
    let storage = fixture_storage(cx);
    launcher.update(cx, |view, cx| {
        view.service.index_discovered_apps(&apps).unwrap();
        for app in &apps {
            // History stores the selected search result ID, not the platform app ID.
            let indexed = view.service.search_local(&app.name, 1).unwrap().remove(0);
            storage
                .record_history_launch(
                    &indexed.id,
                    ItemKind::Application,
                    &app.name,
                    None,
                    &ItemTarget::Application {
                        app_id: app.app_id.clone(),
                        path: app.path.clone(),
                    },
                )
                .unwrap();
        }
        view.refresh_search(cx);
        cx.notify();
    });
    cx.run_until_parked();
}

#[gpui::test]
fn rechecking_identical_icons_preserves_the_gpui_decoded_asset(cx: &mut TestAppContext) {
    use gpui::{Image, ImageFormat, ImageSource};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let (launcher, cx) = setup(cx);
    let path = "/Applications/App01.app";
    let png = super::icons::encode_rgba32_png(2, 2, &[255; 16]).unwrap();
    launcher.update(cx, |view, _| {
        view.test_icon_loader = Some(Arc::new(move |_, _| {
            Some(Arc::new(Image::from_bytes(ImageFormat::Png, png.clone())))
        }));
    });
    seed_recent_apps(&launcher, cx, 1);
    launcher.update(cx, |view, cx| {
        let original = view.icon_cache.peek_image(path).unwrap().clone();
        let source = ImageSource::Image(original.clone());
        assert!(source.is_asset_cached(cx));
        let expired = Instant::now() - Duration::from_secs(61);
        view.icon_cache
            .insert(path.into(), Some(original.clone()), expired);
        assert!(view.icon_cache.needs_load(path, Instant::now()));
        view.schedule_icon_loads_for_visible_items(cx);
        assert!(
            source.is_asset_cached(cx),
            "recheck evicted the decoded icon"
        );
        assert!(Arc::ptr_eq(
            view.icon_cache.peek_image(path).unwrap(),
            &original
        ));
        assert!(!view.icon_cache.needs_load(path, Instant::now()));
    });
}

#[gpui::test]
fn fallback_icons_meet_normal_text_contrast_for_all_tile_colors(cx: &mut TestAppContext) {
    use super::icons::{fallback_glyph_color, fallback_icon_tile};
    use crate::theme::contrast_ratio;

    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 1);
    let mut item = launcher.read_with(cx, |view, _| view.state.items[0].clone());
    let check = |item: &dotools_protocol::SearchItem| {
        let (_, background) = fallback_icon_tile(item);
        let text = fallback_glyph_color(background);
        let ratio = contrast_ratio(text, background);
        assert!(ratio >= 4.5, "{text:06x} on {background:06x}: {ratio:.2}");
    };
    for initial in 'A'..='Z' {
        item.title = initial.to_string();
        check(&item);
    }
    for kind in [
        ItemKind::File,
        ItemKind::Directory,
        ItemKind::Shortcut,
        ItemKind::Workflow,
        ItemKind::Plugin,
        ItemKind::Clipboard,
        ItemKind::Reminder,
        ItemKind::Calculator,
        ItemKind::BuiltinCommand,
    ] {
        item.kind = kind;
        check(&item);
    }
    item.id = ItemId::new("uuid");
    check(&item);
}

#[gpui::test]
fn reopen_resumes_a_shortcut_draft_but_resets_search_and_stale_status(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.simulate_input("old query");
    click(cx, "nav-menu-toggle");
    click(cx, "tab-shortcut");
    cx.simulate_input("Draft");
    cx.simulate_keystrokes("tab");
    cx.simulate_input("key");
    cx.simulate_keystrokes("tab");
    let input = launcher.update(cx, |view, _| {
        view.state.status_message = Some("Launched /Applications/UURemote.app".into());
        view.active_input().unwrap().clone()
    });
    cx.update(|window, cx| {
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(None, "ni", None, window, cx)
        })
    });
    cx.run_until_parked();
    assert!(input.read_with(cx, |input, _| input.is_composing()));
    cx.deactivate_window();
    cx.run_until_parked();
    assert!(!launcher.read_with(cx, |view, _| view.is_visible()));
    assert!(!input.read_with(cx, |input, _| input.is_composing()));

    let prev_epoch = launcher.read_with(cx, |view, _| view.activation_epoch);
    let prev_gen = launcher.read_with(cx, |view, _| view.view_generation);
    cx.update(|window, cx| {
        window.activate_window();
        launcher.update(cx, |view, cx| view.on_window_shown(window, cx));
    });
    cx.run_until_parked();

    launcher.read_with(cx, |view, cx| {
        assert_eq!(view.state.view, LauncherView::QuickShortcutForm);
        assert_eq!(view.search_input.read(cx).text(), "");
        assert_eq!(view.state.status_message, None);
        assert_eq!(view.state.shortcut_form.name, "Draft");
        assert_eq!(view.state.shortcut_form.keyword, "key");
        assert!(!view.nav_menu_open);
        assert!(!view.state.actions_panel_open);
        assert_ne!(view.activation_epoch, prev_epoch);
        assert_ne!(view.view_generation, prev_gen);
    });
    cx.simulate_input("https://example.org");
    launcher.read_with(cx, |v, _| {
        assert_eq!(v.state.shortcut_form.url, "https://example.org")
    });
    cx.simulate_keystrokes("escape");
    launcher.read_with(cx, |v, _| assert_eq!(v.state.view, LauncherView::Search));
    click(cx, "tab-shortcut");
    launcher.read_with(cx, |v, _| {
        assert_eq!(v.state.shortcut_form, Default::default())
    });
}

#[gpui::test]
fn home_grid_navigation_and_context_actions_never_launch(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 10);

    launcher.read_with(cx, |view, _| {
        assert_eq!(view.home_recent.len(), 10);
        assert_eq!(view.state.selected_index, 0);
    });
    cx.simulate_keystrokes("right");
    launcher.read_with(cx, |view, _| assert_eq!(view.state.selected_index, 1));
    cx.simulate_keystrokes("down");
    launcher.read_with(cx, |view, _| assert_eq!(view.state.selected_index, 9));
    cx.simulate_keystrokes("left");
    launcher.read_with(cx, |view, _| assert_eq!(view.state.selected_index, 8));
    cx.simulate_keystrokes("up");
    launcher.read_with(cx, |view, _| assert_eq!(view.state.selected_index, 0));

    assert!(cx.debug_bounds("home-pin-0").is_none());
    let epoch_before = launcher.read_with(cx, |view, _| view.activation_epoch);
    let first_id = launcher.read_with(cx, |view, _| view.home_recent[0].id.clone());
    // Right-click on a different card. Escape or a left-click outside must
    // dismiss the menu without accidentally launching the underlying app.
    right_click(cx, "home-recent-card-7");
    let menu = cx.debug_bounds("item-context-menu").unwrap();
    assert!(menu.right() <= px(720.) && menu.bottom() <= px(480.));
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("item-context-menu").is_none());
    right_click(cx, "home-recent-card-7");
    click(cx, "home-recent-card-0");
    assert!(cx.debug_bounds("item-context-menu").is_none());
    assert_no_launches(cx);

    right_click(cx, "home-recent-card-0");
    click(cx, "act-pin");
    cx.run_until_parked();
    assert_no_launches(cx);
    assert_eq!(
        launcher.read_with(cx, |view, _| view.activation_epoch),
        epoch_before
    );
    launcher.read_with(cx, |view, _| {
        assert!(view.is_visible());
        assert_eq!(view.home_pinned.len(), 1);
        assert_eq!(view.home_pinned[0].id, first_id);
        assert!(view.home_recent[0].pinned);
    });

    // Selection on the Pinned duplicate must stay in Pinned across sync.
    cx.simulate_keystrokes("down down");
    launcher.read_with(cx, |view, _| {
        assert_eq!(view.state.selected_index, 10);
        assert_eq!(view.state.locked_home_pinned, Some(true));
    });
    launcher.update(cx, |view, _| view.sync_home_grid_items());
    launcher.read_with(cx, |view, _| {
        assert_eq!(view.state.selected_index, 10);
    });

    right_click(cx, "home-pinned-card-10");
    click(cx, "act-pin");
    cx.run_until_parked();
    assert_no_launches(cx);
    launcher.read_with(cx, |view, _| {
        assert!(view.home_pinned.is_empty());
        assert!(!view.home_recent[0].pinned);
    });

    // The actions target the clicked result, not the first keyboard selection.
    cx.simulate_input("App0");
    settle_query(cx);
    assert!(cx.debug_bounds("search-pin-0").is_none());
    let second = launcher.read_with(cx, |view, _| view.state.items[1].clone());
    right_click(cx, "search-row-1");
    click(cx, "act-pin");
    cx.run_until_parked();
    let storage = fixture_storage(cx);
    assert_eq!(storage.list_pinned_items().unwrap()[0].item_id, second.id);
    cx.simulate_keystrokes("escape");
    cx.simulate_input(&second.title);
    settle_query(cx);
    right_click(cx, "search-row-0");
    click(cx, "act-rm-hist");
    cx.run_until_parked();
    assert!(
        !storage
            .list_recent_history(16)
            .unwrap()
            .iter()
            .any(|row| row.item_id == second.id)
    );
    assert_eq!(storage.list_pinned_items().unwrap()[0].item_id, second.id);
    assert_no_launches(cx);
}

#[gpui::test]
fn home_feedback_is_temporary_and_is_cleared_on_new_query(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 2);
    assert!(cx.debug_bounds("status-bar").is_none());
    assert!(cx.debug_bounds("footer-keys").is_none());
    assert!(cx.debug_bounds("search-feedback").is_none());
    right_click(cx, "home-recent-card-0");
    click(cx, "act-pin");
    cx.run_until_parked();
    assert!(cx.debug_bounds("search-feedback").is_some());
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    cx.run_until_parked();
    assert!(cx.debug_bounds("search-feedback").is_none());
    right_click(cx, "home-recent-card-0");
    click(cx, "act-pin");
    cx.run_until_parked();
    assert!(cx.debug_bounds("search-feedback").is_some());
    cx.simulate_input("App");
    settle_query(cx);
    assert!(cx.debug_bounds("search-feedback").is_none());
    right_click(cx, "search-row-0");
    cx.simulate_input("02");
    settle_query(cx);
    assert!(cx.debug_bounds("item-context-menu").is_none());
    assert_no_launches(cx);
}

#[gpui::test]
fn quick_launch_digits_work_and_ignore_extra_modifiers_and_held_repeat(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 4);

    // Extra modifiers (AltGr, Fn+Cmd/Ctrl+2) and held repeats must NOT launch.
    cx.simulate_event(KeyDownEvent {
        keystroke: Keystroke {
            modifiers: Modifiers {
                control: true,
                alt: true,
                ..Default::default()
            },
            key: "2".into(),
            key_char: None,
        },
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyDownEvent {
        keystroke: Keystroke {
            modifiers: if cfg!(target_os = "macos") {
                Modifiers {
                    platform: true,
                    function: true,
                    ..Default::default()
                }
            } else {
                Modifiers {
                    control: true,
                    function: true,
                    ..Default::default()
                }
            },
            key: "2".into(),
            key_char: None,
        },
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyDownEvent {
        keystroke: Keystroke {
            modifiers: if cfg!(target_os = "macos") {
                Modifiers {
                    platform: true,
                    ..Default::default()
                }
            } else {
                Modifiers {
                    control: true,
                    ..Default::default()
                }
            },
            key: "2".into(),
            key_char: None,
        },
        is_held: true,
        prefer_character_input: false,
    });
    assert_no_launches(cx);

    let (second_id, second_title) = launcher.read_with(cx, |view, _| {
        (
            view.state.items[1].id.0.clone(),
            view.state.items[1].title.clone(),
        )
    });
    let keystroke = if cfg!(target_os = "macos") {
        "cmd-2"
    } else {
        "ctrl-2"
    };
    cx.simulate_keystrokes(keystroke);
    wait_for(&launcher, cx, |view| !view.is_visible());

    launcher.read_with(cx, |view, _| {
        let msg = view.state.status_message.as_deref().unwrap_or("");
        assert!(msg.contains(&second_title), "unexpected status: {msg}");
    });

    // Reopen cleanly: the launched app moves to slot 0 of recent, and Cmd/Ctrl+2 works in search.
    cx.update(|window, cx| {
        launcher.update(cx, |view, cx| view.on_window_shown(window, cx));
    });
    cx.run_until_parked();
    launcher.read_with(cx, |view, _| {
        assert_eq!(view.home_recent[0].id.0, second_id);
    });
    cx.simulate_input("App0");
    settle_query(cx);
    let search_second_title = launcher.read_with(cx, |view, _| view.state.items[1].title.clone());
    cx.simulate_keystrokes(keystroke);
    wait_for(&launcher, cx, |view| !view.is_visible());
    launcher.read_with(cx, |view, _| {
        let msg = view.state.status_message.as_deref().unwrap_or("");
        assert!(
            msg.contains(&search_second_title),
            "unexpected status: {msg}"
        );
    });
}

#[gpui::test]
fn home_recent_is_capped_at_two_rows_and_theme_persists(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.executor().allow_parking();
    cx.simulate_resize(size(px(720.), px(480.)));
    let empty_h = launcher.read_with(cx, |view, _| view.desired_window_height(true));
    seed_recent_apps(&launcher, cx, 24);
    let populated_h = launcher.read_with(cx, |view, _| view.desired_window_height(true));
    assert!(
        populated_h > empty_h,
        "adaptive height should grow when home grid has items ({empty_h} -> {populated_h})"
    );

    launcher.read_with(cx, |view, _| {
        assert_eq!(view.visible_recent_count(), 16);
        assert_eq!(view.state.items.len(), 16);
    });
    assert!(cx.debug_bounds("home-recent-card-15").is_some());
    for selector in [
        "home-recent-card-16",
        "home-recent-expand",
        "home-recent-hide",
        "pin-window",
        "status-bar",
    ] {
        assert!(cx.debug_bounds(selector).is_none(), "unexpected {selector}");
    }

    // Actions Panel remains reachable above the window bottom.
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    let panel = cx.debug_bounds("search-actions").unwrap();
    assert!(
        panel.bottom() <= px(480.),
        "actions panel clipped: {panel:?}"
    );
    cx.simulate_keystrokes("escape");

    // Open menu drawer, switch to Light mode, and exercise all management views cleanly.
    click(cx, "nav-menu-toggle");
    assert!(cx.debug_bounds("toggle-home-recent").is_none());
    click(cx, "tab-settings");
    click(cx, "theme-toggle");
    cx.run_until_parked();
    launcher.read_with(cx, |view, _| {
        assert_eq!(view.theme_mode, LauncherThemeMode::Light);
        assert_eq!(
            view.service.launcher_theme_mode_ui().unwrap().as_deref(),
            Some("light")
        );
    });
    for tab in [
        "tab-clipboard",
        "tab-reminders",
        "tab-shortcut",
        "tab-settings",
    ] {
        click(cx, tab);
        cx.run_until_parked();
    }
}

#[gpui::test]
async fn management_reminders_scrolls_to_reach_eighth_cancel_button(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.simulate_resize(size(px(720.), px(480.)));
    let service = launcher.read_with(cx, |view, _| view.service.clone());
    for i in 0..8 {
        service
            .create_reminder_ui(
                format!("Reminder {i}"),
                ScheduleSpec::RelativeSeconds { delay_seconds: 600 },
            )
            .await
            .unwrap();
    }
    launcher.update(cx, |view, cx| view.switch_view(LauncherView::Reminders, cx));
    wait_for(&launcher, cx, |view| view.reminder_page.items.len() == 8);

    let viewport = cx.debug_bounds("reminder-scroll").unwrap();
    cx.simulate_event(ScrollEvent {
        position: viewport.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-2000.))),
        ..Default::default()
    });
    let eighth_del = cx.debug_bounds("reminder-delete-7").unwrap();
    assert!(
        eighth_del.is_contained_within(&viewport),
        "8th reminder cancel button must be reachable via scroll: {eighth_del:?} vs {viewport:?}"
    );
}

#[gpui::test]
fn ime_unmark_synchronizes_search_results_and_legacy_dynamic_pin_can_be_unpinned(
    cx: &mut TestAppContext,
) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 3);

    // Simulate preedit followed by unmark_text AND empty-preedit replacement cancellation.
    cx.update(|window, cx| {
        launcher.update(cx, |view, cx| {
            view.search_input.update(cx, |inp, icx| {
                inp.replace_and_mark_text_in_range(None, "App02", None, window, icx);
                inp.unmark_text(window, icx);
            });
        });
    });
    settle_query(cx);
    launcher.read_with(cx, |view, _| {
        assert!(!view.state.items.is_empty());
        assert_eq!(view.state.items[0].title, "App02");
    });

    // Replacing existing committed text with empty preedit clears composition and updates results.
    cx.update(|window, cx| {
        launcher.update(cx, |view, cx| {
            view.search_input.update(cx, |inp, icx| {
                inp.replace_and_mark_text_in_range(Some(0..5), "", None, window, icx);
            });
        });
    });
    settle_query(cx);
    launcher.read_with(cx, |view, app| {
        assert_eq!(view.search_input.read(app).text(), "");
        assert_eq!(view.state.items.len(), 3);
    });

    // Dynamic calculator result cannot be newly pinned.
    cx.simulate_input("=1+2*3");
    settle_query(cx);
    assert!(cx.debug_bounds("search-pin-0").is_none());
    right_click(cx, "search-row-0");
    assert!(cx.debug_bounds("item-context-menu").is_none());
    launcher.update(cx, |view, cx| view.toggle_pin_selected(cx));
    cx.run_until_parked();
    assert!(fixture_storage(cx).list_pinned_items().unwrap().is_empty());

    // Pre-existing legacy dynamic pin MUST still expose an unpin button so users can remove it.
    fixture_storage(cx)
        .pin_item(
            &ItemId::new("calc:legacy"),
            ItemKind::Calculator,
            "42",
            None,
            &ItemTarget::Builtin {
                command_id: "calculator".into(),
            },
        )
        .unwrap();
    launcher.update(cx, |view, cx| {
        view.on_window_hidden(cx);
    });
    cx.update(|window, cx| {
        launcher.update(cx, |view, cx| view.on_window_shown(window, cx));
    });
    cx.run_until_parked();
    right_click(cx, "home-pinned-card-3");
    click(cx, "act-pin");
    cx.run_until_parked();
    assert!(fixture_storage(cx).list_pinned_items().unwrap().is_empty());
}

#[gpui::test]
fn short_hide_reopen_synchronizes_state_items_with_home_cards(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 3);
    let expected_first = launcher.read_with(cx, |v, _| v.home_recent[0].id.clone());

    // Search for a different item (`App03`), then short-hide and reopen.
    cx.simulate_input("App03");
    settle_query(cx);
    launcher.read_with(cx, |v, _| {
        assert_eq!(v.state.items[0].title, "App03");
    });

    launcher.update(cx, |v, cx| v.on_window_hidden(cx));
    cx.update(|window, cx| {
        launcher.update(cx, |v, cx| v.on_window_shown(window, cx));
    });
    // Immediately after on_window_shown (even before async refresh resolves), state.items
    // must match rendered Home cards so keyboard activation can never target stale search results.
    launcher.read_with(cx, |v, _| {
        assert!(!v.state.items.is_empty());
        assert_eq!(v.state.items[0].id, expected_first);
    });
    cx.run_until_parked();
    launcher.read_with(cx, |v, _| {
        assert_eq!(v.state.items[0].id, expected_first);
    });
}

#[gpui::test]
fn reminder_completion_after_reopen_never_leaks_title_onto_search_home(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    // Case 1: completion arrives BEFORE navigating back to Search via Esc.
    click(cx, "nav-menu-toggle");
    click(cx, "tab-reminders");
    cx.simulate_input("私密诊断记录A");
    click(cx, "rem-quick-add");
    wait_for(&launcher, cx, |v| !v.reminder_page.items.is_empty());
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    launcher.read_with(cx, |v, _| {
        assert_eq!(v.state.view, LauncherView::Search);
        let msg = v.state.status_message.as_deref().unwrap_or("");
        assert!(
            !msg.contains("私密诊断记录A"),
            "private reminder title leaked onto Search Home via Esc: {msg}"
        );
    });

    // Case 2: completion arrives AFTER hiding and reopening onto Search Home.
    click(cx, "nav-menu-toggle");
    click(cx, "tab-reminders");
    cx.simulate_input("私密体检报告B");
    click(cx, "rem-quick-add");
    launcher.update(cx, |v, cx| v.on_window_hidden(cx));
    cx.update(|window, cx| {
        launcher.update(cx, |v, cx| v.on_window_shown(window, cx));
    });
    wait_for(&launcher, cx, |v| v.reminder_page.items.len() == 2);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    launcher.read_with(cx, |v, _| {
        assert!(!v.reminder_page.busy);
        assert_eq!(v.state.view, LauncherView::Search);
        let msg = v.state.status_message.as_deref().unwrap_or("");
        assert!(
            !msg.contains("私密体检报告B"),
            "private reminder title leaked onto Search Home after reopen: {msg}"
        );
    });
}

#[gpui::test]
fn rapid_preference_toggles_coalesce_to_final_persisted_state(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    launcher.update(cx, |view, cx| {
        // Cycle theme twice rapidly: System -> Light -> Dark.
        view.cycle_theme_mode(cx);
        view.cycle_theme_mode(cx);
    });
    cx.run_until_parked();
    launcher.read_with(cx, |view, _| {
        assert_eq!(view.theme_mode, LauncherThemeMode::Dark);
        assert_eq!(
            view.service.launcher_theme_mode_ui().unwrap().as_deref(),
            Some("dark")
        );
    });
}

#[gpui::test]
async fn home_exposes_ai_launch_targets_before_click_or_enter(cx: &mut TestAppContext) {
    use dotools_protocol::{IpcCommand, RequestMeta};
    let (launcher, cx) = setup(cx);
    cx.simulate_accessibility_activation();
    let service = launcher.read_with(cx, |v, _| v.service.clone());
    let storage = fixture_storage(cx);
    let path = format!("/private/{}/Editor.app", "long-project/".repeat(36));
    service
        .index_discovered_apps(&[DiscoveredApp {
            app_id: "app:editor".into(),
            name: "Editor".into(),
            localized_name: None,
            path: path.clone(),
            icon: None,
        }])
        .unwrap();
    let mut manifest = serde_json::json!({
        "schema_version":1, "api_version":1, "id":"launch-docs", "version":"1.0",
        "name":"Docs", "description":"Friendly description",
        "kind":"shortcut", "runtime":"declarative",
        "triggers":[{"type":"keyword","keywords":["read-docs"]}],
        "permissions":[{"kind":"open_url","schemes":["https"]}],
        "action":{"type":"open_url","url":"https://example.org"}
    });
    let request = |name: &str| RequestMeta {
        request_id: name.to_owned(),
        idempotency_key: None,
        timeout_ms: None,
    };
    service
        .dispatch_ipc_command(
            "writer",
            &request("create-home"),
            IpcCommand::CreatePlugin {
                manifest_json: manifest.to_string(),
                as_draft: false,
            },
        )
        .await
        .unwrap();
    let item = service.search_local("read-docs", 1).unwrap().remove(0);
    service.set_item_pinned_ui(&item, true).unwrap();
    storage
        .record_history_launch(&item.id, item.kind, &item.title, None, &item.target)
        .unwrap();
    manifest["permissions"] =
        serde_json::json!([{"kind":"launch_app","allowed_apps":["app:editor"]}]);
    manifest["action"] = serde_json::json!({"type":"launch_app", "app_id":"app:editor"});
    service
        .dispatch_ipc_command(
            "writer",
            &request("update-home"),
            IpcCommand::UpdatePlugin {
                plugin_id: "launch-docs".into(),
                manifest_json: manifest.to_string(),
                expected_revision: 1,
                draft_id: None,
            },
        )
        .await
        .unwrap();
    launcher.update(cx, |v, cx| v.refresh_search(cx));
    settle_query(cx);

    let preview = format!("AI · Editor ({path})");
    launcher.read_with(cx, |v, _| {
        assert_eq!(v.state.items.len(), 2);
        assert!(
            v.state
                .items
                .iter()
                .all(|item| item.launch_preview.as_deref() == Some(&preview))
        );
    });
    let nodes = super::window_tests::accessibility_nodes(cx);
    assert_eq!(
        nodes
            .iter()
            .filter(|n| n["role"] == "ListBoxOption"
                && n["label"] == "Docs"
                && n["description"] == preview)
            .count(),
        2,
        "{nodes:?}"
    );
    assert!(cx.debug_bounds("home-launch-summary-0").is_some());
    assert!(cx.debug_bounds("home-launch-summary-1").is_some());
    // The default Enter target has a full-width preview before any navigation.
    let details = cx.debug_bounds("home-launch-target-0").unwrap();
    assert!(details.size.width > px(500.) && details.bottom() <= px(480.));
    assert!(nodes.iter().any(|n| {
        n["role"] == "Status"
            && n["label"]
                .as_str()
                .is_some_and(|label| label.ends_with(&preview))
    }));
    cx.simulate_keystrokes("pagedown");
    launcher.read_with(cx, |v, _| assert!(v.home_target_scroll.offset().y < px(0.)));
    cx.simulate_keystrokes("pageup");
    launcher.read_with(cx, |v, _| {
        assert_eq!(v.home_target_scroll.offset().y, px(0.))
    });
    cx.simulate_keystrokes("down");
    assert!(cx.debug_bounds("home-launch-target-1").is_some());
    cx.simulate_keystrokes("up");
    assert!(cx.debug_bounds("home-launch-target-0").is_some());
    let pinned = cx.debug_bounds("home-pinned-card-1").unwrap();
    cx.simulate_mouse_move(pinned.center(), None, Modifiers::none());
    assert!(cx.debug_bounds("home-launch-target-1").is_some());
    // A different hovered target cannot obscure the keyboard activation.
    launcher.update(cx, |v, cx| {
        let mut different = v.home_pinned[0].clone();
        different.id = ItemId::new("plugin:other");
        different.launch_preview = Some("AI · /private/other.pdf\u{202e}doc".into());
        v.home_pinned[0] = different;
        v.sync_home_grid_items();
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("home-launch-target-0").is_some());
    assert!(cx.debug_bounds("home-launch-target-1").is_some());
    let nodes = super::window_tests::accessibility_nodes(cx);
    assert!(nodes.iter().any(|n| {
        n["role"] == "Status"
            && n["label"]
                .as_str()
                .is_some_and(|text| text.ends_with(r"/private/other.pdf\u{202e}doc"))
    }));
    assert_no_launches(cx);
    cx.simulate_input("editor");
    settle_query(cx);
    assert!(cx.debug_bounds("home-launch-target-0").is_none());
    assert!(cx.debug_bounds("home-launch-target-1").is_none());
    for data in [
        serde_json::to_string(&storage.list_pinned_items().unwrap()).unwrap(),
        serde_json::to_string(&storage.list_recent_history(8).unwrap()).unwrap(),
    ] {
        assert!(!data.contains("/private/"));
    }
}

#[gpui::test]
async fn home_grid_keeps_pinned_ai_shortcut_but_search_prioritizes_the_discovered_app(
    cx: &mut TestAppContext,
) {
    let (launcher, cx) = setup(cx);
    let service = launcher.read_with(cx, |v, _| v.service.clone());
    let storage = fixture_storage(cx);

    // Create an AI-origin shortcut whose keyword matches a later-discovered application.
    let manifest = serde_json::json!({
        "schema_version": dotools_protocol::CURRENT_SCHEMA_VERSION,
        "api_version": dotools_protocol::CURRENT_API_VERSION,
        "id": "shortcut-ai-conflict",
        "name": "AI Safari Link",
        "version": "1.0.0",
        "kind": "shortcut",
        "runtime": "declarative",
        "triggers": [{ "type": "keyword", "keywords": ["safari"] }],
        "permissions": [{ "kind": "open_url", "schemes": ["https"] }],
        "action": { "type": "open_url", "url": "https://example.org" }
    })
    .to_string();
    service
        .dispatch_ipc_command(
            "test-ai-client",
            &dotools_protocol::RequestMeta {
                request_id: uuid::Uuid::new_v4().to_string(),
                timeout_ms: None,
                idempotency_key: None,
            },
            dotools_protocol::IpcCommand::CreatePlugin {
                manifest_json: manifest,
                as_draft: false,
            },
        )
        .await
        .unwrap();
    let plugin_id = service.list_shortcuts_ui(false).unwrap().remove(0).id;

    // Pin and record history for the AI shortcut before the conflicting app is discovered.
    let item_id = ItemId::new(format!("plugin:{plugin_id}"));
    let target = ItemTarget::Plugin {
        plugin_id: plugin_id.clone(),
    };
    storage
        .pin_item(
            &item_id,
            ItemKind::Shortcut,
            "AI Safari Link",
            None,
            &target,
        )
        .unwrap();
    storage
        .record_history_launch(
            &item_id,
            ItemKind::Shortcut,
            "AI Safari Link",
            None,
            &target,
        )
        .unwrap();

    // Load Home while the AI shortcut is still eligible so it is rendered on Home.
    launcher.update(cx, |v, cx| v.refresh_search(cx));
    cx.run_until_parked();
    let shortcut_item = launcher.read_with(cx, |v, _| {
        v.home_pinned
            .iter()
            .find(|i| i.id == item_id)
            .cloned()
            .expect("AI shortcut should appear before conflict")
    });

    // Now discover a native app named Safari, creating an app conflict for the AI shortcut.
    service
        .index_discovered_apps(&[DiscoveredApp {
            app_id: format!("app:{}", sha256_hex(b"/Applications/Safari.app")),
            name: "Safari".into(),
            localized_name: None,
            path: "/Applications/Safari.app".into(),
            icon: None,
        }])
        .unwrap();

    cx.run_until_parked();
    launcher.read_with(cx, |v, _| {
        assert!(v.home_pinned.iter().any(|i| i.id == item_id))
    });
    let (_, pinned) = service.home_grid_snapshot_ui(48).unwrap();
    let pinned = pinned.iter().find(|item| item.id == item_id).unwrap();
    assert!(
        pinned
            .subtitle
            .as_deref()
            .is_some_and(|s| s.starts_with("AI"))
    );
    let results = service.search_local("safari", 2).unwrap();
    assert_eq!(results[0].kind, ItemKind::Application);
    assert_eq!(results[1].id, shortcut_item.id);
}

#[gpui::test]
async fn index_refresh_during_ime_composition_preserves_home_grid_alignment(
    cx: &mut TestAppContext,
) {
    let (launcher, cx) = setup(cx);
    let service = launcher.read_with(cx, |v, _| v.service.clone());
    let storage = fixture_storage(cx);

    // Seed two native apps and a newer AI shortcut so Home starts with [AI Safari, App02, App01].
    seed_recent_apps(&launcher, cx, 2);
    let manifest = serde_json::json!({
        "schema_version": dotools_protocol::CURRENT_SCHEMA_VERSION,
        "api_version": dotools_protocol::CURRENT_API_VERSION,
        "id": "shortcut-ai-ime-shift",
        "name": "AI Safari Shortcut",
        "version": "1.0.0",
        "kind": "shortcut",
        "runtime": "declarative",
        "triggers": [{ "type": "keyword", "keywords": ["safari"] }],
        "permissions": [{ "kind": "open_url", "schemes": ["https"] }],
        "action": { "type": "open_url", "url": "https://example.org" }
    })
    .to_string();
    service
        .dispatch_ipc_command(
            "test-ai-ime-client",
            &dotools_protocol::RequestMeta {
                request_id: uuid::Uuid::new_v4().to_string(),
                timeout_ms: None,
                idempotency_key: None,
            },
            dotools_protocol::IpcCommand::CreatePlugin {
                manifest_json: manifest,
                as_draft: false,
            },
        )
        .await
        .unwrap();
    let plugin_id = service.list_shortcuts_ui(false).unwrap().remove(0).id;
    let shortcut_id = ItemId::new(format!("plugin:{plugin_id}"));
    storage
        .record_history_launch(
            &shortcut_id,
            ItemKind::Shortcut,
            "AI Safari Shortcut",
            None,
            &ItemTarget::Plugin {
                plugin_id: plugin_id.clone(),
            },
        )
        .unwrap();
    launcher.update(cx, |v, cx| v.refresh_search(cx));
    cx.run_until_parked();
    launcher.read_with(cx, |v, _| {
        assert_eq!(v.home_recent.len(), 3);
        assert_eq!(v.home_recent[0].id, shortcut_id);
    });

    // Enter uncommitted IME preedit on Home, then disable the shortcut and refresh the index so membership
    // shifts from [AI Safari, App02, App01] -> [App02, App01] during active composition.
    cx.update(|window, cx| {
        launcher.update(cx, |view, cx| {
            view.search_input.update(cx, |inp, icx| {
                inp.replace_and_mark_text_in_range(None, "App01", None, window, icx);
            });
        });
    });
    service
        .manage_shortcut_ui(
            &service.plugin_record_ui(&plugin_id).unwrap(),
            dotools_core::ShortcutChange::Toggle(false),
        )
        .unwrap();
    service
        .index_discovered_apps(&[
            DiscoveredApp {
                app_id: format!("app:{}", sha256_hex(b"/Applications/App01.app")),
                name: "App01".into(),
                localized_name: None,
                path: "/Applications/App01.app".into(),
                icon: None,
            },
            DiscoveredApp {
                app_id: format!("app:{}", sha256_hex(b"/Applications/App02.app")),
                name: "App02".into(),
                localized_name: None,
                path: "/Applications/App02.app".into(),
                icon: None,
            },
            DiscoveredApp {
                app_id: format!("app:{}", sha256_hex(b"/Applications/Safari.app")),
                name: "Safari".into(),
                localized_name: None,
                path: "/Applications/Safari.app".into(),
                icon: None,
            },
        ])
        .unwrap();
    wait_for(&launcher, cx, |v| {
        v.home_recent.len() == 2 && !v.home_recent.iter().any(|i| i.id == shortcut_id)
    });

    // Cancel composition cleanly back to empty input (no InputChanged emitted).
    cx.update(|window, cx| {
        launcher.update(cx, |view, cx| {
            view.search_input.update(cx, |inp, icx| {
                inp.replace_and_mark_text_in_range(None, "", None, window, icx);
            });
        });
    });
    cx.run_until_parked();

    let expected_second_path = launcher.read_with(cx, |v, app| {
        assert_eq!(v.search_input.read(app).text(), "");
        assert_eq!(v.state.items.len(), 2);
        assert_eq!(v.state.items[0].id, v.home_recent[0].id);
        assert_eq!(v.state.items[1].id, v.home_recent[1].id);
        match &v.home_recent[1].target {
            ItemTarget::Application { path, .. } => path.clone(),
            other => panic!("expected app target, got {other:?}"),
        }
    });

    // Quick-launching slot 2 MUST launch the currently displayed second card, not a stale slot.
    let keystroke = if cfg!(target_os = "macos") {
        "cmd-2"
    } else {
        "ctrl-2"
    };
    cx.simulate_keystrokes(keystroke);
    wait_for(&launcher, cx, |v| !v.is_visible());
    let launched = cx.read(|app| app.global::<Fixture>().launches.try_recv().unwrap());
    assert_eq!(launched, expected_second_path);
}

#[gpui::test]
async fn mouse_down_across_index_refresh_never_launches_replacement_card(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    let service = launcher.read_with(cx, |v, _| v.service.clone());
    let storage = fixture_storage(cx);

    seed_recent_apps(&launcher, cx, 2);
    let manifest = serde_json::json!({
        "schema_version": dotools_protocol::CURRENT_SCHEMA_VERSION,
        "api_version": dotools_protocol::CURRENT_API_VERSION,
        "id": "shortcut-ai-mouse-shift",
        "name": "AI Safari Mouse",
        "version": "1.0.0",
        "kind": "shortcut",
        "runtime": "declarative",
        "triggers": [{ "type": "keyword", "keywords": ["safari"] }],
        "permissions": [{ "kind": "open_url", "schemes": ["https"] }],
        "action": { "type": "open_url", "url": "https://example.org" }
    })
    .to_string();
    service
        .dispatch_ipc_command(
            "test-ai-mouse-client",
            &dotools_protocol::RequestMeta {
                request_id: uuid::Uuid::new_v4().to_string(),
                timeout_ms: None,
                idempotency_key: None,
            },
            dotools_protocol::IpcCommand::CreatePlugin {
                manifest_json: manifest,
                as_draft: false,
            },
        )
        .await
        .unwrap();
    let plugin_id = service.list_shortcuts_ui(false).unwrap().remove(0).id;
    let shortcut_id = ItemId::new(format!("plugin:{plugin_id}"));
    storage
        .record_history_launch(
            &shortcut_id,
            ItemKind::Shortcut,
            "AI Safari Mouse",
            None,
            &ItemTarget::Plugin {
                plugin_id: plugin_id.clone(),
            },
        )
        .unwrap();
    launcher.update(cx, |v, cx| v.refresh_search(cx));
    cx.run_until_parked();

    // Press mouse down on slot 1 (currently App02 behind the AI shortcut).
    let slot1_pos = cx.debug_bounds("home-recent-card-1").unwrap().center();
    cx.simulate_event(MouseDownEvent {
        position: slot1_pos,
        button: MouseButton::Left,
        click_count: 1,
        ..Default::default()
    });

    // Disable the shortcut and refresh the index while mouse button is held: AI shortcut vanishes, shifting App01 into slot 1.
    service
        .manage_shortcut_ui(
            &service.plugin_record_ui(&plugin_id).unwrap(),
            dotools_core::ShortcutChange::Toggle(false),
        )
        .unwrap();
    service
        .index_discovered_apps(&[
            DiscoveredApp {
                app_id: format!("app:{}", sha256_hex(b"/Applications/App01.app")),
                name: "App01".into(),
                localized_name: None,
                path: "/Applications/App01.app".into(),
                icon: None,
            },
            DiscoveredApp {
                app_id: format!("app:{}", sha256_hex(b"/Applications/App02.app")),
                name: "App02".into(),
                localized_name: None,
                path: "/Applications/App02.app".into(),
                icon: None,
            },
            DiscoveredApp {
                app_id: format!("app:{}", sha256_hex(b"/Applications/Safari.app")),
                name: "Safari".into(),
                localized_name: None,
                path: "/Applications/Safari.app".into(),
                icon: None,
            },
        ])
        .unwrap();
    wait_for(&launcher, cx, |v| {
        v.home_recent.len() == 2 && !v.home_recent.iter().any(|i| i.id == shortcut_id)
    });

    // Release mouse at the same coordinates — MUST NOT launch the replacement item in slot 1.
    cx.simulate_event(MouseUpEvent {
        position: slot1_pos,
        button: MouseButton::Left,
        click_count: 1,
        ..Default::default()
    });
    assert_no_launches(cx);
    assert!(launcher.read_with(cx, |v, _| v.is_visible()));
}

#[gpui::test]
async fn actions_panel_press_across_index_refresh_never_mutates_replacement_item(
    cx: &mut TestAppContext,
) {
    let (launcher, cx) = setup(cx);
    let service = launcher.read_with(cx, |v, _| v.service.clone());
    let storage = fixture_storage(cx);

    seed_recent_apps(&launcher, cx, 2);
    let manifest = serde_json::json!({
        "schema_version": dotools_protocol::CURRENT_SCHEMA_VERSION,
        "api_version": dotools_protocol::CURRENT_API_VERSION,
        "id": "shortcut-ai-actions-shift",
        "name": "AI Safari Actions",
        "version": "1.0.0",
        "kind": "shortcut",
        "runtime": "declarative",
        "triggers": [{ "type": "keyword", "keywords": ["safari"] }],
        "permissions": [{ "kind": "open_url", "schemes": ["https"] }],
        "action": { "type": "open_url", "url": "https://example.org" }
    })
    .to_string();
    service
        .dispatch_ipc_command(
            "test-ai-actions-client",
            &dotools_protocol::RequestMeta {
                request_id: uuid::Uuid::new_v4().to_string(),
                timeout_ms: None,
                idempotency_key: None,
            },
            dotools_protocol::IpcCommand::CreatePlugin {
                manifest_json: manifest,
                as_draft: false,
            },
        )
        .await
        .unwrap();
    let plugin_id = service.list_shortcuts_ui(false).unwrap().remove(0).id;
    let shortcut_id = ItemId::new(format!("plugin:{plugin_id}"));
    storage
        .record_history_launch(
            &shortcut_id,
            ItemKind::Shortcut,
            "AI Safari Actions",
            None,
            &ItemTarget::Plugin {
                plugin_id: plugin_id.clone(),
            },
        )
        .unwrap();
    launcher.update(cx, |v, cx| v.refresh_search(cx));
    cx.run_until_parked();

    // Open Actions panel while slot 0 is the AI shortcut, then press "移出最近使用".
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    let rm_pos = cx.debug_bounds("act-rm-hist").unwrap().center();
    cx.simulate_event(MouseDownEvent {
        position: rm_pos,
        button: MouseButton::Left,
        click_count: 1,
        ..Default::default()
    });

    // Disable the shortcut and refresh the index while mouse is held: AI shortcut vanishes and slot 0 shifts to App02.
    service
        .manage_shortcut_ui(
            &service.plugin_record_ui(&plugin_id).unwrap(),
            dotools_core::ShortcutChange::Toggle(false),
        )
        .unwrap();
    service
        .index_discovered_apps(&[
            DiscoveredApp {
                app_id: format!("app:{}", sha256_hex(b"/Applications/App01.app")),
                name: "App01".into(),
                localized_name: None,
                path: "/Applications/App01.app".into(),
                icon: None,
            },
            DiscoveredApp {
                app_id: format!("app:{}", sha256_hex(b"/Applications/App02.app")),
                name: "App02".into(),
                localized_name: None,
                path: "/Applications/App02.app".into(),
                icon: None,
            },
            DiscoveredApp {
                app_id: format!("app:{}", sha256_hex(b"/Applications/Safari.app")),
                name: "Safari".into(),
                localized_name: None,
                path: "/Applications/Safari.app".into(),
                icon: None,
            },
        ])
        .unwrap();
    wait_for(&launcher, cx, |v| {
        v.home_recent.len() == 2 && !v.home_recent.iter().any(|i| i.id == shortcut_id)
    });

    // Release mouse at the same coordinates — MUST NOT remove App02 from history or alter pins.
    cx.simulate_event(MouseUpEvent {
        position: rm_pos,
        button: MouseButton::Left,
        click_count: 1,
        ..Default::default()
    });
    cx.run_until_parked();

    launcher.read_with(cx, |v, _| {
        assert_eq!(v.home_recent.len(), 2);
        assert!(v.home_pinned.is_empty());
    });
    assert!(storage.list_pinned_items().unwrap().is_empty());
    assert_eq!(
        storage
            .list_recent_history(10)
            .unwrap()
            .into_iter()
            .filter(|h| h.kind == ItemKind::Application)
            .count(),
        2
    );
}

// GPUI TestWindow::resize updates the native bounds without firing the
// platform resize callback. Feed those exact bounds back to the layout.
fn apply_requested_size(cx: &mut VisualTestContext) -> gpui::Size<gpui::Pixels> {
    let requested = cx.update(|window, _| window.bounds().size);
    cx.simulate_resize(requested);
    cx.run_until_parked();
    requested
}

#[gpui::test]
fn typing_retains_height_until_results_settle_and_fits_the_last_row(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 9);
    let mut settled = apply_requested_size(cx);
    assert!(settled.height < px(480.));
    for part in ["A", "p", "p", "0", "2"] {
        let pending = launcher.read_with(cx, |view, _| view.queries.hold_search());
        cx.simulate_input(part);
        assert_eq!(apply_requested_size(cx), settled, "pending {part}");
        if part == "A" {
            assert!(cx.debug_bounds("home-recent-card-0").is_some());
        } else {
            assert!(cx.debug_bounds("search-row-8").is_some());
        }
        drop(pending);
        settle_query(cx);
        settled = apply_requested_size(cx);
        let first = cx.debug_bounds("search-row-0").unwrap();
        let last = cx
            .debug_bounds(if part == "2" {
                "search-row-0"
            } else {
                "search-row-8"
            })
            .unwrap();
        let scroll = cx.debug_bounds("search-scroll").unwrap();
        assert!(
            first.is_contained_within(&scroll),
            "{first:?} vs {scroll:?}"
        );
        assert!(last.is_contained_within(&scroll), "{last:?} vs {scroll:?}");
        assert!(scroll.bottom() <= settled.height);
    }
    assert!(settled.height < px(200.));
}

#[gpui::test]
fn adaptive_search_fits_two_subtitled_results_below_the_height_cap(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 2);
    cx.simulate_input("App0");
    settle_query(cx);
    let size = apply_requested_size(cx);
    assert!(size.height < px(200.));
    let scroll = cx.debug_bounds("search-scroll").unwrap();
    let last = cx.debug_bounds("search-row-1").unwrap();
    assert!(last.is_contained_within(&scroll), "{last:?} vs {scroll:?}");
    assert!(scroll.bottom() <= size.height);
}

#[gpui::test]
fn quick_launch_last_of_nine_subtitled_results_on_first_keypress(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 9);
    cx.simulate_input("App");
    settle_query(cx);
    apply_requested_size(cx);
    let last = launcher.read_with(cx, |view, _| {
        let item = &view.state.items[8];
        assert!(!super::search::search_subtitle(item).is_empty());
        item.title.clone()
    });
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-9"
    } else {
        "ctrl-9"
    });
    wait_for(&launcher, cx, |view| !view.is_visible());
    launcher.read_with(cx, |view, _| {
        assert!(view.state.status_message.as_ref().unwrap().contains(&last));
    });
}

#[gpui::test]
fn fast_enter_activates_once_after_the_same_pending_query(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 3);
    for (delay, busy) in [
        (0, false),
        (20, false),
        (39, false),
        (0, true),
        (20, true),
        (39, true),
    ] {
        let pending = busy.then(|| launcher.read_with(cx, |view, _| view.queries.hold_search()));
        cx.simulate_input("App02");
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(delay));
        cx.simulate_keystrokes("enter enter");
        if busy {
            assert_no_launches(cx);
        }
        drop(pending);
        settle_query(cx);
        wait_for(&launcher, cx, |view| !view.is_visible());
        cx.read(|app| {
            let launches = &app.global::<Fixture>().launches;
            assert_eq!(launches.try_recv().unwrap(), "/Applications/App02.app");
            assert!(launches.try_recv().is_err());
        });
        cx.update(|window, cx| launcher.update(cx, |view, cx| view.on_window_shown(window, cx)));
        cx.run_until_parked();
    }
}

#[gpui::test]
fn pending_enter_does_not_survive_edits_escape_or_hiding(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 3);
    let pending = launcher.read_with(cx, |view, _| view.queries.hold_search());
    cx.simulate_input("App");
    cx.simulate_keystrokes("enter");
    cx.simulate_input("01");
    drop(pending);
    settle_query(cx);
    assert_no_launches(cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let pending = launcher.read_with(cx, |view, _| view.queries.hold_search());
    cx.simulate_input("App02");
    cx.simulate_keystrokes("enter escape");
    drop(pending);
    settle_query(cx);
    assert_no_launches(cx);
    let pending = launcher.read_with(cx, |view, _| view.queries.hold_search());
    cx.simulate_input("App03");
    cx.simulate_keystrokes("enter");
    launcher.update(cx, |view, cx| view.on_window_hidden(cx));
    drop(pending);
    settle_query(cx);
    assert_no_launches(cx);
}

#[gpui::test]
fn quick_launch_digit_during_refresh_follows_the_visible_id_once(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 3);
    cx.simulate_input("App");
    settle_query(cx);
    let pending = launcher.read_with(cx, |v, _| v.queries.hold_search());
    let expected = launcher.update(cx, |v, cx| {
        // Show a different order than the next index snapshot.
        v.state.items.swap(0, 1);
        v.refresh_search(cx);
        cx.notify();
        v.state.items[1].title.clone()
    });
    let key = if cfg!(target_os = "macos") {
        "cmd-2"
    } else {
        "ctrl-2"
    };
    cx.simulate_keystrokes(key);
    cx.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse(key).unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
    launcher.update(cx, |v, cx| v.refresh_search(cx));
    assert_no_launches(cx);
    drop(pending);
    settle_query(cx);
    wait_for(&launcher, cx, |v| !v.is_visible());
    launcher.read_with(cx, |v, _| assert_ne!(v.state.items[1].title, expected));
    cx.read(|app| {
        let launches = &app.global::<Fixture>().launches;
        assert_eq!(
            launches.try_recv().unwrap(),
            format!("/Applications/{expected}.app")
        );
        assert!(launches.try_recv().is_err());
    });
}

#[gpui::test]
fn quick_launch_digit_never_falls_back_to_a_new_query_or_replacement(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 3);
    cx.simulate_input("App");
    settle_query(cx);
    let key = if cfg!(target_os = "macos") {
        "cmd-1"
    } else {
        "ctrl-1"
    };
    let pending = launcher.read_with(cx, |v, _| v.queries.hold_search());
    launcher.update(cx, |v, cx| {
        v.state.items[0].id = ItemId::new("removed-before-refresh");
        v.refresh_search(cx);
    });
    cx.simulate_keystrokes(key);
    drop(pending);
    settle_query(cx);
    assert_no_launches(cx);
    let pending = launcher.read_with(cx, |v, _| v.queries.hold_search());
    launcher.update(cx, |v, cx| v.refresh_search(cx));
    cx.simulate_keystrokes(key);
    cx.simulate_input("02");
    cx.simulate_keystrokes(key);
    drop(pending);
    settle_query(cx);
    assert_no_launches(cx);
    launcher.read_with(cx, |v, _| {
        assert!(v.is_visible());
        assert_eq!(v.state.items[0].title, "App02");
    });
}

#[gpui::test]
fn enter_during_index_refresh_keeps_the_selected_target(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 3);
    cx.simulate_input("App");
    settle_query(cx);
    cx.simulate_keystrokes("down");
    let expected = launcher.read_with(cx, |view, _| view.state.items[1].title.clone());
    cx.update(|window, cx| {
        launcher.update(cx, |view, cx| {
            view.refresh_search(cx);
            view.on_key_down(
                &KeyDownEvent {
                    keystroke: Keystroke::parse("enter").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                },
                window,
                cx,
            );
            view.refresh_search(cx);
        })
    });
    wait_for(&launcher, cx, |view| !view.is_visible());
    launcher.read_with(cx, |view, _| {
        assert!(
            view.state
                .status_message
                .as_ref()
                .unwrap()
                .contains(&expected)
        );
    });
}

#[gpui::test]
fn duplicate_home_files_show_folders_and_paths_on_hover_and_keyboard(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    let storage = fixture_storage(cx);
    cx.simulate_accessibility_activation();
    for (i, path) in [r"C:\客户一\合同.docx", "/Users/test/客户二/合同.docx"]
        .into_iter()
        .enumerate()
    {
        let id = ItemId::new(format!("file:{i}"));
        storage
            .record_history_launch(
                &id,
                ItemKind::File,
                "合同.docx",
                None,
                &ItemTarget::File { path: path.into() },
            )
            .unwrap();
        if i == 0 {
            storage.mark_history_stale(&id.0, true).unwrap();
        }
    }
    launcher.update(cx, |view, cx| view.refresh_search(cx));
    cx.run_until_parked();
    let nodes = super::window_tests::accessibility_nodes(cx);
    for expected in [
        r"已失效 · C:\客户一\合同.docx",
        "/Users/test/客户二/合同.docx",
    ] {
        assert!(
            nodes.iter().any(|node| node["label"] == "合同.docx"
                && node["role"] == "ListBoxOption"
                && node["description"] == expected),
            "{nodes:?}"
        );
    }
    assert!(cx.debug_bounds("home-folder-0").is_some());
    assert!(cx.debug_bounds("home-folder-1").is_some());
    let pos = cx.debug_bounds("home-recent-card-1").unwrap().center();
    cx.simulate_mouse_move(pos, None, Modifiers::none());
    assert!(cx.debug_bounds("home-path-1").is_some());
    cx.simulate_keystrokes("right left");
    assert!(cx.debug_bounds("home-path-0").is_some());
    assert!(cx.debug_bounds("home-path-1").is_none());
}

#[gpui::test]
fn action_panel_keyboard_controls_never_launch_the_app(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 5);
    let storage = fixture_storage(cx);
    let first = launcher.read_with(cx, |view, _| view.state.items[0].clone());
    cx.simulate_keystrokes("tab enter");
    assert_no_launches(cx);
    assert_eq!(storage.list_pinned_items().unwrap()[0].item_id, first.id);
    assert!(cx.debug_bounds("search-actions").is_none());
    cx.simulate_keystrokes("tab tab escape");
    assert_no_launches(cx);
    assert_eq!(storage.list_recent_history(10).unwrap().len(), 5);
    cx.simulate_keystrokes("tab down enter");
    assert_no_launches(cx);
    assert!(
        !storage
            .list_recent_history(10)
            .unwrap()
            .iter()
            .any(|item| item.item_id == first.id)
    );
    assert_eq!(storage.list_pinned_items().unwrap()[0].item_id, first.id);
    cx.simulate_input(&first.title);
    settle_query(cx);
    cx.simulate_keystrokes("tab right shift-tab enter");
    assert_no_launches(cx);
    assert!(storage.list_pinned_items().unwrap().is_empty());
    cx.simulate_keystrokes("escape");
    settle_query(cx);
    cx.simulate_keystrokes("tab tab enter");
    assert_no_launches(cx);
    assert_eq!(storage.list_recent_history(10).unwrap().len(), 3);

    let next = storage.list_recent_history(10).unwrap().remove(0);
    cx.simulate_input(&next.title);
    settle_query(cx);
    right_click(cx, "search-row-0");
    assert!(cx.debug_bounds("item-context-menu").is_some());
    cx.simulate_keystrokes("tab enter");
    assert_no_launches(cx);
    assert!(cx.debug_bounds("item-context-menu").is_none());
    assert_eq!(storage.list_recent_history(10).unwrap().len(), 2);
}

#[gpui::test]
fn menu_refresh_preserves_the_target_and_uses_the_new_pin_state(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 3);
    let storage = fixture_storage(cx);
    right_click(cx, "home-recent-card-1");
    assert!(cx.debug_bounds("item-context-menu").is_some());
    let target = launcher.update(cx, |view, cx| {
        let item = view.state.selected_item().unwrap().clone();
        // A concurrent change shifts the selected card and changes its action.
        view.service
            .remove_history_ui(&view.state.items[0].id.0)
            .unwrap();
        view.service.set_item_pinned_ui(&item, true).unwrap();
        view.refresh_search(cx);
        item.id
    });
    settle_query(cx);
    launcher.read_with(cx, |view, _| {
        assert_eq!(view.state.selected_item().unwrap().id, target);
        assert_eq!(view.state.selected_index, 0);
    });
    cx.simulate_keystrokes("enter");
    assert_no_launches(cx);
    assert!(storage.list_pinned_items().unwrap().is_empty());
    assert!(cx.debug_bounds("item-context-menu").is_none());
}

#[gpui::test]
fn menu_refresh_ignores_pending_clicks_and_rebinds_search_actions(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 3);
    let storage = fixture_storage(cx);
    cx.simulate_input("App");
    settle_query(cx);
    right_click(cx, "search-row-1");
    let pending = launcher.read_with(cx, |view, _| view.queries.hold_search());
    let target = launcher.update(cx, |view, cx| {
        let item = view.state.selected_item().unwrap().clone();
        view.service.set_item_pinned_ui(&item, true).unwrap();
        view.refresh_search(cx);
        item.id
    });
    cx.run_until_parked();
    click(cx, "act-pin");
    cx.simulate_keystrokes("enter");
    assert_no_launches(cx);
    assert_eq!(storage.list_pinned_items().unwrap()[0].item_id, target);
    drop(pending);
    settle_query(cx);
    click(cx, "act-pin");
    assert_no_launches(cx);
    assert!(storage.list_pinned_items().unwrap().is_empty());
}

#[gpui::test]
fn menu_refresh_never_confirms_a_replacement_row(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 4);
    let storage = fixture_storage(cx);
    for pointer in [false, true] {
        if pointer {
            right_click(cx, "home-recent-card-0");
        } else {
            cx.simulate_keystrokes("tab");
        }
        assert!(cx.debug_bounds("act-pin").is_some());
        launcher.update(cx, |view, cx| {
            let item = view.state.selected_item().unwrap();
            view.service.remove_history_ui(&item.id.0).unwrap();
            view.refresh_search(cx);
        });
        settle_query(cx);
        assert!(cx.debug_bounds("act-pin").is_none());
        assert!(cx.debug_bounds("act-rm-hist").is_none());
        assert!(cx.debug_bounds("dismiss-unavailable-action").is_some());
        cx.simulate_keystrokes("enter");
        assert_no_launches(cx);
        assert!(storage.list_pinned_items().unwrap().is_empty());
        assert!(cx.debug_bounds("item-context-menu").is_none());
        assert!(cx.debug_bounds("search-actions").is_none());
    }
    assert_eq!(storage.list_recent_history(10).unwrap().len(), 2);
}

#[gpui::test]
fn search_actions_remain_outside_scroll_after_switching_from_home(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 12);
    assert!(cx.debug_bounds("home-recent-card-0").is_some());
    cx.simulate_input("App");
    settle_query(cx);
    cx.simulate_keystrokes("tab");
    apply_requested_size(cx);
    assert!(cx.debug_bounds("home-recent-card-0").is_none());
    let scroll = cx.debug_bounds("search-scroll").unwrap();
    let panel = cx.debug_bounds("search-actions").unwrap();
    assert!(scroll.bottom() <= panel.top(), "{scroll:?} vs {panel:?}");
    for action in ["act-pin", "act-rm-hist"] {
        let button = cx.debug_bounds(action).unwrap();
        assert!(
            button.is_contained_within(&panel),
            "{action} {button:?} vs {panel:?}"
        );
    }
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("search-actions").is_none());
    assert!(cx.debug_bounds("search-row-0").is_some());
    assert_no_launches(cx);
}

#[gpui::test]
fn input_to_first_search_row_latency_sample(cx: &mut TestAppContext) {
    // Time GPUI input through layout, excluding OS key delivery and display scanout.
    // No timing threshold: shared CI hosts have variable scheduling and load.
    use std::time::Instant;
    let (launcher, cx) = setup(cx);
    let apps: Vec<_> = (0..10_000)
        .map(|i| DiscoveredApp {
            app_id: format!("app:{i}"),
            name: format!("Report meeting notes {i:05}"),
            localized_name: None,
            path: format!("/Applications/Meeting{i:05}.app"),
            icon: None,
        })
        .collect();
    launcher.read_with(cx, |view, _| {
        view.service.index_discovered_apps(&apps).unwrap()
    });
    cx.run_until_parked();
    let mut times = vec![];
    for i in 0..33 {
        cx.simulate_keystrokes("ctrl-a");
        let start = Instant::now();
        cx.simulate_input(&format!("Report meeting notes {i:05}"));
        cx.run_until_parked();
        assert!(cx.debug_bounds("search-row-0").is_some());
        let micros = start.elapsed().as_micros();
        launcher.read_with(cx, |v, _| {
            assert_eq!(
                v.state.items[0].title,
                format!("Report meeting notes {i:05}")
            )
        });
        if i >= 3 {
            times.push(micros);
        }
    }
    times.sort_unstable();
    eprintln!(
        "first row (10k apps, 30 samples) p50={} µs p95={} µs",
        times[14], times[28]
    );
}

#[gpui::test]
fn first_search_and_later_edits_render_without_advancing_a_timer(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 3);
    for (part, matches) in [("App", 3), ("02", 1)] {
        cx.simulate_input(part);
        cx.run_until_parked();
        assert!(cx.debug_bounds("search-row-0").is_some());
        launcher.read_with(cx, |view, _| {
            assert!(!view.queries.pending);
            assert_eq!(view.state.items.len(), matches);
        });
    }
    assert_no_launches(cx);
}

#[gpui::test]
fn typing_ahead_keeps_old_rows_inert_and_enter_targets_only_the_latest_query(
    cx: &mut TestAppContext,
) {
    let (launcher, cx) = setup(cx);
    seed_recent_apps(&launcher, cx, 3);
    cx.simulate_input("App01");
    cx.run_until_parked();
    let old = launcher.read_with(cx, |view, _| view.queries.ready_epoch());
    let pending = launcher.read_with(cx, |view, _| view.queries.hold_search());
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("App");
    cx.simulate_keystrokes("enter");
    cx.simulate_input("0");
    cx.simulate_input("2");
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(120));
    cx.run_until_parked();
    launcher.read_with(cx, |view, _| {
        assert!(view.queries.pending);
        assert_eq!(view.state.items[0].title, "App01");
        assert!(!view.queries.accepts_click(old));
    });
    click(cx, "search-row-0");
    right_click(cx, "search-row-0");
    assert!(cx.debug_bounds("item-context-menu").is_none());
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-1"
    } else {
        "ctrl-1"
    });
    cx.simulate_keystrokes("tab");
    assert!(cx.debug_bounds("search-actions").is_none());
    cx.simulate_keystrokes("enter enter");
    assert_no_launches(cx);
    drop(pending);
    cx.run_until_parked();
    launcher.read_with(cx, |view, _| {
        assert!(!view.queries.pending);
        assert!(!view.queries.accepts_click(old));
        assert_eq!(view.state.items[0].title, "App02");
    });
    wait_for(&launcher, cx, |view| !view.is_visible());
    cx.read(|app| {
        let launches = &app.global::<Fixture>().launches;
        assert_eq!(launches.try_recv().unwrap(), "/Applications/App02.app");
        assert!(launches.try_recv().is_err());
    });
}
