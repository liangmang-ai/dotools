pub mod input;
pub mod launcher;
pub mod state;
pub mod tray;

use dotools_core::AppService;
use dotools_protocol::DomainResult;
use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use gpui::{AppContext, Bounds, Global, WindowBounds, WindowKind, WindowOptions, px, size};
use launcher::LauncherWindow;
use state::LauncherView;
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle as TokioHandle;
use tray::HostShellHandles;
use tray_icon::menu::MenuEvent;

pub const CRATE_NAME: &str = "dotools-ui";

/// Stored in GPUI App globals so system tray icon and global hotkey manager live for the
/// entire application lifecycle and are never dropped when the startup `FnOnce` returns (P0-04).
struct ShellGlobal(#[allow(dead_code)] HostShellHandles);
impl Global for ShellGlobal {}

/// Launches the native pure-Rust GPUI 0.3.0 floating launcher UI with system tray & global hotkey.
pub fn run_gui(
    service: Arc<AppService>,
    tokio: TokioHandle,
    start_hidden: bool,
) -> DomainResult<()> {
    gpui_platform::application().run(move |cx| {
        // P0-04: Initialize tray & global hotkey AFTER GPUI event loop starts and store in App global
        let shell = HostShellHandles::initialize();
        service.set_hotkey_registered(shell.hotkey_registered);
        let hotkey_id = shell.toggle_hotkey_id;
        let menu_ids = shell.menu_ids.clone();
        cx.set_global(ShellGlobal(shell));

        let bounds = Bounds::centered(None, size(px(720.0), px(480.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: !start_hidden,
            show: !start_hidden,
            kind: WindowKind::PopUp,
            is_movable: true,
            ..Default::default()
        };
        let svc = service.clone();
        let handle = tokio.clone();
        let open_task = cx.open_window(options, move |window, cx| {
            cx.new(|cx| LauncherWindow::new(svc, handle, window, cx))
        });

        cx.spawn(async move |cx| {
            let Ok(window_handle) = open_task.await else {
                tracing::error!("failed to open GPUI launcher window; quitting GUI host");
                cx.update(|cx| cx.quit());
                return;
            };
            if start_hidden {
                cx.update(|cx| {
                    let _ = window_handle.update(cx, |view, _win, cx| view.on_window_hidden(cx));
                    cx.hide();
                });
            }

            let mut ticks: u64 = 0;
            loop {
                // Slow poll cadence when hidden to minimize idle background CPU/wakeups (P0-04)
                let currently_visible = cx.update(|cx| {
                    window_handle
                        .read_with(cx, |view, _| view.is_visible())
                        .unwrap_or(false)
                });
                let sleep_ms = if currently_visible { 50 } else { 150 };
                cx.background_executor()
                    .timer(Duration::from_millis(sleep_ms))
                    .await;
                ticks = ticks.wrapping_add(1);

                // Every ~2 seconds check long-hide 30s cache trim lifecycle
                if ticks.is_multiple_of(15) {
                    cx.update(|cx| {
                        let _ = window_handle.update(cx, |view, _win, cx| view.tick_lifecycle(cx));
                    });
                }

                while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
                    if Some(ev.id) == hotkey_id && ev.state == HotKeyState::Pressed {
                        cx.update(|cx| {
                            let is_vis = window_handle
                                .read_with(cx, |view, _| view.is_visible())
                                .unwrap_or(false);
                            if is_vis {
                                let _ = window_handle
                                    .update(cx, |view, _win, cx| view.on_window_hidden(cx));
                                cx.hide();
                            } else {
                                cx.activate(true);
                                let _ = window_handle.update(cx, |view, win, cx| {
                                    win.activate_window();
                                    view.on_window_shown(win, cx);
                                });
                            }
                        });
                    }
                }
                if let Some(ref ids) = menu_ids {
                    while let Ok(ev) = MenuEvent::receiver().try_recv() {
                        let clicked = ev.id.0.as_str();
                        if clicked == ids.quit_id {
                            cx.update(|cx| cx.quit());
                            return;
                        } else if clicked == ids.open_id {
                            cx.update(|cx| {
                                cx.activate(true);
                                let _ = window_handle.update(cx, |view, win, cx| {
                                    win.activate_window();
                                    view.on_window_shown(win, cx);
                                });
                            });
                        } else if clicked == ids.approvals_id {
                            cx.update(|cx| {
                                cx.activate(true);
                                let _ = window_handle.update(cx, |view, win, cx| {
                                    win.activate_window();
                                    view.on_window_shown(win, cx);
                                    view.switch_view(LauncherView::Approvals, cx);
                                });
                            });
                        } else if clicked == ids.diagnostics_id {
                            cx.update(|cx| {
                                cx.activate(true);
                                let _ = window_handle.update(cx, |view, win, cx| {
                                    win.activate_window();
                                    view.on_window_shown(win, cx);
                                    view.switch_view(LauncherView::Diagnostics, cx);
                                });
                            });
                        }
                    }
                }
            }
        })
        .detach();

        if !start_hidden {
            cx.activate(true);
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::state::{
        EnterOutcome, EscOutcome, ImeBuffer, LauncherState, LauncherView, LifecycleTier,
        ShortcutFormState,
    };
    use dotools_protocol::{ActionSpec, ItemId, ItemKind, ItemTarget, SearchItem};
    use std::time::{Duration, Instant};

    fn sample_item(id: &str, title: &str) -> SearchItem {
        SearchItem {
            id: ItemId::new(id),
            kind: ItemKind::Shortcut,
            title: title.into(),
            subtitle: Some("test".into()),
            icon: None,
            target: ItemTarget::Url {
                url: "https://example.com".into(),
            },
            primary_action: ActionSpec::OpenUrl {
                url: "https://example.com".into(),
            },
            secondary_actions: Vec::new(),
            source_hint: None,
            badge: None,
            pinned: false,
            stale: false,
        }
    }

    #[test]
    fn ime_composition_blocks_enter_and_esc_clears_composition_first() {
        let mut st = LauncherState::default();
        st.set_results(vec![sample_item("1", "小鸡游戏")]);

        // Start Chinese pinyin IME composition ("xiaoji")
        st.ime
            .replace_and_mark_text_in_utf16_range(None, "xiaoji", None);
        assert!(st.ime.is_composing());
        assert_eq!(st.handle_enter(), EnterOutcome::IgnoredWhileComposing);

        // Esc cancels composition without clearing committed text or hiding window
        assert_eq!(st.handle_esc(), EscOutcome::Consumed);
        assert!(!st.ime.is_composing());
        assert_eq!(st.handle_enter(), EnterOutcome::ActivateSelected);

        // Commit Chinese characters
        st.ime.replace_text_in_utf16_range(Some(0..6), "小鸡");
        assert_eq!(st.ime.text(), "小鸡");
        assert_eq!(st.ime.text_length_utf16(), 2);
    }

    #[test]
    fn esc_follows_five_layer_dismiss_order() {
        let mut st = LauncherState::default();
        st.set_results(vec![sample_item("1", "Safari")]);
        st.ime.set_text("saf");
        st.view = LauncherView::Approvals;
        st.actions_panel_open = true;
        st.ime.replace_and_mark_text_in_utf16_range(None, "a", None);

        // Layer 1: cancel IME composition
        assert_eq!(st.handle_esc(), EscOutcome::Consumed);
        assert!(!st.ime.is_composing());
        // Layer 2: close actions panel
        assert_eq!(st.handle_esc(), EscOutcome::Consumed);
        assert!(!st.actions_panel_open);
        // Layer 3: return to Search root view
        assert_eq!(st.handle_esc(), EscOutcome::Consumed);
        assert_eq!(st.view, LauncherView::Search);
        // Layer 4: clear query text
        assert_eq!(st.handle_esc(), EscOutcome::Consumed);
        assert!(st.ime.text().is_empty());
        // Layer 5: hide launcher window
        assert_eq!(st.handle_esc(), EscOutcome::HideWindow);
    }

    #[test]
    fn selection_lock_prevents_async_batch_jump_and_long_hide_trims_cache() {
        let mut st = LauncherState::default();
        st.set_results(vec![sample_item("a", "Alpha"), sample_item("b", "Beta")]);
        st.move_selection(1);
        assert_eq!(st.selected_item().unwrap().id.0.as_str(), "b");

        // Async Tier-2 batch prepends a new item "z"; selection lock keeps "b" highlighted
        st.set_results(vec![
            sample_item("z", "Zeta"),
            sample_item("a", "Alpha"),
            sample_item("b", "Beta"),
        ]);
        assert_eq!(st.selected_item().unwrap().id.0.as_str(), "b");
        assert_eq!(st.selected_index, 2);

        // Long hide (>30s) transitions to LongHidden and clears cached UI list
        let t0 = Instant::now();
        st.on_hide(t0);
        assert!(!st.tick_lifecycle(t0 + Duration::from_secs(10)));
        assert!(st.tick_lifecycle(t0 + Duration::from_secs(31)));
        assert_eq!(st.lifecycle, LifecycleTier::LongHidden);
        assert!(st.items.is_empty());
    }

    #[test]
    fn shortcut_form_validates_https_and_emits_strict_manifest() {
        let mut form = ShortcutFormState {
            name: "小鸡网页游戏".into(),
            keyword: "xj".into(),
            url: "http://insecure.example.com".into(),
            active_field: 0,
        };
        assert!(form.build_manifest_json().is_err());

        form.url = "https://xiaoji.example.com".into();
        let json = form.build_manifest_json().unwrap();
        assert!(json.contains("\"xj\""));
        assert!(json.contains("https://xiaoji.example.com"));
    }

    #[test]
    fn ime_buffer_utf16_handles_multibyte_chinese_and_emoji_backspace() {
        let mut buf = ImeBuffer::default();
        buf.set_text("小鸡🚀");
        assert_eq!(buf.text_length_utf16(), 4); // 1 + 1 + 2 (surrogate pair)
        buf.backspace();
        assert_eq!(buf.text(), "小鸡");
        assert_eq!(buf.text_length_utf16(), 2);
    }
}
