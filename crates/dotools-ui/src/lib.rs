mod i18n;

/// Desktop startup may fail before the profile preference can be read.
pub mod startup {
    use super::{i18n, messages};
    use dotools_core::AppService;

    pub fn initialize(service: Option<&AppService>) {
        if let Some(service) = service {
            i18n::load(service);
        } else {
            i18n::apply(i18n::Language::System);
        }
    }

    pub fn title() -> &'static str {
        messages::startup_title()
    }

    pub fn runtime(error: impl std::fmt::Display) -> String {
        messages::runtime_error(error)
    }
    pub fn reopen(error: dotools_protocol::DomainError) -> String {
        use dotools_protocol::ErrorCode;
        match error.code {
            ErrorCode::PlatformUnsupported => messages::headless_host().into(),
            ErrorCode::Timeout => messages::reopen_timeout().into(),
            ErrorCode::ProtocolMismatch => messages::reopen_mismatch().into(),
            code => messages::reopen_error(super::labels::error_code(code)),
        }
    }
    pub fn lock(path: &std::path::Path, error: impl std::fmt::Display) -> String {
        messages::lock_error(path.display(), error)
    }
    pub fn profile(path: &std::path::Path, error: impl std::fmt::Display) -> String {
        messages::profile_setup_error(path.display(), error)
    }
    pub fn ipc(error: impl std::fmt::Display) -> String {
        messages::ipc_error(error)
    }
    pub fn window(error: impl std::fmt::Display) -> String {
        messages::window_error(error)
    }

    #[test]
    fn english_reopen_error_uses_the_code_not_the_hosts_language() {
        use dotools_protocol::{DomainError, ErrorCode};
        i18n::apply(i18n::Language::English);
        for (code, expected) in [
            (ErrorCode::Timeout, "timed out"),
            (ErrorCode::ProtocolMismatch, "restart"),
            (ErrorCode::PlatformUnsupported, "headless"),
            (ErrorCode::PermissionDenied, "permission"),
        ] {
            let text = reopen(DomainError::new(code, "无法打开窗口")).to_lowercase();
            assert!(text.is_ascii() && text.contains(expected), "{text}");
        }
    }
}
pub mod input;

/// Sanitized version for the command line, settings and support reports.
pub const BUILD_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " · ", env!("DOTOOLS_BUILD"));
mod labels;
pub mod launcher;
mod login;
mod messages;
mod position;
pub mod state;
mod theme;
pub mod tray;

use position::LAUNCHER_WIDTH;
const PANEL_HEIGHT: f32 = 520.;

use dotools_core::AppService;
use dotools_protocol::{DomainError, DomainResult, ErrorCode};
use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use gpui::{AppContext, Bounds, Global, WindowBounds, WindowKind, WindowOptions, px, size};
use launcher::LauncherWindow;
use state::LauncherView;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::mpsc;
use tray::{HostShellHandles, TrayMenuIds};
use tray_icon::menu::MenuEvent;

pub const CRATE_NAME: &str = "dotools-ui";

/// Stored in GPUI App globals so system tray icon and global hotkey manager live for the
/// entire application lifecycle and are never dropped when the startup `FnOnce` returns.
struct ShellGlobal(#[allow(dead_code)] HostShellHandles);
impl Global for ShellGlobal {}

struct LoginGlobal(Box<dyn login::LoginItem>);
impl Global for LoginGlobal {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellEvent {
    Toggle,
    ItemHotkey(u32, u64),
    Open(Option<LauncherView>),
    Quit,
}

impl TrayMenuIds {
    fn action(&self, id: &str) -> Option<ShellEvent> {
        if id == self.open_id {
            Some(ShellEvent::Open(None))
        } else if id == self.settings_id {
            Some(ShellEvent::Open(Some(LauncherView::Settings)))
        } else if id == self.quit_id {
            Some(ShellEvent::Quit)
        } else {
            None
        }
    }
}

/// Block one thread on the native receivers. Only actionable events wake GPUI.
/// A separate stop signal lets the task shut down even when both sources are idle.
struct ShellEvents {
    events: mpsc::UnboundedReceiver<ShellEvent>,
    stop: crossbeam_channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl ShellEvents {
    fn start(
        hotkeys: crossbeam_channel::Receiver<GlobalHotKeyEvent>,
        menus: crossbeam_channel::Receiver<MenuEvent>,
        hotkey_id: Arc<AtomicU32>,
        item_routes: tray::ItemRoutes,
        menu_ids: Option<TrayMenuIds>,
    ) -> std::io::Result<Self> {
        let (sender, events) = mpsc::unbounded_channel();
        let (stop, shutdown) = crossbeam_channel::bounded(1);
        let thread = thread::Builder::new()
            .name("dotools-shell-events".into())
            .spawn(move || {
                loop {
                    let event = crossbeam_channel::select! {
                        recv(shutdown) -> _ => break,
                        recv(hotkeys) -> event => {
                            let Ok(event) = event else { break };
                            if event.id==0 || event.state!=HotKeyState::Pressed {None}
                            else if event.id==hotkey_id.load(Ordering::Acquire){Some(ShellEvent::Toggle)}
                            else {item_routes.read().ok().and_then(|map|map.get(&event.id).copied()).map(|generation|ShellEvent::ItemHotkey(event.id,generation))}
                        }
                        recv(menus) -> event => {
                            let Ok(event) = event else { break };
                            menu_ids.as_ref().and_then(|ids| ids.action(&event.id.0))
                        }
                    };
                    if let Some(event) = event
                        && sender.send(event).is_err()
                    {
                        break;
                    }
                }
            })?;
        Ok(Self {
            events,
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for ShellEvents {
    fn drop(&mut self) {
        let _ = self.stop.try_send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// On macOS NSApplication.terminate does not return to the caller of app.run.
// Other backends may return instead. Both paths own the same one-shot action.
fn once_on_exit(shutdown: impl FnOnce()) -> impl Fn() + Clone {
    let pending = Rc::new(Cell::new(Some(shutdown)));
    move || {
        if let Some(shutdown) = pending.take() {
            shutdown();
        }
    }
}

fn register_shutdown(cx: &gpui::App, shutdown: impl Fn() + 'static) {
    cx.on_app_quit(move |_| {
        // GPUI gives returned futures just 200ms. The host has its own bounded
        // drain and must release its lock before AppKit terminates the process.
        shutdown();
        std::future::ready(())
    })
    .detach();
}

fn abort_startup(
    error: DomainError,
    failure: &RefCell<Option<DomainError>>,
    report: impl FnOnce(&DomainError),
    quit: impl FnOnce(),
) {
    report(&error);
    failure.replace(Some(error));
    quit();
}

/// Launches the native floating launcher. Both callbacks run on the UI thread,
/// even on platforms that terminate the process without returning from GPUI.
pub fn run_gui(
    service: Arc<AppService>,
    tokio: TokioHandle,
    start_hidden: bool,
    mut launcher_requests: tokio::sync::watch::Receiver<()>,
    shutdown: impl FnOnce() + 'static,
    report_startup_error: impl FnOnce(&DomainError) + 'static,
) -> DomainResult<()> {
    let fallback = once_on_exit(shutdown);
    let on_quit = fallback.clone();
    let failure = Rc::new(RefCell::new(None));
    let startup_error = failure.clone();
    let app = gpui_platform::application();
    #[cfg(target_os = "macos")]
    {
        let reopen = service.clone();
        app.on_reopen(move |_| {
            let _ = reopen.request_launcher();
        });
    }
    app.run(move |cx| {
        register_shutdown(cx, on_quit);
        // Initialize tray & global hotkey AFTER GPUI event loop starts and store in App global
        i18n::load(&service);
        let configured = service.launcher_hotkey_ui().unwrap_or_default();
        let mut shell =
            HostShellHandles::initialize(configured.as_deref().unwrap_or(tray::DEFAULT_HOTKEY));
        match service.item_hotkeys_ui() {
            Ok(keys) => shell.restore_item_hotkeys(keys),
            Err(_) => tracing::warn!("unable to load item hotkeys"),
        }
        service.set_hotkey_registered(shell.active_name().is_some());
        let mut shell_events = match ShellEvents::start(
            GlobalHotKeyEvent::receiver().clone(),
            MenuEvent::receiver().clone(),
            shell.toggle_hotkey_id.clone(),
            shell.item_routes(),
            shell.menu_ids.clone(),
        ) {
            Ok(events) => events,
            Err(error) => {
                let error =
                    DomainError::new(ErrorCode::Internal, crate::messages::tray_error(error));
                // Show native modal UI outside the GPUI app borrow.
                cx.spawn(async move |cx| {
                    abort_startup(error, &startup_error, report_startup_error, || {
                        cx.update(|cx| cx.quit())
                    });
                })
                .detach();
                return;
            }
        };
        cx.set_global(ShellGlobal(shell));
        cx.set_global(LoginGlobal(Box::new(login::NativeLoginItem {
            profile: service.custom_profile_data_dir(),
        })));

        let bounds = Bounds::centered(None, size(px(LAUNCHER_WIDTH), px(PANEL_HEIGHT)), cx);
        // AppKit must configure and place the nonactivating panel before
        // its first order-in, including interactive startup.
        let show_immediately = !start_hidden && !cfg!(target_os = "macos");
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: show_immediately,
            show: show_immediately,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            ..Default::default()
        };
        let svc = service.clone();
        let handle = tokio.clone();
        let open_task = cx.open_window(options, move |window, cx| {
            cx.new(|cx| LauncherWindow::new(svc, handle, window, cx))
        });

        cx.spawn(async move |cx| {
            let window_handle = match open_task.await {
                Ok(handle) => handle,
                Err(error) => {
                    let error =
                        DomainError::new(ErrorCode::Internal, crate::messages::window_error(error));
                    abort_startup(error, &startup_error, report_startup_error, || {
                        cx.update(|cx| cx.quit())
                    });
                    return;
                }
            };
            if start_hidden {
                cx.update(|cx| {
                    let _ = window_handle.update(cx, |view, win, cx| {
                        view.on_window_hidden(cx);
                        hide_native_window(win, cx);
                    });
                });
            } else {
                cx.update(|cx| {
                    #[cfg(target_os = "macos")]
                    let _ = window_handle.update(cx, show_launcher_window);
                    #[cfg(not(target_os = "macos"))]
                    let _ = window_handle.update(cx, |_, win, cx| center_launcher(win, cx));
                });
            }

            while let Some(event) = tokio::select! {
                event = shell_events.events.recv() => event,
                result = launcher_requests.changed() => result.ok().map(|_| ShellEvent::Open(None)),
            } {
                if event == ShellEvent::Quit {
                    cx.update(|cx| cx.quit());
                    return;
                }
                cx.update(|cx| {
                    let _ = window_handle.update(cx, |view, win, cx| {
                        handle_launcher_event(event, view, win, cx);
                    });
                });
            }
        })
        .detach();

        if show_immediately {
            cx.activate(true);
        }
    });
    fallback();
    failure.take().map_or(Ok(()), Err)
}

fn handle_launcher_event(
    event: ShellEvent,
    view: &mut LauncherWindow,
    win: &mut gpui::Window,
    cx: &mut gpui::Context<LauncherWindow>,
) {
    if let ShellEvent::ItemHotkey(id, generation) = event {
        view.dispatch_item_hotkey(id, generation, cx);
        return;
    }
    if event == ShellEvent::Toggle
        && view.is_visible()
        && view
            .live_native_active(win)
            .unwrap_or_else(|| win.is_window_active())
        && view.handle_hotkey_test(cx)
    {
        return;
    }
    // A native hide can precede the activation callback. Raise an inactive window.
    if event == ShellEvent::Toggle
        && view.is_visible()
        && view
            .live_native_active(win)
            .unwrap_or_else(|| win.is_window_active())
    {
        view.on_window_hidden(cx);
        hide_native_window(win, cx);
        return;
    }
    show_launcher_window(view, win, cx);
    if let ShellEvent::Open(Some(target)) = event {
        view.switch_view(target, cx);
    }
}

/// Hides the native launcher window on both macOS and Windows.
/// `gpui_platform_windows 0.3.0`'s `Platform::hide()` is a no-op, so on Windows
/// we hide the underlying HWND directly via Win32 `ShowWindow(hwnd, SW_HIDE)`.
/// On macOS, `NSApplication::hide` alone can leave an `LSUIElement` floating
/// panel visible on screen (especially after focus loss or Space switches), so
/// we explicitly call `NSWindow::orderOut(None)` and only hide the app when it
/// is still active so focus returns cleanly to the previous foreground app.
pub(crate) fn hide_native_window(window: &gpui::Window, cx: &mut gpui::App) {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};

        if let Ok(handle) = HasWindowHandle::window_handle(window)
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            // SAFETY: GPUI lends the live native window handle on its UI thread for this call.
            unsafe {
                ShowWindow(win32.hwnd.get() as *mut core::ffi::c_void, SW_HIDE);
            }
        }
        let _ = cx;
    }
    #[cfg(target_os = "macos")]
    {
        // GPUI 0.3 TestPlatform::hide is unimplemented. Window tests still
        // exercise the launcher lifecycle and key handling up to this OS call.
        #[cfg(test)]
        if cx.is_test() {
            let _ = window;
            return;
        }
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSApplication, NSView};
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        if let Ok(handle) = HasWindowHandle::window_handle(window)
            && let RawWindowHandle::AppKit(app) = handle.as_raw()
        {
            // SAFETY: GPUI lends this live content view on the AppKit main thread.
            let view = unsafe { app.ns_view.cast::<NSView>().as_ref() };
            if let Some(panel) = view.window() {
                panel.orderOut(None);
            }
        }
        if MainThreadMarker::new()
            .is_some_and(|mtm| NSApplication::sharedApplication(mtm).isActive())
        {
            cx.hide();
        }
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = window;
        // GPUI 0.3 TestPlatform::hide is unimplemented. Window tests still
        // exercise the launcher lifecycle and key handling up to this OS call.
        #[cfg(test)]
        if cx.is_test() {
            return;
        }
        cx.hide();
    }
}

// Win32 can synchronously send WM_PAINT, WM_SIZE and input while showing or
// placing a window. Even a deferred update still holds GPUI's mutable App
// borrow. Resolve the live window first and return from update before calling
// Win32, without yielding or retaining a raw HWND across executor turns.
#[cfg(windows)]
fn queue_windows_operation(
    window: &gpui::Window,
    cx: &mut gpui::App,
    seq: Option<u64>,
    run: impl FnOnce(windows_sys::Win32::Foundation::HWND) + 'static,
) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Some(handle) = window.window_handle().downcast::<LauncherWindow>() else {
        return;
    };
    outside_window_update(
        handle,
        cx,
        seq,
        |win| match HasWindowHandle::window_handle(win).ok()?.as_raw() {
            RawWindowHandle::Win32(w) => Some(w.hwnd),
            _ => None,
        },
        move |hwnd, _| run(hwnd.get() as *mut _),
    );
}

#[cfg(any(windows, test))]
fn outside_window_update<T: 'static>(
    handle: gpui::WindowHandle<LauncherWindow>,
    cx: &mut gpui::App,
    seq: Option<u64>,
    prepare: impl FnOnce(&gpui::Window) -> Option<T> + 'static,
    run: impl FnOnce(T, &mut gpui::AsyncApp) + 'static,
) {
    cx.spawn(async move |cx| {
        let Ok(Some(value)) = handle.update(cx, |view, win, _| {
            if !view.is_visible() || seq.is_some_and(|seq| !view.is_latest_show(seq)) {
                return None;
            }
            prepare(win)
        }) else {
            return;
        };
        run(value, cx);
    })
    .detach();
}

fn center_launcher(window: &mut gpui::Window, cx: &mut gpui::App) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if let Ok(handle) = HasWindowHandle::window_handle(&*window) {
        match handle.as_raw() {
            #[cfg(windows)]
            RawWindowHandle::Win32(_) => {
                queue_windows_operation(window, cx, None, position::center_window)
            }
            #[cfg(target_os = "macos")]
            RawWindowHandle::AppKit(app) => {
                // SAFETY: this is the retained native content view of the live window.
                // We borrow it on the main thread for the duration of this call only.
                let view = unsafe { app.ns_view.cast::<objc2_app_kit::NSView>().as_ref() };
                position::center_window(view);
            }
            _ => {}
        }
    }
    // A synchronous native resize inside a GPUI window update cannot
    // re-enter the same window to notify its bounds observer.
    window.bounds_changed(cx);
}

/// Queries the live OS-level visibility and key/foreground state directly from
/// the native window handle, bypassing GPUI's asynchronously queued activation flag.
pub(crate) fn native_window_is_active(window: &gpui::Window) -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::NSView;
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let RawWindowHandle::AppKit(app) = HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        // SAFETY: GPUI lends this live content view on the AppKit main thread.
        let view = unsafe { app.ns_view.cast::<NSView>().as_ref() };
        let panel = view.window()?;
        Some(panel.isVisible() && panel.isKeyWindow())
    }
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsWindowVisible};

        let RawWindowHandle::Win32(win32) = HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        let hwnd = win32.hwnd.get() as HWND;
        // SAFETY: GPUI lends the live HWND on its UI thread for read-only state queries.
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return Some(false);
            }
            // During a foreground transition (or on a non-input desktop),
            // Windows can report no foreground HWND. Fall back to GPUI's
            // activation event until the OS has a definitive answer.
            let foreground = GetForegroundWindow();
            (!foreground.is_null()).then_some(foreground == hwnd)
        }
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        let _ = window;
        None
    }
}

/// Shows the launcher window and tracks its asynchronous platform activation so
/// an immediate hide (Esc, blur, or Space switch) cannot be undone by the
/// deferred native `makeKeyAndOrderFront` / centering task.
pub(crate) fn show_launcher_window(
    view: &mut LauncherWindow,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<LauncherWindow>,
) {
    view.on_window_shown(window, cx);
    let seq = view.begin_native_show();
    show_native_window_inner(window, Some(seq), cx);
}

/// Restores and activates the native launcher window on both macOS and Windows.
#[cfg(test)]
pub(crate) fn show_native_window(window: &mut gpui::Window, cx: &mut gpui::App) {
    show_native_window_inner(window, None, cx);
}

fn show_native_window_inner(window: &mut gpui::Window, show_seq: Option<u64>, cx: &mut gpui::App) {
    #[cfg(windows)]
    queue_windows_operation(window, cx, show_seq, |hwnd| {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SW_SHOW, ShowWindow};
        // SAFETY: the live launcher HWND was resolved on this foreground turn.
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
        }
    });
    #[cfg(target_os = "macos")]
    {
        // GPUI's PopUp is a nonactivating NSPanel. Make it key on the
        // current Space without asking NSApp to switch to its old Space.
        center_launcher(window, cx);
        #[cfg(test)]
        let native = !cx.is_test();
        #[cfg(not(test))]
        let native = true;
        if native && let Some(mtm) = objc2::MainThreadMarker::new() {
            let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
            if app.isHidden() {
                app.unhideWithoutActivation();
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    cx.activate(true);
    window.activate_window();
    // Both GPUI's macOS `activate_window()` (which defers `makeKeyAndOrderFront`)
    // and Windows's initial placement run on the foreground executor. Reconcile
    // on the same queue: center only if still visible, or re-hide if an immediate
    // blur/Esc/Space-switch hid the launcher before activation completed.
    if let (Some(seq), Some(launcher)) = (
        show_seq,
        window.window_handle().downcast::<LauncherWindow>(),
    ) {
        cx.spawn(async move |cx| {
            let _ = launcher.update(cx, |view, window, cx| {
                view.finish_native_show(seq, window, cx);
            });
        })
        .detach();
    } else {
        let handle = window.window_handle();
        cx.spawn(async move |cx| {
            let _ = cx.update_window(handle, |_, window, cx| center_launcher(window, cx));
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use crate::state::{
        EscOutcome, ImeBuffer, LauncherState, LauncherView, LifecycleTier, ShortcutFormState,
    };
    use dotools_protocol::{ActionSpec, ItemId, ItemKind, ItemTarget, SearchItem};
    use std::time::{Duration, Instant};

    #[gpui::test]
    fn gui_quit_releases_profile_and_ipc_before_the_event_loop_returns(
        cx: &mut gpui::TestAppContext,
    ) {
        use dotools_platform::{SingleInstanceLock, transport::LocalIpcListener};
        let profile = tempfile::tempdir().unwrap();
        let root = profile.path();
        let lock = SingleInstanceLock::try_acquire(root).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let listener = runtime
            .block_on(LocalIpcListener::bind_for_startup(root))
            .unwrap();
        let count = std::rc::Rc::new(std::cell::Cell::new(0));
        let done = count.clone();
        let finish = super::once_on_exit(move || {
            drop(listener);
            drop(lock);
            done.set(done.get() + 1);
        });
        cx.update(|cx| super::register_shutdown(cx, finish.clone()));
        assert!(
            SingleInstanceLock::try_acquire_or_running(root)
                .unwrap()
                .is_none()
        );
        cx.quit();
        assert_eq!(count.get(), 1);
        #[cfg(unix)]
        {
            assert!(!dotools_platform::ipc_socket_path(root).exists());
            assert!(
                std::fs::read(root.join("run/host.lock"))
                    .unwrap()
                    .is_empty()
            );
        }
        let _reopened = SingleInstanceLock::try_acquire(root).unwrap();
        finish();
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn startup_error_is_reported_before_quit() {
        let failure = std::cell::RefCell::new(None);
        let reported = std::cell::Cell::new(false);
        super::abort_startup(
            super::DomainError::new(super::ErrorCode::Internal, "simulated window failure"),
            &failure,
            |error| {
                assert!(error.to_string().contains("simulated window failure"));
                reported.set(true);
            },
            || {
                assert!(reported.get());
                assert!(failure.borrow().is_some());
            },
        );
    }

    #[tokio::test]
    async fn hotkey_forwarding_latency_sample() {
        use super::{GlobalHotKeyEvent, HotKeyState, ShellEvent, ShellEvents};

        let (hotkeys, hotkey_rx) = crossbeam_channel::unbounded();
        let mut bridge = ShellEvents::start(
            hotkey_rx,
            crossbeam_channel::never(),
            super::Arc::new(super::AtomicU32::new(7)),
            Default::default(),
            None,
        )
        .unwrap();
        // Time a single in-flight event through the real forwarding thread.
        // OS delivery and window rendering are outside this sample. Scheduler
        // jitter on shared CI runners should not determine test success.
        let mut samples = Vec::with_capacity(100);
        tokio::time::timeout(Duration::from_secs(5), async {
            for _ in 0..100 {
                let start = Instant::now();
                hotkeys
                    .send(GlobalHotKeyEvent {
                        id: 7,
                        state: HotKeyState::Pressed,
                    })
                    .unwrap();
                assert_eq!(bridge.events.recv().await, Some(ShellEvent::Toggle));
                samples.push(start.elapsed());
            }
        })
        .await
        .unwrap();
        samples.sort_unstable();
        eprintln!(
            "hotkey forwarding p50={:?} p95={:?} max={:?}",
            samples[49], samples[94], samples[99]
        );
    }

    #[tokio::test]
    async fn shell_events_filter_releases_and_forward_hotkey_and_tray_actions() {
        use super::{
            GlobalHotKeyEvent, HotKeyState, MenuEvent, ShellEvent, ShellEvents, TrayMenuIds,
        };
        let (hotkeys, hotkey_rx) = crossbeam_channel::unbounded();
        let (menus, menu_rx) = crossbeam_channel::unbounded();
        let ids = TrayMenuIds {
            open_id: "show".into(),
            settings_id: "settings".into(),
            quit_id: "quit".into(),
        };
        let selected = super::Arc::new(super::AtomicU32::new(7));
        let routes = super::tray::ItemRoutes::default();
        routes.write().unwrap().insert(11, 3);
        let mut bridge =
            ShellEvents::start(hotkey_rx, menu_rx, selected.clone(), routes, Some(ids)).unwrap();
        let deadline = Duration::from_secs(2);
        for (id, state) in [
            (7, HotKeyState::Released),
            (8, HotKeyState::Pressed),
            (7, HotKeyState::Pressed),
        ] {
            hotkeys.send(GlobalHotKeyEvent { id, state }).unwrap();
        }
        assert_eq!(
            tokio::time::timeout(deadline, bridge.events.recv())
                .await
                .unwrap(),
            Some(ShellEvent::Toggle)
        );
        selected.store(9, super::Ordering::Release);
        for state in [HotKeyState::Released, HotKeyState::Pressed] {
            hotkeys.send(GlobalHotKeyEvent { id: 11, state }).unwrap();
        }
        assert_eq!(
            tokio::time::timeout(deadline, bridge.events.recv())
                .await
                .unwrap(),
            Some(ShellEvent::ItemHotkey(11, 3))
        );
        for id in [7, 9] {
            hotkeys
                .send(GlobalHotKeyEvent {
                    id,
                    state: HotKeyState::Pressed,
                })
                .unwrap();
        }
        assert_eq!(
            tokio::time::timeout(deadline, bridge.events.recv())
                .await
                .unwrap(),
            Some(ShellEvent::Toggle)
        );
        menus
            .send(MenuEvent {
                id: "ignored".into(),
            })
            .unwrap();
        for (id, expected) in [
            ("show", ShellEvent::Open(None)),
            ("settings", ShellEvent::Open(Some(LauncherView::Settings))),
            ("quit", ShellEvent::Quit),
        ] {
            menus.send(MenuEvent { id: id.into() }).unwrap();
            assert_eq!(
                tokio::time::timeout(deadline, bridge.events.recv())
                    .await
                    .unwrap(),
                Some(expected)
            );
        }
        drop(bridge);
        assert!(
            hotkeys
                .send(GlobalHotKeyEvent {
                    id: 7,
                    state: HotKeyState::Pressed
                })
                .is_err()
        );
    }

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
            launch_preview: None,
            launch_manifest_digest: None,
            shortcut_label: None,
            source_hint: None,
            badge: None,
            stale: false,
        }
    }

    #[test]
    fn esc_clears_composition_before_hiding() {
        let mut st = LauncherState::default();
        st.set_results(vec![sample_item("1", "项目仓库")]);

        // Start Chinese pinyin IME composition ("xiangmu")
        st.ime
            .replace_and_mark_text_in_utf16_range(None, "xiangmu", None);
        assert!(st.ime.is_composing());

        // Esc cancels composition without clearing committed text or hiding window
        assert_eq!(st.handle_esc(), EscOutcome::Consumed);
        assert!(!st.ime.is_composing());

        // Commit Chinese characters
        st.ime.replace_text_in_utf16_range(Some(0..7), "项目");
        assert_eq!(st.ime.text(), "项目");
        assert_eq!(st.ime.text_length_utf16(), 2);
    }

    #[test]
    fn esc_dismisses_the_view_then_query_then_launcher() {
        let mut st = LauncherState::default();
        st.set_results(vec![sample_item("1", "Safari")]);
        st.ime.set_text("saf");
        st.view = LauncherView::Settings;
        st.ime.replace_and_mark_text_in_utf16_range(None, "a", None);

        // Layer 1: cancel IME composition
        assert_eq!(st.handle_esc(), EscOutcome::Consumed);
        assert!(!st.ime.is_composing());
        // Layer 2: return to Search root view
        assert_eq!(st.handle_esc(), EscOutcome::Consumed);
        assert_eq!(st.view, LauncherView::Search);
        // Layer 3: clear query text
        assert_eq!(st.handle_esc(), EscOutcome::Consumed);
        assert!(st.ime.text().is_empty());
        // Layer 4: hide launcher window
        assert_eq!(st.handle_esc(), EscOutcome::HideWindow);
    }

    #[test]
    fn selection_lock_prevents_async_batch_jump_and_long_hide_trims_cache() {
        let mut st = LauncherState::default();
        st.set_results(vec![sample_item("a", "Alpha"), sample_item("b", "Beta")]);
        st.move_selection(1);
        assert_eq!(st.selected_item().unwrap().id.0.as_str(), "b");

        // An index refresh prepends a new item "z"; selection lock keeps "b" highlighted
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
            name: "DoTools 开源仓库".into(),
            keyword: "dt".into(),
            url: "http://insecure.example.com".into(),
            active_field: 0,
        };
        assert!(form.build_manifest_json().is_err());

        form.url = "https://github.com/liangmang-ai/dotools".into();
        let json = form.build_manifest_json().unwrap();
        assert!(json.contains("\"dt\""));
        assert!(json.contains("https://github.com/liangmang-ai/dotools"));
    }

    #[test]
    fn ime_buffer_utf16_handles_multibyte_chinese_and_emoji_backspace() {
        let mut buf = ImeBuffer::default();
        buf.set_text("项目🚀");
        assert_eq!(buf.text_length_utf16(), 4); // 1 + 1 + 2 (surrogate pair)
        buf.backspace();
        assert_eq!(buf.text(), "项目");
        assert_eq!(buf.text_length_utf16(), 2);
    }
}
