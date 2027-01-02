use super::{AppService, LauncherView, LauncherWindow, LifecycleTier};
use dotools_platform::{
    ClipboardBackend, DiscoveredApp, ForegroundWindowIdentity, NotificationBackend,
    NotificationReceipt, PlatformActions,
};
use dotools_protocol::{DomainResult, NotificationPermissionStatus};
use dotools_storage::Storage;
use gpui::{Entity, TestAppContext, VisualTestContext, px, size};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

#[derive(Default)]
struct MemoryClipboard(Mutex<Option<String>>);

impl ClipboardBackend for MemoryClipboard {
    fn read_text(&self) -> DomainResult<Option<String>> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn write_text(&self, text: &str) -> DomainResult<()> {
        *self.0.lock().unwrap() = Some(text.into());
        Ok(())
    }

    fn has_sensitive_exclusion_marker(&self) -> bool {
        false
    }

    fn capture_foreground_window(&self) -> Option<ForegroundWindowIdentity> {
        Some(ForegroundWindowIdentity {
            pid: 13,
            app_name: "Notes".into(),
            bundle_id: None,
        })
    }
}

// GPUI polls fixture futures outside Tokio. Do not query the machine's permission
// settings or issue real notifications when testing list layout and refresh.
struct TestNotifications;

#[async_trait::async_trait]
impl NotificationBackend for TestNotifications {
    async fn permission_status(&self) -> NotificationPermissionStatus {
        NotificationPermissionStatus::NotDetermined
    }

    async fn send_now(
        &self,
        title: &str,
        body: &str,
        link: Option<&str>,
    ) -> DomainResult<NotificationReceipt> {
        assert_eq!(
            (title, body, link),
            ("DoTools", crate::messages::rem_test_body(), None)
        );
        Ok(NotificationReceipt {
            status: dotools_protocol::OccurrenceStatus::Submitted,
            permission_status: NotificationPermissionStatus::NotDetermined,
            os_notification_id: None,
            detail: None,
        })
    }
}

struct LaunchRecorder(mpsc::Sender<String>);

impl PlatformActions for LaunchRecorder {
    fn launch_app(&self, id: &str, _: &[String]) -> DomainResult<()> {
        self.0.send(id.to_owned()).unwrap();
        Ok(())
    }
    fn open_path(&self, path: &str) -> DomainResult<()> {
        self.0.send(path.into()).unwrap();
        if !std::path::Path::new(path).exists() {
            return Err(dotools_protocol::DomainError::new(
                dotools_protocol::ErrorCode::NotFound,
                "missing fixture",
            ));
        }
        Ok(())
    }
    fn reveal_path(&self, path: &str) -> DomainResult<()> {
        self.0.send(format!("reveal:{path}")).unwrap();
        Ok(())
    }
    fn choose_application(&self, path: &str) -> DomainResult<()> {
        self.0.send(format!("choose:{path}")).unwrap();
        Ok(())
    }
    fn open_url(&self, url: &str) -> DomainResult<()> {
        if url == "https://example.invalid/controlled-error" {
            self.0.send("attempt:controlled-error".to_owned()).unwrap();
            return Err(dotools_protocol::DomainError::new(
                dotools_protocol::ErrorCode::Internal,
                "simulated extension failure",
            ));
        }
        self.0.send(format!("url:{url}")).unwrap();
        Ok(())
    }
    fn is_window_running(&self, _: &str) -> DomainResult<bool> {
        Ok(false)
    }
}

pub(super) struct Fixture {
    pub(super) storage: Storage,
    clipboard: Arc<MemoryClipboard>,
    pub(super) launches: mpsc::Receiver<String>,
    pub(super) runtime: tokio::runtime::Runtime,
    _profile: tempfile::TempDir,
}
impl gpui::Global for Fixture {}

pub(super) fn fixture_storage(cx: &VisualTestContext) -> Storage {
    cx.read(|app| app.global::<Fixture>().storage.clone())
}

pub(super) fn setup(cx: &mut TestAppContext) -> (Entity<LauncherWindow>, &mut VisualTestContext) {
    let profile = tempfile::tempdir().unwrap();
    // GPUI's deterministic test scheduler requires wakeups on its own thread.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (tx, launches) = mpsc::channel();
    let storage = Storage::open(profile.path()).unwrap();
    let clipboard = Arc::new(MemoryClipboard::default());
    let service = AppService::with_backends(
        storage.clone(),
        false,
        Arc::new(LaunchRecorder(tx)),
        Arc::new(TestNotifications),
        clipboard.clone(),
    )
    .unwrap();
    let handle = runtime.handle().clone();
    cx.set_global(Fixture {
        storage,
        clipboard,
        launches,
        runtime,
        _profile: profile,
    });
    let window = cx.open_window(size(px(720.), px(480.)), |window, cx| {
        LauncherWindow::new(service, handle, window, cx)
    });
    let launcher = window.root(cx).unwrap();
    let cx = VisualTestContext::from_window(*window, cx).into_mut();
    cx.run_until_parked();
    (launcher, cx)
}

#[gpui::test]
fn duplicate_names_show_distinct_sources_and_long_paths_keep_the_parent(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    launcher.read_with(cx, |view, _| {
        view.service
            .index_discovered_apps(&["A", "B"].map(|folder| DiscoveredApp {
                app_id: folder.into(),
                name: "Notes".into(),
                localized_name: None,
                path: format!("/Applications/{folder}/Notes.app"),
                icon: None,
            }))
            .unwrap();
    });
    cx.simulate_input("notes");
    settle_query(cx);
    launcher.read_with(cx, |view, _| {
        let items = &view.state.items;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, items[1].title);
        let sources: Vec<_> = items.iter().map(super::search::search_subtitle).collect();
        assert_ne!(sources[0], sources[1]);
        assert!(sources.iter().all(|s| s.ends_with("/Notes.app")));
        let mut file = items[0].clone();
        file.kind = super::ItemKind::File;
        file.title = "合同.docx".into();
        file.subtitle = Some("  ".into());
        let mut paths = Vec::new();
        for parent in ["客户一", "客户二"] {
            file.source_hint = Some(format!(
                r"D:\{}\{parent}\合同.docx",
                "深层目录\\".repeat(24)
            ));
            let path = super::search::search_subtitle(&file);
            assert!(path.starts_with("D:\\") && path.contains('…') && path.contains(parent));
            paths.push(path);
        }
        assert_ne!(paths[0], paths[1]);
        file.subtitle = Some("自定义副标题".into());
        assert_eq!(super::search::search_subtitle(&file), "自定义副标题");
        let mut shortcut = file.clone();
        shortcut.kind = super::ItemKind::Shortcut;
        shortcut.launch_preview = Some("AI · Editor (/Applications/Editor.app)".into());
        assert_eq!(
            super::search::search_subtitle(&shortcut),
            "AI · Editor (/Applications/Editor.app)"
        );
        file.stale = true;
        assert_eq!(
            super::search::search_subtitle(&file),
            "已失效 · 自定义副标题"
        );
    });
}

#[gpui::test]
fn search_enter_waits_for_ime_commit_and_activates_the_committed_query(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler;
    let (launcher, cx) = setup(cx);
    let input = launcher.read_with(cx, |view, _| {
        view.service
            .index_discovered_apps(&[DiscoveredApp {
                app_id: "app:notes".into(),
                name: "Notes".into(),
                localized_name: None,
                path: "Notes.app".into(),
                icon: None,
            }])
            .unwrap();
        view.search_input.clone()
    });
    cx.simulate_input("no");
    settle_query(cx);
    assert_eq!(launcher.read_with(cx, |view, _| view.state.items.len()), 1);
    cx.update(|window, cx| {
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(None, "tes", None, window, cx)
        });
    });
    // A hardware event lets the IME retain marked text until it commits.
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: false,
        prefer_character_input: true,
    });
    settle_query(cx);
    launcher.read_with(cx, |view, app| {
        assert!(view.is_visible());
        assert!(input.read(app).is_composing());
        assert!(app.global::<Fixture>().launches.try_recv().is_err());
    });
    cx.update(|window, cx| {
        input.update(cx, |input, cx| input.unmark_text(window, cx));
    });
    settle_query(cx);
    assert_eq!(
        input.read_with(cx, |input, _| input.text().to_owned()),
        "notes"
    );
    cx.simulate_keystrokes("enter");
    wait_for(&launcher, cx, |view| !view.is_visible());
    cx.read(|app| {
        assert_eq!(
            app.global::<Fixture>().launches.try_recv().unwrap(),
            "Notes.app"
        )
    });
}

#[gpui::test]
fn keyboard_navigation_activates_the_selected_result_and_hides(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    launcher.read_with(cx, |view, _| {
        view.service
            .index_discovered_apps(&["Note A", "Note B"].map(|name| DiscoveredApp {
                app_id: name.into(),
                name: name.into(),
                localized_name: None,
                path: name.into(),
                icon: None,
            }))
            .unwrap();
    });
    cx.simulate_input("note");
    settle_query(cx);
    launcher.read_with(cx, |view, _| {
        assert_eq!(view.state.items.len(), 2);
        assert_eq!(view.state.selected_index, 0);
    });
    cx.simulate_keystrokes("down");
    let selected = launcher.read_with(cx, |view, _| {
        assert_eq!(view.state.selected_index, 1);
        view.state.items[1].title.clone()
    });
    cx.simulate_keystrokes("up");
    launcher.read_with(cx, |view, _| assert_eq!(view.state.selected_index, 0));
    cx.simulate_keystrokes("down tab");
    assert!(cx.debug_bounds("search-actions").is_none());
    cx.simulate_keystrokes("enter");
    wait_for(&launcher, cx, |view| !view.is_visible());
    launcher.read_with(cx, |view, cx| {
        assert_eq!(view.search_input.read(cx).text(), "note");
        let launches = &cx.global::<Fixture>().launches;
        assert_eq!(launches.try_recv().unwrap(), selected);
    });
}

pub(super) fn wait_for(
    launcher: &Entity<LauncherWindow>,
    cx: &mut VisualTestContext,
    done: impl Fn(&LauncherWindow) -> bool,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        cx.read(|app| {
            app.global::<Fixture>()
                .runtime
                .block_on(tokio::task::yield_now())
        });
        cx.run_until_parked();
        if launcher.read_with(cx, |view, _| done(view)) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "launcher did not settle"
        );
    }
}

#[gpui::test]
fn backspace_then_escape_clears_the_query_before_hiding(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.simulate_input("note");
    settle_query(cx);
    cx.simulate_keystrokes("backspace");
    launcher.read_with(cx, |view, cx| {
        assert_eq!(view.search_input.read(cx).text(), "not")
    });
    cx.simulate_keystrokes("escape");
    launcher.read_with(cx, |view, cx| {
        assert_eq!(view.search_input.read(cx).text(), "")
    });
    cx.simulate_keystrokes("escape");
    launcher.read_with(cx, |view, _| assert!(!view.is_visible()));
}

#[gpui::test]
fn blur_hides_the_window_after_each_activation(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.deactivate_window();
    assert!(!launcher.read_with(cx, |view, _| view.is_visible()));
    cx.update(|window, cx| {
        window.activate_window();
        launcher.update(cx, |view, cx| view.on_window_shown(window, cx));
    });
    cx.run_until_parked();
    cx.deactivate_window();
    assert!(!launcher.read_with(cx, |view, _| view.is_visible()));
}

#[gpui::test]
fn blur_cancels_preedit_and_hides_without_waiting_for_ime(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler;

    let (launcher, cx) = setup(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.simulate_input("saved");
    let input = launcher.read_with(cx, |view, _| view.search_input.clone());
    cx.update(|window, cx| {
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(None, "ni", None, window, cx)
        })
    });
    cx.run_until_parked();
    assert!(input.read_with(cx, |input, _| input.is_composing()));
    assert!(launcher.read_with(cx, |view, _| view.is_visible()));
    cx.deactivate_window();
    assert!(!launcher.read_with(cx, |view, _| view.is_visible()));
    input.read_with(cx, |input, _| {
        assert!(!input.is_composing());
        assert_eq!(input.text(), "saved");
    });
    // A delayed unmark must not publish the discarded preedit as a new search.
    let epoch = launcher.read_with(cx, |view, _| view.activation_epoch);
    cx.update(|window, cx| {
        input.update(cx, |input, cx| input.unmark_text(window, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        launcher.read_with(cx, |view, _| view.activation_epoch),
        epoch
    );
    cx.update(|window, cx| {
        window.activate_window();
        launcher.update(cx, |view, cx| view.on_window_shown(window, cx));
    });
    cx.run_until_parked();
    input.read_with(cx, |input, _| {
        assert!(!input.is_composing());
        assert_eq!(input.text(), "");
    });
}

#[gpui::test]
fn toggle_uses_live_key_state_while_gpui_callbacks_are_queued(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, app| {
        assert!(window.is_window_active());
        launcher.update(app, |view, cx| {
            // The system has already ordered the old panel out while GPUI still thinks it has focus.
            view.test_native_active = Some(false);
            view.native_blur.trigger_for_test();
            crate::handle_launcher_event(crate::ShellEvent::Toggle, view, window, cx);
            assert!(view.is_visible());
            view.test_native_active = Some(true);
        });
    });
    cx.run_until_parked();
    assert!(launcher.read_with(cx, |v, _| v.is_visible()));
    cx.deactivate_window();
    cx.update(|window, app| {
        assert!(!window.is_window_active());
        launcher.update(app, |view, cx| {
            // A fresh key panel must toggle off even if GPUI hasn't delivered activation yet.
            assert!(view.is_visible());
            crate::handle_launcher_event(crate::ShellEvent::Toggle, view, window, cx);
            assert!(!view.is_visible());
        });
    });
}

#[gpui::test]
fn toggle_raises_a_hidden_window_then_hides_it_once_active(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.deactivate_window();
    assert!(!launcher.read_with(cx, |view, _| view.is_visible()));
    assert!(!cx.update(|window, _| window.is_window_active()));
    let toggle = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            launcher.update(cx, |view, cx| {
                crate::handle_launcher_event(crate::ShellEvent::Toggle, view, window, cx);
            });
        });
        cx.run_until_parked();
    };
    toggle(cx);
    assert!(launcher.read_with(cx, |view, _| view.is_visible()));
    assert!(cx.update(|window, _| window.is_window_active()));
    cx.simulate_input("note");
    settle_query(cx);
    launcher.read_with(cx, |view, cx| {
        assert_eq!(view.search_input.read(cx).text(), "note")
    });
    toggle(cx);
    assert!(!launcher.read_with(cx, |view, _| view.is_visible()));
    toggle(cx);
    assert!(launcher.read_with(cx, |view, _| view.is_visible()));
}

#[gpui::test]
fn clipboard_history_click_copies_and_requests_manual_paste(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    let policy = dotools_protocol::ClipboardPolicy {
        enabled: true,
        min_free_disk_bytes: 0,
        ..Default::default()
    };
    fixture_storage(cx)
        .record_text_clipboard(&policy, "a copied note", None)
        .unwrap()
        .unwrap();
    let menu = cx.debug_bounds("nav-menu-toggle").unwrap().center();
    cx.simulate_click(menu, Default::default());
    let tab = cx.debug_bounds("tab-clipboard").unwrap().center();
    cx.simulate_click(tab, Default::default());
    let row = cx.debug_bounds("cb-copy-0").unwrap().center();
    cx.simulate_click(row, Default::default());
    assert_eq!(
        cx.read(|app| app.global::<Fixture>().clipboard.read_text().unwrap())
            .as_deref(),
        Some("a copied note")
    );
    launcher.read_with(cx, |view, _| {
        let message = view.state.status_message.as_deref().unwrap();
        assert!(
            message.contains("已复制") && message.contains("手动粘贴"),
            "{message}"
        );
    });
}

#[test]
fn a_matching_foreground_window_does_not_authorize_synthetic_input() {
    use dotools_platform::PasteOutcome;
    let clipboard = MemoryClipboard::default();
    let mut target = clipboard.capture_foreground_window().unwrap();
    assert_eq!(
        clipboard.verify_and_paste("note", Some(&target)).unwrap(),
        PasteOutcome::CopiedOnlyManualPasteRequired
    );
    assert_eq!(clipboard.read_text().unwrap().as_deref(), Some("note"));
    target.pid += 1;
    for expected in [Some(&target), None] {
        assert_eq!(
            clipboard
                .verify_and_paste("another note", expected)
                .unwrap(),
            PasteOutcome::CopiedOnlyTargetChangedOrUnavailable
        );
        assert_eq!(
            clipboard.read_text().unwrap().as_deref(),
            Some("another note")
        );
    }
}

#[gpui::test]
fn failed_activation_keeps_the_window_open(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    launcher.read_with(cx, |view, _| {
        view.service
            .index_discovered_apps(&[DiscoveredApp {
                app_id: "editor".into(),
                name: "Editor".into(),
                localized_name: None,
                path: "Editor".into(),
                icon: None,
            }])
            .unwrap();
    });
    cx.simulate_input("edit");
    settle_query(cx);
    launcher.update(cx, |view, _| {
        view.state.items[0].primary_action = dotools_protocol::ActionSpec::RunPlugin {
            plugin_id: "missing".into(),
            input: None,
        };
    });
    cx.simulate_keystrokes("enter");
    wait_for(&launcher, cx, |view| {
        view.state
            .status_message
            .as_deref()
            .is_some_and(|s| s.starts_with("执行失败"))
    });
    assert!(launcher.read_with(cx, |view, _| view.is_visible()));
}

fn reopen_after_long_hide(view: &Entity<LauncherWindow>, cx: &mut VisualTestContext) {
    view.update(cx, |v, cx| {
        v.on_window_hidden(cx);
        // The lifecycle uses std::time::Instant, independent of GPUI's test clock.
        v.state
            .on_hide(std::time::Instant::now() - Duration::from_secs(31));
        v.tick_lifecycle(cx);
        assert_eq!(v.state.lifecycle, LifecycleTier::LongHidden);
        assert!(
            v.clipboard_page.items.is_empty()
                && v.reminder_page.items.is_empty()
                && v.diagnostics.is_none()
        );
    });
    cx.update(|window, app| view.update(app, |v, cx| v.on_window_shown(window, cx)));
    cx.run_until_parked();
}

#[gpui::test]
fn shortcut_validation_explains_the_limit_and_moves_typing_to_the_field(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    view.update(cx, |v, cx| {
        v.switch_view(LauncherView::QuickShortcutForm, cx)
    });
    cx.simulate_input(&"字".repeat(121));
    cx.simulate_keystrokes("tab");
    cx.simulate_input(&"x".repeat(65));
    cx.simulate_keystrokes("tab");
    cx.simulate_input("https://");
    for (index, parts) in [
        (0, ["名称", "120"]),
        (1, ["关键词", "64"]),
        (2, ["网址", "https://"]),
    ] {
        cx.simulate_keystrokes("enter");
        view.read_with(cx, |v, _| {
            let text = v.state.status_message.as_deref().unwrap();
            assert!(parts.iter().all(|p| text.contains(p)), "{text}");
            assert_eq!(v.state.shortcut_form.active_field, index);
        });
        if index < 2 {
            cx.simulate_keystrokes("backspace");
            view.read_with(cx, |v, _| assert!(v.state.status_message.is_none()));
        }
    }
    reopen_after_long_hide(&view, cx);
    view.read_with(cx, |v, _| {
        assert!(v.state.status_message.as_deref().unwrap().contains("网址"));
        assert_eq!(v.state.shortcut_form.name.chars().count(), 120);
        assert_eq!(v.state.shortcut_form.keyword.chars().count(), 64);
    });
}

#[gpui::test]
fn duplicate_keyword_failure_survives_blur_only_for_the_submitted_draft(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    view.update(cx, |v, cx| {
        v.switch_view(LauncherView::QuickShortcutForm, cx)
    });
    cx.simulate_input("Sample");
    cx.simulate_keystrokes("tab");
    cx.simulate_input("sample");
    cx.simulate_keystrokes("tab");
    cx.simulate_input("https://example.org");
    view.update(cx, |v, cx| {
        let manifest = v.state.shortcut_form.build_manifest_json().unwrap();
        v.service.create_local_shortcut_ui(&manifest).unwrap();
        v.submit_quick_shortcut(cx);
        assert!(v.shortcut_busy);
        v.on_window_hidden(cx);
    });
    wait_for(&view, cx, |v| !v.shortcut_busy);
    reopen_after_long_hide(&view, cx);
    view.read_with(cx, |v, _| {
        assert_eq!(
            v.state.status_message.as_deref(),
            Some(crate::messages::keyword_taken())
        );
        assert_eq!(v.state.shortcut_form.active_field, 1);
    });
    cx.simulate_input("2");
    reopen_after_long_hide(&view, cx);
    view.read_with(cx, |v, _| {
        assert_eq!(v.state.shortcut_form.keyword, "sample2");
        assert!(v.state.status_message.is_none());
    });
    cx.simulate_keystrokes("backspace");
    view.update(cx, |v, cx| {
        v.submit_quick_shortcut(cx);
        assert!(v.shortcut_busy);
        v.switch_view(LauncherView::Search, cx);
    });
    wait_for(&view, cx, |v| !v.shortcut_busy);
    view.update(cx, |v, cx| {
        assert!(v.state.status_message.is_none());
        crate::i18n::apply(crate::i18n::Language::English);
        v.switch_view(LauncherView::QuickShortcutForm, cx);
        assert!(
            v.state
                .status_message
                .as_deref()
                .unwrap()
                .contains("keyword")
        );
    });
    // Discard the draft while a duplicate check is running and reopen an
    // empty form before GPUI can deliver its response.
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.submit_quick_shortcut(cx);
            assert!(v.shortcut_busy);
            v.on_key_down(
                &gpui::KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("escape").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                },
                window,
                cx,
            );
            v.switch_view(LauncherView::QuickShortcutForm, cx);
        });
    });
    wait_for(&view, cx, |v| !v.shortcut_busy);
    view.read_with(cx, |v, _| {
        assert_eq!(v.state.shortcut_form, Default::default());
        assert!(v.state.status_message.is_none());
    });
}

#[gpui::test]
fn long_hide_restores_filtered_clipboard(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    view.update(cx, |v, cx| {
        let policy = dotools_protocol::ClipboardPolicy {
            enabled: true,
            min_free_disk_bytes: 0,
            ..Default::default()
        };
        for text in ["alpha", "beta"] {
            cx.global::<Fixture>()
                .storage
                .record_text_clipboard(&policy, text, None)
                .unwrap();
        }
        v.switch_view(LauncherView::Clipboard, cx);
    });
    cx.simulate_input("beta");
    settle_query(cx);
    assert_eq!(view.read_with(cx, |v, _| v.clipboard_page.items.len()), 1);
    reopen_after_long_hide(&view, cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.state.view),
        LauncherView::Search
    );
    view.update(cx, |v, cx| v.switch_view(LauncherView::Clipboard, cx));
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert_eq!(v.clipboard_page.items.len(), 1);
        assert_eq!(v.clipboard_page.items[0].preview.as_deref(), Some("beta"));
    });
}

#[gpui::test]
async fn long_hide_reloads_reminders(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |v, _| v.service.clone());
    service
        .create_reminder_ui(
            "Resume".into(),
            dotools_protocol::ScheduleSpec::RelativeSeconds { delay_seconds: 600 },
        )
        .await
        .unwrap();
    view.update(cx, |v, cx| v.switch_view(LauncherView::Reminders, cx));
    wait_for(&view, cx, |v| v.reminder_page.items.len() == 1);
    reopen_after_long_hide(&view, cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.state.view),
        LauncherView::Search
    );
    view.update(cx, |v, cx| v.switch_view(LauncherView::Reminders, cx));
    wait_for(&view, cx, |v| v.reminder_page.items.len() == 1);
}

#[gpui::test]
fn long_hide_reloads_diagnostics(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    view.update(cx, |v, cx| v.switch_view(LauncherView::Settings, cx));
    wait_for(&view, cx, |v| v.diagnostics.is_some());
    reopen_after_long_hide(&view, cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.state.view),
        LauncherView::Search
    );
    view.update(cx, |v, cx| v.switch_view(LauncherView::Settings, cx));
    wait_for(&view, cx, |v| v.diagnostics.is_some());
}

#[gpui::test]
fn hotkey_conflict_offers_a_replacement_in_diagnostics(cx: &mut TestAppContext) {
    use crate::tray::{DEFAULT_HOTKEY, HostShellHandles, HotkeyRegistrar};
    use global_hotkey::hotkey::HotKey;
    struct Conflict;
    impl HotkeyRegistrar for Conflict {
        fn register(&self, key: HotKey) -> bool {
            key != DEFAULT_HOTKEY.parse().unwrap()
        }
        fn unregister(&self, _: HotKey) -> bool {
            true
        }
    }
    let shell = HostShellHandles::with_registrar(Some(Box::new(Conflict)), DEFAULT_HOTKEY);
    assert!(!shell.open_label().contains("Alt+Space"));
    cx.set_global(crate::ShellGlobal(shell));
    let (view, cx) = setup(cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.state.view),
        LauncherView::Settings
    );
    wait_for(&view, cx, |v| v.diagnostics.is_some());
    let notices = cx.delivered_system_notifications();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].tag, super::HOTKEY_NOTIFICATION_TAG);
    view.update(cx, |view, cx| {
        view.switch_view(LauncherView::Search, cx);
        view.on_window_hidden(cx);
    });
    cx.simulate_system_notification_response(gpui::SystemNotificationResponse {
        tag: notices[0].tag.clone(),
        action_id: None,
    });
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |v, _| v.state.view),
        LauncherView::Settings
    );
    assert!(cx.debug_bounds("launcher-input").is_none());
    assert!(cx.debug_bounds("hotkey-input").is_some());
    cx.simulate_keystrokes("ctrl-shift-k");
    view.read_with(cx, |v, app| {
        assert_eq!(v.active_input().unwrap().read(app).text(), "Ctrl+Shift+K");
    });
    cx.simulate_keystrokes("escape");
    assert_eq!(
        view.read_with(cx, |v, _| v.state.view),
        LauncherView::Settings
    );
    cx.simulate_input("K");
    cx.simulate_keystrokes("enter");
    view.read_with(cx, |v, app| {
        assert_eq!(v.active_input().unwrap().read(app).text(), "K");
        assert!(v.service.launcher_hotkey_ui().unwrap().is_none());
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Ctrl+Shift+K");
    let save = cx.debug_bounds("hotkey-save").unwrap().center();
    cx.simulate_click(save, Default::default());
    wait_for(&view, cx, |v| {
        v.diagnostics.as_ref().is_some_and(|d| d.hotkey_registered)
    });
    let saved = view.read_with(cx, |v, _| v.service.launcher_hotkey_ui().unwrap().unwrap());
    assert!(view.read_with(cx, |v, app| {
        v.active_input().unwrap().read(app).text().is_empty()
    }));
    let button = cx.debug_bounds("record-hotkey").unwrap().center();
    cx.simulate_click(button, Default::default());
    cx.simulate_keystrokes("ctrl-shift-k enter");
    assert_eq!(
        view.read_with(cx, |v, _| v.service.launcher_hotkey_ui().unwrap().unwrap()),
        saved
    );
    let button = cx.debug_bounds("test-hotkey").unwrap().center();
    cx.simulate_click(button, Default::default());
    view.update(cx, |v, cx| {
        assert!(v.handle_hotkey_test(cx));
        assert!(!v.handle_hotkey_test(cx));
    });
    let mut restarted = HostShellHandles::with_registrar(Some(Box::new(Conflict)), &saved);
    assert_eq!(restarted.open_label(), "打开 DoTools (Ctrl+Shift+K)");
    assert!(restarted.change_hotkey("K", |_| true).is_err());
    assert!(restarted.change_hotkey("Ctrl+J", |_| false).is_err());
    assert_eq!(restarted.open_label(), "打开 DoTools (Ctrl+Shift+K)");
    let reset = cx.debug_bounds("hotkey-reset").unwrap().center();
    cx.simulate_click(reset, Default::default());
    cx.read(|app| {
        assert_eq!(
            app.global::<crate::ShellGlobal>().0.open_label(),
            "打开 DoTools (Ctrl+Shift+K)"
        )
    });
    assert_eq!(
        view.read_with(cx, |v, _| v.service.launcher_hotkey_ui().unwrap().unwrap()),
        saved
    );
}

#[cfg(windows)]
#[gpui::test]
fn diagnostics_can_repair_or_remove_a_previous_login_item(cx: &mut TestAppContext) {
    use crate::login::{LoginItem, LoginState};
    use std::{cell::RefCell, rc::Rc};

    struct FakeLogin(Rc<RefCell<LoginState>>);
    impl LoginItem for FakeLogin {
        fn state(&self) -> LoginState {
            self.0.borrow().clone()
        }
        fn set_enabled(&self, enabled: bool, expected: &LoginState) -> Result<(), &'static str> {
            assert_eq!(&self.state(), expected);
            self.0.replace(if enabled {
                LoginState::Registered
            } else {
                LoginState::Disabled
            });
            Ok(())
        }
    }
    let state = Rc::new(RefCell::new(LoginState::Disabled));
    cx.set_global(crate::LoginGlobal(Box::new(FakeLogin(state.clone()))));
    let (view, cx) = setup(cx);
    for (action, result) in [
        ("toggle-login", LoginState::Registered),
        ("remove-login", LoginState::Disabled),
    ] {
        state.replace(LoginState::Previous(
            r#""C:\DoTools old\dotools.exe" --hidden"#.into(),
        ));
        view.update(cx, |v, cx| v.switch_view(LauncherView::Settings, cx));
        cx.run_until_parked();
        let button = cx.debug_bounds(action).unwrap().center();
        cx.simulate_click(button, Default::default());
        assert_eq!(*state.borrow(), result);
        assert!(cx.debug_bounds("remove-login").is_none());
        view.update(cx, |v, cx| v.switch_view(LauncherView::Search, cx));
        cx.run_until_parked();
    }
}

#[gpui::test]
fn reminder_page_shows_settings_guidance_only_when_notifications_are_denied(
    cx: &mut TestAppContext,
) {
    let (view, cx) = setup(cx);
    view.update(cx, |v, cx| v.switch_view(LauncherView::Reminders, cx));
    cx.run_until_parked();
    for permission in [
        NotificationPermissionStatus::Denied,
        NotificationPermissionStatus::Granted,
    ] {
        view.update(cx, |v, cx| {
            v.reminder_page.perm = permission;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("rem-permission-denied").is_some(),
            permission == NotificationPermissionStatus::Denied
        );
    }
}

#[gpui::test]
fn first_reminder_offers_login_startup_without_enabling_it(cx: &mut TestAppContext) {
    use crate::login::{LoginItem, LoginState};
    use std::{cell::Cell, rc::Rc};
    struct FakeLogin(Rc<Cell<bool>>);
    impl LoginItem for FakeLogin {
        fn state(&self) -> LoginState {
            if self.0.get() {
                LoginState::Registered
            } else {
                LoginState::Disabled
            }
        }
        fn set_enabled(&self, enabled: bool, _: &LoginState) -> Result<(), &'static str> {
            self.0.set(enabled);
            Ok(())
        }
    }
    let enabled = Rc::new(Cell::new(false));
    cx.set_global(crate::LoginGlobal(Box::new(FakeLogin(enabled.clone()))));
    let (view, cx) = setup(cx);
    view.update(cx, |v, cx| v.switch_view(LauncherView::Reminders, cx));
    cx.run_until_parked();
    cx.simulate_input("Tea");
    let create = cx.debug_bounds("rem-quick-add").unwrap().center();
    cx.simulate_click(create, Default::default());
    wait_for(&view, cx, |v| !v.reminder_page.items.is_empty());
    assert!(cx.debug_bounds("login-enable").is_some());
    assert!(!enabled.get());
    let later = cx.debug_bounds("login-later").unwrap().center();
    cx.simulate_click(later, Default::default());
    assert!(!enabled.get());
    view.update(cx, |v, cx| v.switch_view(LauncherView::Settings, cx));
    cx.run_until_parked();
    let toggle = cx.debug_bounds("toggle-login").unwrap().center();
    cx.simulate_click(toggle, Default::default());
    assert!(enabled.get());
    cx.simulate_click(toggle, Default::default());
    assert!(!enabled.get());
    view.update(cx, |v, cx| v.switch_view(LauncherView::Reminders, cx));
    wait_for(&view, cx, |v| !v.reminder_page.items.is_empty());
    assert!(cx.debug_bounds("login-enable").is_none());
}

#[gpui::test]
async fn service_updates_recents_only_after_successful_activation(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    let service = launcher.read_with(cx, |v, _| v.service.clone());
    service
        .index_discovered_apps(&[DiscoveredApp {
            app_id: "notes".into(),
            name: "Notes".into(),
            path: "Notes".into(),
            icon: None,
            localized_name: None,
        }])
        .unwrap();
    let item = service.search_local("notes", 9).unwrap().remove(0);
    assert!(service.search_local("", 9).unwrap().is_empty());
    service.activate_ui_item(&item, "", false).await.unwrap();
    assert!(
        service
            .search_local("", 9)
            .unwrap()
            .iter()
            .any(|i| i.id == item.id)
    );
    assert_eq!(service.home_grid_snapshot_ui(16).unwrap()[0].id, item.id);
}

#[gpui::test]
fn held_enter_repeated_submits_and_double_clicks_do_not_relaunch(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    launcher.update(cx, |view, _| {
        view.service
            .index_discovered_apps(&[DiscoveredApp {
                app_id: "Note".into(),
                name: "Note".into(),
                localized_name: None,
                path: "Note".into(),
                icon: None,
            }])
            .unwrap();
    });
    cx.simulate_input("note");
    settle_query(cx);
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
    assert!(launcher.read_with(cx, |v, _| v.activating.is_empty()));
    cx.simulate_keystrokes("enter enter enter");
    wait_for(&launcher, cx, |v| v.activating.is_empty());
    cx.read(|app| assert_eq!(app.global::<Fixture>().launches.try_iter().count(), 1));
    assert!(!launcher.read_with(cx, |view, _| view.is_visible()));
    cx.update(|window, cx| {
        launcher.update(cx, |view, cx| view.on_window_shown(window, cx));
    });
    cx.simulate_input("note");
    settle_query(cx);
    let position = cx.debug_bounds("search-row-0").unwrap().center();
    cx.simulate_click(position, Default::default());
    wait_for(&launcher, cx, |v| v.activating.is_empty());
    cx.simulate_event(gpui::MouseDownEvent {
        position,
        click_count: 2,
        ..Default::default()
    });
    cx.simulate_event(gpui::MouseUpEvent {
        position,
        click_count: 2,
        ..Default::default()
    });
    wait_for(&launcher, cx, |v| v.activating.is_empty());
    cx.read(|app| assert_eq!(app.global::<Fixture>().launches.try_iter().count(), 1));
}

#[gpui::test]
fn transient_results_have_no_secondary_actions(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    for query in ["=12*34", "uuid"] {
        cx.simulate_input(query);
        settle_query(cx);
        cx.simulate_keystrokes("tab");
        assert!(cx.debug_bounds("search-actions").is_none());
        view.read_with(cx, |v, _| assert!(v.state.selected_item().is_some()));
        cx.simulate_keystrokes("escape");
    }
}

#[gpui::test]
fn invalid_form_and_long_search_feedback_fit_the_window(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    view.update(cx, |v, cx| {
        v.switch_view(LauncherView::QuickShortcutForm, cx)
    });
    cx.simulate_keystrokes("enter");
    view.read_with(cx, |v, _| {
        assert!(
            v.state
                .status_message
                .as_ref()
                .unwrap()
                .contains("请填写名称")
        )
    });
    view.update(cx, |v, cx| {
        v.switch_view(LauncherView::Search, cx);
        v.state.status_message = Some("长错误消息\n".repeat(500));
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("status-bar").is_none());
    assert!(cx.debug_bounds("footer-keys").is_none());
    let message = cx.debug_bounds("search-feedback").unwrap();
    assert!(message.right() <= px(720.) && message.bottom() <= px(480.));
}

#[gpui::test]
fn tab_shortcuts_walk_fields_and_restore_queries(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    cx.simulate_input("query");
    cx.simulate_keystrokes("ctrl-shift-tab ctrl-shift-tab");
    assert_eq!(
        view.read_with(cx, |v, _| v.state.view),
        LauncherView::QuickShortcutForm
    );
    cx.simulate_input("Name");
    cx.simulate_keystrokes("tab");
    cx.simulate_input("keyword");
    cx.simulate_keystrokes("tab");
    cx.simulate_input("https://example.org");
    cx.simulate_keystrokes("shift-tab");
    view.read_with(cx, |v, app| {
        assert_eq!(v.active_input().unwrap().read(app).text(), "keyword");
        assert_eq!(v.search_input.read(app).text(), "query");
        assert_eq!(v.state.shortcut_form.name, "Name");
        assert_eq!(v.state.shortcut_form.url, "https://example.org");
    });
    cx.simulate_keystrokes("ctrl-tab ctrl-tab");
    view.read_with(cx, |v, app| {
        assert_eq!(v.state.view, LauncherView::Search);
        assert_eq!(v.search_input.read(app).text(), "query");
    });
}

#[gpui::test]
fn keyboard_copy_and_reminder_confirmation_do_not_launch_search_results(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let policy = dotools_protocol::ClipboardPolicy {
        enabled: true,
        min_free_disk_bytes: 0,
        ..Default::default()
    };
    for text in ["alpha", "beta"] {
        fixture_storage(cx)
            .record_text_clipboard(&policy, text, None)
            .unwrap();
    }
    cx.simulate_keystrokes("ctrl-tab");
    // The new tab must be populated before navigation can target a visible row.
    assert!(cx.debug_bounds("cb-copy-0").is_some());
    cx.simulate_keystrokes("up enter");
    let expected = view.read_with(cx, |v, _| {
        v.clipboard_page.items.last().unwrap().preview.clone()
    });
    cx.read(|app| {
        assert_eq!(
            app.global::<Fixture>().clipboard.read_text().unwrap(),
            expected
        )
    });
    cx.simulate_keystrokes("ctrl-tab");
    cx.simulate_input("Dinner");
    cx.simulate_keystrokes("enter");
    wait_for(&view, cx, |v| v.reminder_page.items.len() == 1);
    cx.simulate_keystrokes("down enter");
    assert!(cx.debug_bounds("rem-save").is_some());
    cx.simulate_keystrokes("escape");
    super::home_tests::click(cx, "reminder-delete-0");
    cx.simulate_keystrokes("enter");
    view.read_with(cx, |v, _| {
        assert!(v.pending_removal.is_some());
        assert_eq!(v.reminder_page.items.len(), 1);
    });
    cx.simulate_keystrokes("ctrl-enter");
    wait_for(&view, cx, |v| v.reminder_page.items.is_empty());
    cx.read(|app| assert!(app.global::<Fixture>().launches.try_recv().is_err()));
}

pub(super) fn accessibility_nodes(cx: &mut gpui::VisualTestContext) -> Vec<serde_json::Value> {
    let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
    let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
    tree["nodes"]
        .as_object()
        .unwrap()
        .values()
        .map(|node| node["aria"].clone())
        .collect()
}

pub(super) fn settle_query(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_millis(50));
    cx.run_until_parked();
}

#[gpui::test]
fn invalid_explicit_calculator_shows_a_soft_hint_without_a_copy_action(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    cx.simulate_accessibility_activation();
    for (query, expected) in [
        ("=1/0", "除数不能为零"),
        ("=3/(1-1)", "除数不能为零"),
        ("=1+", "请继续输入算式"),
        ("=(1+2", "括号不匹配"),
        ("=1^3", "不支持的运算"),
        ("=1+2)", "括号不匹配"),
        ("=3..2", "不支持的运算"),
        ("ordinary-unmatched-name-274", "暂无匹配结果"),
    ] {
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input(query);
        settle_query(cx);
        assert!(
            accessibility_nodes(cx)
                .iter()
                .any(|n| n["label"].as_str().is_some_and(|s| s.contains(expected))),
            "{query}"
        );
        cx.simulate_keystrokes("enter");
        view.read_with(cx, |v, _| {
            assert!(v.state.items.is_empty() && v.activating.is_empty());
            assert!(v.state.status_message.is_none());
        });
    }
}

#[gpui::test]
fn full_width_calculator_shows_normalized_input_and_copies_the_result(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    cx.simulate_accessibility_activation();
    cx.simulate_input("=（1＋2）×３");
    settle_query(cx);
    view.read_with(cx, |v, app| {
        assert_eq!(v.search_input.read(app).committed_text(), "=（1＋2）×３");
        assert_eq!(v.state.items[0].title, "9");
    });
    assert!(accessibility_nodes(cx).iter().any(|n| {
        n["description"]
            .as_str()
            .is_some_and(|s| s.contains("(1+2)*3"))
    }));
    cx.simulate_keystrokes("enter");
    wait_for(&view, cx, |v| v.activating.is_empty());
    cx.read(|app| {
        assert_eq!(
            app.global::<Fixture>()
                .clipboard
                .read_text()
                .unwrap()
                .as_deref(),
            Some("9")
        )
    });
}

#[gpui::test]
fn changing_tabs_cancels_enter_queued_during_search(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    cx.simulate_input("=1+2");
    cx.run_until_parked();
    view.read_with(cx, |v, _| assert_eq!(v.state.items[0].title, "3"));
    let pending = view.read_with(cx, |v, _| v.queries.hold_search());
    cx.simulate_input("0");
    cx.simulate_input("1");
    cx.simulate_keystrokes("enter");
    view.read_with(cx, |v, _| {
        assert!(v.queries.pending && v.activating.is_empty());
        assert_eq!(v.state.items[0].title, "3");
    });
    cx.simulate_keystrokes("ctrl-tab");
    drop(pending);
    settle_query(cx);
    view.read_with(cx, |v, _| {
        assert_eq!(v.state.view, LauncherView::Clipboard);
        assert!(v.activating.is_empty());
    });
    cx.read(|app| assert_eq!(app.global::<Fixture>().clipboard.read_text().unwrap(), None));
}

#[gpui::test]
fn clipboard_filters_the_full_body_but_only_copies_by_current_id(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let storage = fixture_storage(cx);
    let policy = dotools_protocol::ClipboardPolicy {
        enabled: true,
        min_free_disk_bytes: 0,
        ..Default::default()
    };
    let long = format!("{}tail-token", "界🙂".repeat(20000));
    let id = storage
        .record_text_clipboard(&policy, &long, None)
        .unwrap()
        .unwrap()
        .id;
    storage
        .record_text_clipboard(&policy, "unrelated", None)
        .unwrap();
    cx.simulate_keystrokes("ctrl-tab");
    cx.simulate_input("unrelated");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("TAIL-token");
    cx.executor().advance_clock(Duration::from_millis(39));
    view.read_with(cx, |v, _| {
        assert!(v.queries.pending);
        assert_eq!(v.clipboard_page.items.len(), 2);
    });
    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert_eq!(v.clipboard_page.total, 1);
        let item = &v.clipboard_page.items[0];
        assert_eq!(item.id, id);
        let snippet = item.preview.as_ref().unwrap();
        assert!(snippet.ends_with("tail-token"));
        assert!(snippet.chars().count() <= 128);
        assert_eq!(item.hit, Some(12..22));
    });
    let row = cx.debug_bounds("cb-copy-0").unwrap().center();
    cx.simulate_click(row, Default::default());
    cx.read(|app| {
        assert_eq!(
            app.global::<Fixture>()
                .clipboard
                .read_text()
                .unwrap()
                .as_deref(),
            Some(long.as_str())
        )
    });
    storage.delete_clipboard_entry(&id).unwrap();
    cx.simulate_click(row, Default::default());
    view.read_with(cx, |v, _| {
        assert!(v.state.status_message.as_ref().unwrap().contains("失败"))
    });
}

#[gpui::test]
fn windows_callbacks_can_reenter_gpui_and_skip_cancelled_shows(cx: &mut TestAppContext) {
    use std::cell::Cell;
    use std::rc::Rc;
    let (view, cx) = setup(cx);
    let count = Rc::new(Cell::new(0));
    for cancel in [false, true] {
        cx.update(|window, app| {
            let handle = window.window_handle().downcast::<LauncherWindow>().unwrap();
            let seq = view.update(app, |v, _| v.begin_native_show());
            let count = count.clone();
            crate::outside_window_update(
                handle,
                app,
                Some(seq),
                |_| Some(()),
                move |(), app| {
                    // Simulate the immediate callback made by ShowWindow/SetWindowPos.
                    handle
                        .update(app, |_, _, _| count.set(count.get() + 1))
                        .unwrap();
                },
            );
            if cancel {
                view.update(app, |v, cx| v.on_window_hidden(cx));
            }
        });
        cx.run_until_parked();
        assert_eq!(count.get(), 1);
    }
}

#[gpui::test]
fn reveal_resyncs_layout_after_the_platform_restores_initial_bounds(cx: &mut TestAppContext) {
    use gpui::{AppContext, px, size};
    let (_view, cx) = setup(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let desired = size(px(660.), px(440.));
    cx.update(|window, app| {
        // The Windows backend enqueues its initial placement on first activation.
        // TestWindow::resize changes the native size without a callback, just
        // like a synchronous SetWindowPos inside an existing window update.
        let handle = window.window_handle();
        app.spawn(async move |app| {
            app.update_window(handle, |_, win, _| win.resize(desired))
                .unwrap();
        })
        .detach();
        crate::show_native_window(window, app);
    });
    cx.run_until_parked();
    assert_eq!(cx.update(|win, _| win.viewport_size()), desired);
}

#[gpui::test]
fn reopen_resumes_a_reminder_editor_until_explicit_cancellation(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    view.update(cx, |v, cx| v.switch_view(LauncherView::Reminders, cx));
    cx.simulate_input("Dinner");
    view.update(cx, |v, cx| v.open_reminder_editor(None, cx));
    cx.simulate_keystrokes("tab ctrl-a");
    cx.simulate_input("19:45");
    reopen_after_long_hide(&view, cx);
    view.read_with(cx, |v, app| {
        assert_eq!(v.state.view, LauncherView::Reminders);
        assert_eq!(v.active_input().unwrap().read(app).text(), "19:45");
    });
    cx.simulate_keystrokes("enter");
    wait_for(&view, cx, |v| v.reminder_page.items.len() == 1);
    cx.simulate_keystrokes("down ctrl-enter ctrl-a");
    cx.simulate_input("Tea");
    reopen_after_long_hide(&view, cx);
    view.read_with(cx, |v, app| {
        assert_eq!(v.state.view, LauncherView::Reminders);
        assert_eq!(v.active_input().unwrap().read(app).text(), "Tea");
    });
    cx.simulate_keystrokes("escape");
    reopen_after_long_hide(&view, cx);
    view.read_with(cx, |v, _| {
        assert!(v.reminder_page.editor.is_none());
        assert_eq!(v.state.view, LauncherView::Search);
    });
}

#[gpui::test]
fn hidden_query_never_stalls_pending_and_native_reactivation_restores_search(
    cx: &mut TestAppContext,
) {
    let (launcher, cx) = setup(cx);
    launcher.read_with(cx, |view, _| {
        view.service
            .index_discovered_apps(&[DiscoveredApp {
                app_id: "safari".into(),
                name: "Safari".into(),
                localized_name: None,
                path: "/Applications/Safari.app".into(),
                icon: None,
            }])
            .unwrap();
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.deactivate_window();
    assert!(!launcher.read_with(cx, |view, _| view.is_visible()));

    // A query triggered while the launcher is logically hidden must never leave
    // `queries.pending` stuck true (which previously froze the UI on "正在搜索…").
    launcher.update(cx, |view, cx| {
        view.request_results("Safari".into(), 0, true, cx);
    });
    launcher.read_with(cx, |view, _| {
        assert!(!view.queries.pending);
    });

    // If the OS reactivates the window directly (without ShellEvent::Toggle),
    // `observe_window_activation` must resync visibility so search works normally.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert!(launcher.read_with(cx, |view, _| view.is_visible()));
    cx.simulate_input("Safari");
    settle_query(cx);
    launcher.read_with(cx, |view, _| {
        assert!(!view.queries.pending);
        assert_eq!(view.state.items.len(), 1);
        assert_eq!(view.state.items[0].title, "Safari");
    });
}

#[gpui::test]
fn immediate_hide_after_show_does_not_recenter_or_resurrect_visibility(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.deactivate_window();
    assert!(!launcher.read_with(cx, |view, _| view.is_visible()));

    cx.update(|window, app| {
        launcher.update(app, |view, cx| {
            crate::show_launcher_window(view, window, cx);
            view.on_window_hidden(cx);
            crate::hide_native_window(window, cx);
        });
    });
    cx.run_until_parked();
    assert!(!launcher.read_with(cx, |view, _| view.is_visible()));

    // A rapid show -> hide -> show burst must end visible and clean.
    cx.update(|window, app| {
        launcher.update(app, |view, cx| {
            crate::show_launcher_window(view, window, cx);
            view.on_window_hidden(cx);
            crate::hide_native_window(window, cx);
            crate::show_launcher_window(view, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(launcher.read_with(cx, |view, _| view.is_visible()));
}

#[gpui::test]
fn delayed_deactivation_after_reopen_does_not_cancel_fresh_show(cx: &mut TestAppContext) {
    let (launcher, cx) = setup(cx);
    launcher.read_with(cx, |view, _| {
        view.service
            .index_discovered_apps(&[DiscoveredApp {
                app_id: "notes".into(),
                name: "Notes".into(),
                localized_name: None,
                path: "/Applications/Notes.app".into(),
                icon: None,
            }])
            .unwrap();
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.deactivate_window();
    assert!(!launcher.read_with(cx, |view, _| view.is_visible()));

    // Reopen and simulate a stale `false` deactivation callback from the previous
    // hide's `orderOut` arriving before `finish_native_show` drains.
    cx.update(|window, app| {
        launcher.update(app, |view, cx| {
            crate::show_launcher_window(view, window, cx);
            view.reconcile_activation(false, window, cx);
            assert!(view.is_visible());
        });
    });
    cx.run_until_parked();
    assert!(launcher.read_with(cx, |view, _| view.is_visible()));

    // Even after `finish_native_show` settles, a stale `false` GPUI callback must
    // yield to live native state when the OS window is currently key & visible.
    cx.update(|window, app| {
        launcher.update(app, |view, cx| {
            view.test_native_active = Some(true);
            view.reconcile_activation(false, window, cx);
            view.test_native_active = None;
            assert!(view.is_visible());
        });
    });
    cx.simulate_input("Notes");
    settle_query(cx);
    launcher.read_with(cx, |view, _| {
        assert!(view.is_visible());
        assert_eq!(view.state.items.len(), 1);
        assert_eq!(view.state.items[0].title, "Notes");
    });
}

#[gpui::test]
fn delayed_activation_after_completion_and_queued_space_switch_stay_hidden(
    cx: &mut TestAppContext,
) {
    let (launcher, cx) = setup(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.deactivate_window();
    assert!(!launcher.read_with(cx, |view, _| view.is_visible()));

    // Case 1: GPUI macOS queues `activate_callback(true)` from inside deferred
    // `makeKeyAndOrderFront`, so it can arrive AFTER `finish_native_show` ran.
    let seq = cx.update(|window, app| {
        launcher.update(app, |view, cx| {
            view.on_window_shown(window, cx);
            let seq = view.begin_native_show();
            view.on_window_hidden(cx);
            crate::hide_native_window(window, cx);
            view.finish_native_show(seq, window, cx);
            // Delayed `true` arrives after `finish_native_show` but before the
            // extra foreground drain clears `discard_stale_activation`.
            view.reconcile_activation(true, window, cx);
            assert!(!view.is_visible());
            seq
        })
    });
    let _ = seq;
    cx.run_until_parked();
    assert!(!launcher.read_with(cx, |view, _| view.is_visible()));

    // Case 2: Even after suppression drains, a stale `true` callback is ignored
    // when live native OS state reports the window is already ordered out.
    cx.update(|window, app| {
        launcher.update(app, |view, cx| {
            view.test_native_active = Some(false);
            view.reconcile_activation(true, window, cx);
            view.test_native_active = None;
            assert!(!view.is_visible());
        });
    });

    // Case 3: A queued Space-switch / app-resign notification must block
    // reactivation and MUST NOT be erased by a late `true` callback.
    cx.update(|window, app| {
        launcher.update(app, |view, cx| {
            view.native_blur.trigger_for_test();
            view.reconcile_activation(true, window, cx);
            assert!(!view.is_visible());
            assert!(view.native_blur.is_pending());
        });
    });
    cx.run_until_parked();
    launcher.read_with(cx, |view, _| {
        assert!(!view.is_visible());
        assert!(!view.native_blur.is_pending());
    });

    // Once the blur task has drained, a subsequent genuine native reactivation
    // must recover visibility instead of remaining blocked by a latched flag.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert!(launcher.read_with(cx, |view, _| view.is_visible()));
}

#[gpui::test]
fn a_single_settled_clipboard_hit_copies_on_first_enter_and_filters_lock_old_rows(
    cx: &mut TestAppContext,
) {
    let (view, cx) = setup(cx);
    let storage = fixture_storage(cx);
    let policy = dotools_protocol::ClipboardPolicy {
        enabled: true,
        min_free_disk_bytes: 0,
        ..Default::default()
    };
    for i in 0..34 {
        storage
            .record_text_clipboard(&policy, &format!("Entry {i:02}"), None)
            .unwrap();
    }
    let text = format!("{}ZX9", "测试🙂".repeat(4000));
    storage.record_text_clipboard(&policy, &text, None).unwrap();
    cx.simulate_keystrokes("ctrl-tab");
    settle_query(cx);
    cx.simulate_input("zx9");
    settle_query(cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let clipboard = cx.read(|app| app.global::<Fixture>().clipboard.clone());
    assert!(clipboard.read_text().unwrap().as_deref() == Some(&text));
    view.read_with(cx, |v, _| {
        assert!(
            v.clipboard_page.items[0]
                .preview
                .as_ref()
                .unwrap()
                .contains("ZX9")
        );
        assert_eq!(
            v.state.status_message.as_deref(),
            Some(crate::messages::paste_hint())
        );
    });
    clipboard.write_text("untouched").unwrap();
    cx.simulate_input("x");
    assert!(cx.debug_bounds("cb-copy-0").is_some());
    cx.simulate_keystrokes("enter");
    for selector in ["cb-copy-0", "cb-pin-0", "cb-delete-0"] {
        let center = cx.debug_bounds(selector).unwrap().center();
        cx.simulate_click(center, Default::default());
    }
    view.read_with(cx, |v, _| {
        assert!(v.queries.pending && v.pending_removal.is_none());
        assert!(!v.clipboard_page.items[0].pinned);
    });
    settle_query(cx);
    cx.simulate_keystrokes("enter");
    assert_eq!(clipboard.read_text().unwrap().as_deref(), Some("untouched"));
    assert!(cx.debug_bounds("cb-clear").is_none());
    assert_eq!(storage.list_clipboard(None, 40).unwrap().len(), 35);
    assert!(
        storage
            .list_clipboard(None, 40)
            .unwrap()
            .iter()
            .all(|row| !row.pinned)
    );
}

#[gpui::test]
fn clipboard_pin_on_second_page_can_be_found_and_undone_by_id(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let storage = fixture_storage(cx);
    let policy = dotools_protocol::ClipboardPolicy {
        enabled: true,
        min_free_disk_bytes: 0,
        ..Default::default()
    };
    cx.simulate_keystrokes("ctrl-tab");
    settle_query(cx);
    assert!(cx.debug_bounds("cb-clear").is_none());
    for i in 0..35 {
        storage
            .record_text_clipboard(&policy, &format!("Entry {i:02}"), None)
            .unwrap();
    }
    cx.simulate_input("Entry");
    settle_query(cx);
    cx.simulate_keystrokes("pagedown");
    settle_query(cx);
    let id = view.read_with(cx, |v, _| v.clipboard_page.items[1].id.clone());
    let click = |cx: &mut VisualTestContext, selector: &'static str| {
        let center = cx.debug_bounds(selector).unwrap().center();
        cx.simulate_click(center, Default::default());
        settle_query(cx);
    };
    click(cx, "cb-pin-1");
    assert!(storage.clipboard_entry(&id).unwrap().unwrap().pinned);
    click(cx, "cb-view-pin");
    view.read_with(cx, |v, _| {
        assert_eq!(v.clipboard_page.offset, 0);
        assert!(v.navigation.is_selected(&id));
    });
    click(cx, "cb-undo-pin");
    view.read_with(cx, |v, app| {
        assert_eq!(v.clipboard_page.offset, 30);
        assert!(v.navigation.is_selected(&id));
        assert_eq!(v.search_input.read(app).text(), "Entry");
    });
    assert!(!storage.clipboard_entry(&id).unwrap().unwrap().pinned);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let expected = storage.clipboard_entry(&id).unwrap().unwrap().text_content;
    cx.read(|app| {
        assert_eq!(
            app.global::<Fixture>().clipboard.read_text().unwrap(),
            expected
        )
    });
}

#[gpui::test]
fn file_refresh_updates_visible_rows_and_never_retargets_an_old_key(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |v, _| v.service.clone());
    let files = tempfile::Builder::new()
        .prefix("dotools-fixture-")
        .tempdir()
        .unwrap();
    let first = files.path().join("星橙项目年度预算8427.txt");
    let added = files.path().join("星橙项目.txt");
    let renamed = files.path().join("星橙项目财务预算8427.txt");
    std::fs::write(&first, []).unwrap();
    service.scan_user_directory(files.path()).unwrap();
    cx.simulate_input("xcxm");
    settle_query(cx);
    let selected = view.read_with(cx, |v, _| v.state.selected_item().unwrap().id.clone());
    std::fs::write(&added, []).unwrap();
    service.scan_user_directory(files.path()).unwrap();
    settle_query(cx);
    view.read_with(cx, |v, _| {
        assert_eq!(v.state.items.len(), 2);
        assert_eq!(v.state.selected_item().unwrap().id, selected);
    });

    let pending = view.read_with(cx, |v, _| v.queries.hold_search());
    std::fs::rename(&first, &renamed).unwrap();
    service.scan_user_directory(files.path()).unwrap();
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    drop(pending);
    settle_query(cx);
    let slot = view.read_with(cx, |v, _| {
        assert!(v.activating.is_empty());
        assert!(v.state.items.iter().all(|item| item.id != selected));
        assert!(
            v.state
                .items
                .iter()
                .any(|item| item.title.contains("财务预算"))
        );
        v.state.items[0].title.clone()
    });

    let pending = view.read_with(cx, |v, _| v.queries.hold_search());
    std::fs::remove_file(files.path().join(&slot)).unwrap();
    service.scan_user_directory(files.path()).unwrap();
    cx.run_until_parked();
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-1"
    } else {
        "ctrl-1"
    });
    drop(pending);
    settle_query(cx);
    view.read_with(cx, |v, _| {
        assert!(v.activating.is_empty());
        assert_eq!(v.state.items.len(), 1);
        assert_ne!(v.state.items[0].title, slot);
    });
    cx.read(|app| assert!(app.global::<Fixture>().launches.try_recv().is_err()));
}

#[gpui::test]
fn file_refresh_f5_repairs_a_missed_event_and_waits_for_fresh_results(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let files = tempfile::Builder::new()
        .prefix("dotools-fixture-")
        .tempdir()
        .unwrap();
    let first = files.path().join("星橙项目年度预算8427.txt");
    let renamed = files.path().join("星橙项目财务预算8427.txt");
    std::fs::write(&first, []).unwrap();
    view.read_with(cx, |v, _| {
        v.service.scan_user_directory(files.path()).unwrap()
    });
    cx.simulate_input("xcxm");
    settle_query(cx);

    std::fs::rename(&first, &renamed).unwrap();
    cx.simulate_keystrokes("enter");
    wait_for(&view, cx, |v| v.activating.is_empty());
    let pending = view.read_with(cx, |v, _| v.queries.hold_search());
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert!(v.state.status_message.as_deref().unwrap().contains("F5"));
        assert!(v.queries.pending);
    });
    drop(pending);
    settle_query(cx);
    view.read_with(cx, |v, _| {
        assert!(v.state.status_message.is_none());
        assert_eq!(v.state.items.len(), 1);
        assert!(v.state.items[0].title.contains("财务预算"));
    });
    let pending = view.read_with(cx, |v, _| v.queries.hold_search());
    cx.simulate_keystrokes("f5");
    cx.simulate_input("cw");
    drop(pending);
    settle_query(cx);
    view.read_with(cx, |v, _| {
        assert_eq!(v.queries.displayed_query, "xcxmcw");
        assert_eq!(v.state.items.len(), 1);
    });
}

#[gpui::test]
fn direct_input_requires_enter_on_the_visible_https_destination(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    cx.simulate_input("example.org");
    settle_query(cx);
    view.read_with(cx, |v, _| {
        assert!(v.state.items.is_empty());
        assert_eq!(
            v.queries.direct_hint,
            Some(dotools_core::builtins::DirectHint::Https)
        );
    });
    cx.simulate_keystrokes("escape");
    settle_query(cx);
    let pending = view.read_with(cx, |v, _| v.queries.hold_search());
    cx.simulate_input("https://example.org/private?secret=1");
    cx.simulate_keystrokes("enter");
    drop(pending);
    settle_query(cx);
    view.read_with(cx, |v, _| {
        let item = v.state.selected_item().unwrap();
        assert_eq!(
            super::search::search_title(item),
            crate::messages::open_website()
        );
        assert_eq!(super::search::search_subtitle(item), "example.org/private");
        assert_eq!(
            v.state.status_message.as_deref(),
            Some(crate::messages::check_destination())
        );
    });
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-1"
    } else {
        "ctrl-1"
    });
    let pos = cx.debug_bounds("search-row-0").unwrap().center();
    cx.simulate_click(pos, Default::default());
    settle_query(cx);
    view.read_with(cx, |v, _| assert!(v.activating.is_empty()));
    cx.read(|app| assert!(app.global::<Fixture>().launches.try_recv().is_err()));
    cx.simulate_keystrokes("enter");
    wait_for(&view, cx, |v| !v.is_visible());
    cx.read(|app| {
        let launches = &app.global::<Fixture>().launches;
        assert_eq!(
            launches.try_recv().unwrap(),
            "url:https://example.org/private?secret=1"
        );
        assert!(launches.try_recv().is_err());
    });
    assert!(
        fixture_storage(cx)
            .list_recent_history(10)
            .unwrap()
            .is_empty()
    );
}

#[gpui::test]
fn file_tools_tab_and_ctrl_k_cycle_real_buttons_and_escape_returns_to_input(
    cx: &mut TestAppContext,
) {
    use super::home_tests::click;
    let (view, cx) = setup(cx);
    let svc = view.read_with(cx, |v, _| v.service.clone());
    let files = tempfile::Builder::new()
        .prefix("dotools-fixture-")
        .tempdir()
        .unwrap();
    let path = files.path().join("file-actions-8428.txt");
    std::fs::write(&path, b"x").unwrap();
    svc.scan_user_directory(files.path()).unwrap();
    cx.simulate_input("8428");
    settle_query(cx);
    cx.simulate_keystrokes("tab enter");
    cx.run_until_parked();
    cx.read(|app| {
        assert_eq!(
            app.global::<Fixture>()
                .clipboard
                .read_text()
                .unwrap()
                .as_deref(),
            path.to_str()
        )
    });
    let next = if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    };
    let mut check_action = |keys: &'static str, action: &str| {
        cx.simulate_keystrokes(keys);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.read(|app| {
            assert_eq!(
                app.global::<Fixture>().launches.try_recv().unwrap(),
                format!("{action}:{}", path.display())
            )
        });
    };
    check_action(next, "reveal");
    #[cfg(windows)]
    check_action("tab", "choose");
    cx.simulate_keystrokes("tab enter escape");
    cx.simulate_input("x");
    settle_query(cx);
    view.read_with(cx, |v, app| {
        assert_eq!(v.search_input.read(app).text(), "8428x")
    });
    cx.simulate_keystrokes("backspace");
    settle_query(cx);
    assert!(cx.debug_bounds("file-key-hints").is_some());
    click(cx, "toggle-file-hints");
    assert!(cx.debug_bounds("file-key-hints").is_none());
    click(cx, "toggle-file-hints");
    assert!(cx.debug_bounds("file-key-hints").is_some());
    cx.read(|app| assert!(app.global::<Fixture>().launches.try_recv().is_err()));
    assert!(svc.list_recent_history_ui(20).unwrap().is_empty());
}

#[gpui::test]
fn file_actions_are_scoped_to_the_visible_stable_selection(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let svc = view.read_with(cx, |v, _| v.service.clone());
    let files = tempfile::Builder::new()
        .prefix("dotools-fixture-")
        .tempdir()
        .unwrap();
    let path = files.path().join("星橙项目财务预算8427.txt");
    std::fs::write(&path, b"x").unwrap();
    svc.scan_user_directory(files.path()).unwrap();
    cx.simulate_input("8427");
    settle_query(cx);
    let copy = cx.debug_bounds("file-action-c").unwrap().center();
    cx.simulate_click(copy, Default::default());
    cx.run_until_parked();
    cx.read(|app| {
        assert_eq!(
            app.global::<Fixture>()
                .clipboard
                .read_text()
                .unwrap()
                .as_deref(),
            path.to_str()
        )
    });
    let mut check_action = |selector: &'static str, action: &str| {
        let pos = cx.debug_bounds(selector).unwrap().center();
        cx.simulate_click(pos, Default::default());
        cx.run_until_parked();
        cx.read(|app| {
            assert_eq!(
                app.global::<Fixture>().launches.try_recv().unwrap(),
                format!("{action}:{}", path.display())
            )
        });
    };
    check_action("file-action-r", "reveal");
    #[cfg(windows)]
    check_action("file-action-o", "choose");
    assert!(svc.list_recent_history_ui(20).unwrap().is_empty());
    let pending = view.read_with(cx, |v, _| v.queries.hold_search());
    cx.simulate_input("x");
    cx.run_until_parked();
    assert!(cx.debug_bounds("file-action-c").is_none());
    drop(pending);
}
