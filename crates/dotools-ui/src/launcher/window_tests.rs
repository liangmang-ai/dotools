use super::{AppService, LauncherWindow};
use dotools_platform::{
    DiscoveredApp, NoopPlatformSearch, OsClipboardBackend, OsNotificationBackend, PlatformActions,
};
use dotools_protocol::DomainResult;
use dotools_storage::Storage;
use gpui::{Entity, TestAppContext, VisualTestContext, px, size};
use std::sync::{Arc, mpsc};
use std::time::Duration;

struct LaunchRecorder(mpsc::Sender<String>);

impl PlatformActions for LaunchRecorder {
    fn launch_app(&self, id: &str, _: &[String]) -> DomainResult<()> {
        self.0.send(id.to_owned()).unwrap();
        Ok(())
    }
    fn open_path(&self, _: &str) -> DomainResult<()> {
        panic!("unexpected path activation")
    }
    fn open_url(&self, _: &str) -> DomainResult<()> {
        panic!("unexpected URL activation")
    }
    fn is_window_running(&self, _: &str) -> DomainResult<bool> {
        Ok(false)
    }
}

struct Fixture {
    launches: mpsc::Receiver<String>,
    runtime: tokio::runtime::Runtime,
    _profile: tempfile::TempDir,
}
impl gpui::Global for Fixture {}

pub(super) fn setup(cx: &mut TestAppContext) -> (Entity<LauncherWindow>, &mut VisualTestContext) {
    let profile = tempfile::tempdir().unwrap();
    // Keep all GPUI task wakeups on the deterministic scheduler's thread.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (tx, launches) = mpsc::channel();
    let service = AppService::with_backends(
        Storage::open(profile.path()).unwrap(),
        false,
        Arc::new(LaunchRecorder(tx)),
        Arc::new(NoopPlatformSearch),
        Arc::new(OsNotificationBackend),
        Arc::new(OsClipboardBackend),
    )
    .unwrap();
    let handle = runtime.handle().clone();
    cx.set_global(Fixture {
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
fn keyboard_navigation_activates_the_selected_result_and_edits_the_query(cx: &mut TestAppContext) {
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
    launcher.read_with(cx, |view, _| assert!(view.state.actions_panel_open));
    cx.simulate_keystrokes("escape enter");
    cx.read(|app| {
        app.global::<Fixture>()
            .runtime
            .block_on(tokio::task::yield_now())
    });
    cx.run_until_parked();
    launcher.read_with(cx, |view, cx| {
        assert_eq!(view.search_input.read(cx).text(), "note");
        let launches = &cx.global::<Fixture>().launches;
        assert_eq!(
            launches.recv_timeout(Duration::from_secs(3)).unwrap(),
            selected
        );
    });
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
