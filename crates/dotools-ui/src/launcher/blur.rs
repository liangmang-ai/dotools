//! App/desktop changes can bypass GPUI's window key-status callback.
//! Deliver native notifications asynchronously to avoid re-entering GPUI
//! from a synchronous AppKit notification or a nested Windows message.
use super::{Context, LauncherWindow, Window};
use tokio::sync::watch;

pub(super) struct NativeBlur {
    pending: watch::Sender<bool>,
    _task: gpui::Task<()>,
    #[cfg(target_os = "macos")]
    _observers: Option<[macos::Observer; 3]>,
}

impl NativeBlur {
    pub(super) fn new(window: &Window, cx: &Context<LauncherWindow>) -> Self {
        let (pending, mut events) = watch::channel(false);
        #[cfg(windows)]
        windows::install(window, pending.clone());
        #[cfg(target_os = "macos")]
        let observers = macos::install(window, pending.clone());

        let task_sender = pending.clone();
        let task = cx.spawn_in(window, async move |view, cx| {
            while events.changed().await.is_ok() {
                // Mark this version seen before atomically consuming the latched
                // flag so a concurrent notification still wakes the next loop turn
                // and `is_pending()` clears once this blur has been handled.
                let _ = events.borrow_and_update();
                let mut hide = false;
                task_sender.send_if_modified(|latched| {
                    hide = std::mem::replace(latched, false);
                    false
                });
                if hide
                    && view
                        .update_in(cx, |view, window, cx| view.auto_hide(window, cx))
                        .is_err()
                {
                    break;
                }
            }
        });
        Self {
            pending,
            _task: task,
            #[cfg(target_os = "macos")]
            _observers: observers,
        }
    }

    /// A queued blur for the previous activation must not close a fresh launch.
    pub(super) fn reset(&self) {
        self.pending.send_replace(false);
    }

    /// Reports whether an asynchronous native blur or Space-switch hide is already queued.
    pub(super) fn is_pending(&self) -> bool {
        *self.pending.borrow()
    }

    #[cfg(test)]
    pub(super) fn trigger_for_test(&self) {
        self.pending.send_replace(true);
    }
}

#[cfg(all(test, debug_assertions))]
#[gpui::test]
fn native_blur_hides_an_active_panel_once_and_ignores_old_notifications(
    cx: &mut gpui::TestAppContext,
) {
    let (launcher, cx) = super::window_tests::setup(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert!(cx.update(|window, _| window.is_window_active()));
    let pending = launcher.read_with(cx, |view, _| view.native_blur.pending.clone());
    // The user can switch Spaces without a GPUI window-deactivated event.
    pending.send_replace(true);
    cx.run_until_parked();
    assert!(!launcher.read_with(cx, |view, _| view.is_visible()));
    let epoch = launcher.read_with(cx, |view, _| view.activation_epoch);
    pending.send_replace(true);
    cx.run_until_parked();
    assert_eq!(
        launcher.read_with(cx, |view, _| view.activation_epoch),
        epoch
    );

    cx.update(|window, cx| {
        pending.send_replace(true);
        launcher.update(cx, |view, cx| view.on_window_shown(window, cx));
    });
    cx.run_until_parked();
    assert!(launcher.read_with(cx, |view, _| view.is_visible()));
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{Window, watch::Sender};
    use block2::RcBlock;
    use objc2::{
        rc::Retained,
        runtime::{AnyObject, NSObjectProtocol, ProtocolObject},
    };
    use objc2_app_kit::{
        NSApplicationDidResignActiveNotification, NSView, NSWindowCollectionBehavior as Behavior,
        NSWindowDidResignKeyNotification, NSWorkspace, NSWorkspaceActiveSpaceDidChangeNotification,
    };
    use objc2_foundation::{NSNotification, NSNotificationCenter, NSNotificationName};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ptr::NonNull;

    pub(super) struct Observer {
        center: Retained<NSNotificationCenter>,
        token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    }

    impl Observer {
        fn new(
            center: Retained<NSNotificationCenter>,
            name: &NSNotificationName,
            object: Option<&AnyObject>,
            pending: Sender<bool>,
        ) -> Self {
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                pending.send_replace(true);
            });
            // SAFETY: the optional filter is the observed window, no queue
            // is supplied and the copied block only owns a thread-safe sender.
            let token = unsafe {
                center.addObserverForName_object_queue_usingBlock(Some(name), object, None, &block)
            };
            Self { center, token }
        }
    }

    impl Drop for Observer {
        fn drop(&mut self) {
            // SAFETY: the retained registration token belongs to this center.
            unsafe { self.center.removeObserver(self.token.as_ref()) };
        }
    }

    fn observe(
        app: Retained<NSNotificationCenter>,
        workspace: Retained<NSNotificationCenter>,
        panel: &AnyObject,
        pending: Sender<bool>,
    ) -> [Observer; 3] {
        // SAFETY: these notification names are immutable AppKit constants.
        let (resign, resign_key, space) = unsafe {
            (
                NSApplicationDidResignActiveNotification,
                NSWindowDidResignKeyNotification,
                NSWorkspaceActiveSpaceDidChangeNotification,
            )
        };
        [
            Observer::new(app.clone(), resign, None, pending.clone()),
            // A nonactivating panel can lose key status without NSApp ever
            // being active. Ignore IME candidate windows and other panels.
            Observer::new(app, resign_key, Some(panel), pending.clone()),
            Observer::new(workspace, space, None, pending),
        ]
    }

    fn panel_behavior() -> Behavior {
        Behavior::CanJoinAllSpaces | Behavior::FullScreenAuxiliary | Behavior::Transient
    }

    pub(super) fn install(window: &Window, pending: Sender<bool>) -> Option<[Observer; 3]> {
        let RawWindowHandle::AppKit(app) = HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        // SAFETY: GPUI lends this live content view on the AppKit main thread.
        let view = unsafe { app.ns_view.cast::<NSView>().as_ref() };
        let panel = view.window()?;
        panel.setHidesOnDeactivate(true);
        panel.setCollectionBehavior(panel_behavior());
        Some(observe(
            NSNotificationCenter::defaultCenter(),
            NSWorkspace::sharedWorkspace().notificationCenter(),
            &panel,
            pending,
        ))
    }

    #[test]
    fn popup_can_appear_on_the_current_space_without_moving_spaces() {
        let behavior = panel_behavior();
        assert!(behavior.contains(
            Behavior::CanJoinAllSpaces | Behavior::FullScreenAuxiliary | Behavior::Transient
        ));
        assert!(!behavior.contains(Behavior::MoveToActiveSpace));
    }

    #[test]
    fn app_and_space_notifications_use_separate_centers_and_unregister_on_drop() {
        let app = NSNotificationCenter::new();
        let workspace = NSNotificationCenter::new();
        let panel = NSNotificationCenter::new();
        let (pending, mut events) = super::watch::channel(false);
        let observers = observe(app.clone(), workspace.clone(), &panel, pending.clone());
        // SAFETY: these private centers have no observers other than the
        // registration above, which ignores the notification's object.
        unsafe {
            // Private notification centers let us check object identity
            // without opening any real windows in the macOS test process.
            app.postNotificationName_object(NSWindowDidResignKeyNotification, Some(&workspace));
            assert!(!events.has_changed().unwrap());
            app.postNotificationName_object(NSWindowDidResignKeyNotification, Some(&panel));
            assert!(*events.borrow_and_update());
            pending.send_replace(false);
            assert!(!*events.borrow_and_update());
            app.postNotificationName_object(NSWorkspaceActiveSpaceDidChangeNotification, None);
            assert!(!events.has_changed().unwrap());
            workspace
                .postNotificationName_object(NSWorkspaceActiveSpaceDidChangeNotification, None);
            assert!(*events.borrow_and_update());
            pending.send_replace(false);
            app.postNotificationName_object(NSApplicationDidResignActiveNotification, None);
            assert!(*events.borrow_and_update());
            drop(observers);
            app.postNotificationName_object(NSWindowDidResignKeyNotification, Some(&panel));
            app.postNotificationName_object(NSApplicationDidResignActiveNotification, None);
            workspace
                .postNotificationName_object(NSWorkspaceActiveSpaceDidChangeNotification, None);
            assert!(!events.has_changed().unwrap());
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::{Window, watch::Sender};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{WM_ACTIVATEAPP, WM_NCDESTROY},
        },
    };

    pub(super) fn install(window: &Window, pending: Sender<bool>) {
        if let Ok(handle) = HasWindowHandle::window_handle(window)
            && let RawWindowHandle::Win32(win) = handle.as_raw()
        {
            // SAFETY: GPUI lends the live HWND on the window's owning thread.
            unsafe { observe(win.hwnd.get() as HWND, pending) };
        }
    }

    unsafe fn observe(hwnd: HWND, pending: Sender<bool>) {
        let data = Box::into_raw(Box::new(pending));
        // SAFETY: the calling thread owns hwnd. The subclass owns this box
        // until WM_NCDESTROY; use its address as a unique registration ID.
        unsafe {
            if SetWindowSubclass(hwnd, Some(callback), data as usize, data as usize) == 0 {
                drop(Box::from_raw(data));
                tracing::warn!("failed to observe launcher WM_ACTIVATEAPP");
            }
        }
    }

    unsafe extern "system" fn callback(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        data: usize,
    ) -> LRESULT {
        let pending = data as *mut Sender<bool>;
        // SAFETY: observe installs the callback with a live boxed sender.
        // Only the final destruction message removes and frees it. Forward
        // every message, including deactivation, to the original window proc.
        unsafe {
            if msg == WM_ACTIVATEAPP && wparam == 0 {
                (*pending).send_replace(true);
            } else if msg == WM_NCDESTROY {
                RemoveWindowSubclass(hwnd, Some(callback), id);
                drop(Box::from_raw(pending));
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
    }

    #[test]
    fn native_subclass_forwards_only_app_deactivation_and_releases_sender() {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, SendMessageW,
        };

        let (pending, mut events) = super::watch::channel(false);
        // SAFETY: create and destroy a private message-only window on this
        // thread. No activation changes or messages reach other applications.
        unsafe {
            let hwnd = CreateWindowExW(
                0,
                windows_sys::core::w!("STATIC"),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!hwnd.is_null());
            observe(hwnd, pending);
            SendMessageW(hwnd, WM_ACTIVATEAPP, 1, 0);
            assert!(!events.has_changed().unwrap());
            SendMessageW(hwnd, WM_ACTIVATEAPP, 0, 0);
            assert!(*events.borrow_and_update());
            assert_ne!(DestroyWindow(hwnd), 0);
            assert!(events.has_changed().is_err());
        }
    }
}
