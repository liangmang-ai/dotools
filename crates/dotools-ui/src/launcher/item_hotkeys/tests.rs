use super::*;
use crate::launcher::{
    home_tests::click,
    window_tests::{Fixture, settle_query, setup, wait_for},
};
use crate::tray::{DEFAULT_HOTKEY, HostShellHandles, HotkeyRegistrar};
use dotools_platform::DiscoveredApp;
use dotools_protocol::{ActionSpec, ItemTarget};
use global_hotkey::hotkey::HotKey;
use gpui::{TestAppContext, VisualTestContext};
use std::cell::RefCell;

#[derive(Default)]
struct Keys(RefCell<HashSet<HotKey>>);
impl HotkeyRegistrar for Keys {
    fn register(&self, key: HotKey) -> bool {
        key != "Ctrl+Alt+X".parse::<HotKey>().unwrap() && self.0.borrow_mut().insert(key)
    }
    fn unregister(&self, key: HotKey) -> bool {
        self.0.borrow_mut().remove(&key)
    }
}

fn shell() -> HostShellHandles {
    HostShellHandles::with_registrar(Some(Box::new(Keys::default())), DEFAULT_HOTKEY)
}
fn app() -> DiscoveredApp {
    DiscoveredApp {
        app_id: "photos".into(),
        name: "Photos".into(),
        localized_name: None,
        path: "/Applications/Photos.app".into(),
        icon: None,
    }
}
fn route(cx: &VisualTestContext, key: &str) -> (u32, u64) {
    let id = key.parse::<HotKey>().unwrap().id();
    let routes = cx.read(|app| app.global::<ShellGlobal>().0.item_routes());
    let generation = routes.read().unwrap()[&id];
    (id, generation)
}

#[gpui::test]
fn item_hotkey_registration_conflicts_replacement_undo_and_restart(cx: &mut TestAppContext) {
    cx.set_global(ShellGlobal(shell()));
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |v, _| v.service.clone());
    service.index_discovered_apps(&[app()]).unwrap();
    click(cx, "tab-settings");
    click(cx, "manage-item-hotkeys");
    assert!(cx.debug_bounds("item-key-find").is_some());
    cx.simulate_input("Photos");
    settle_query(cx);
    assert!(cx.debug_bounds("item-key-select-0").is_some());
    cx.simulate_keystrokes("enter");
    assert!(cx.debug_bounds("item-key-input").is_some());
    cx.simulate_keystrokes("ctrl-shift-k enter");
    let (id, generation) = route(cx, "Ctrl+Shift+K");
    let saved = service.item_hotkeys_ui().unwrap();
    assert_eq!(saved[0].key, "Ctrl+Shift+K");
    let mut restarted = shell();
    restarted.restore_item_hotkeys(saved.clone());
    assert!(restarted.item_registered(&saved[0]));
    assert!(restarted.change_hotkey("Ctrl+Shift+K", |_| true).is_err());
    let mut failed = saved[0].clone();
    failed.key = "Ctrl+Alt+Q".into();
    assert!(
        restarted
            .change_item_hotkey(failed, false, |_| false)
            .is_err()
    );
    assert!(restarted.item_registered(&saved[0]));
    view.update(cx, |v, cx| v.dispatch_item_hotkey(id, generation, cx));
    wait_for(&view, cx, |v| v.activating.is_empty());
    cx.read(|app| {
        assert_eq!(
            app.global::<Fixture>().launches.try_recv().unwrap(),
            "/Applications/Photos.app"
        )
    });

    click(cx, "item-key-edit-0");
    cx.simulate_keystrokes("ctrl-alt-x enter");
    view.read_with(cx, |v, _| {
        assert_eq!(
            v.state.status_message.as_deref(),
            Some(msg::other_app_key())
        )
    });
    assert_eq!(service.item_hotkeys_ui().unwrap(), saved);
    click(cx, "item-key-alternative");
    click(cx, "item-key-save");
    assert_ne!(service.item_hotkeys_ui().unwrap(), saved);
    click(cx, "item-key-undo");
    assert_eq!(service.item_hotkeys_ui().unwrap(), saved);
    view.update(cx, |v, cx| v.dispatch_item_hotkey(id, generation, cx));
    assert_ne!(route(cx, "Ctrl+Shift+K").1, generation);
    view.read_with(cx, |v, _| assert!(v.activating.is_empty()));
    click(cx, "item-key-remove-0");
    assert!(service.item_hotkeys_ui().unwrap().is_empty());
    click(cx, "item-key-undo");
    assert_eq!(service.item_hotkeys_ui().unwrap(), saved);
    let (id, generation) = route(cx, "Ctrl+Shift+K");
    service.index_discovered_apps(&[]).unwrap();
    view.update(cx, |v, cx| v.dispatch_item_hotkey(id, generation, cx));
    wait_for(&view, cx, |v| v.activating.is_empty());
    view.read_with(cx, |v, _| {
        assert_eq!(
            v.state.status_message.as_deref(),
            Some(msg::item_key_stale())
        )
    });
    cx.read(|app| assert!(app.global::<Fixture>().launches.try_recv().is_err()));
    view.update(cx, |v, cx| v.on_window_hidden(cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("hotkey-input").is_some());
}

#[gpui::test]
async fn item_hotkey_cannot_silently_retarget_after_a_shortcut_edit(cx: &mut TestAppContext) {
    cx.set_global(ShellGlobal(shell()));
    let (view, cx) = setup(cx);
    let service = view.read_with(cx, |v, _| v.service.clone());
    service.index_discovered_apps(&[app()]).unwrap();
    let mut photos = service.search_local("Photos", 1).unwrap().remove(0);
    let mut key = ItemHotkey::for_item(&photos).unwrap();
    key.key = "Ctrl+Shift+J".into();
    view.update(cx, |v, cx| v.save_item_key(key, false, cx));
    photos.kind = ItemKind::File;
    photos.target = ItemTarget::File {
        path: "/folder/file.txt".into(),
    };
    assert!(ItemHotkey::for_item(&photos).is_none());
    photos.kind = ItemKind::Application;
    assert!(ItemHotkey::for_item(&photos).is_none());
    let record = service
        .create_local_shortcut_ui(include_str!(
            "../../../../../examples/plugins/dotools-repo/plugin.json"
        ))
        .unwrap();
    let item = service.search_local("dt", 1).unwrap().remove(0);
    view.update(cx, |v, cx| v.begin_item_hotkey(&item, cx));
    let (id, generation) = route(cx, "Ctrl+Shift+J");
    view.update(cx, |v, cx| v.dispatch_item_hotkey(id, generation, cx));
    cx.simulate_keystrokes("enter");
    view.read_with(cx, |v, _| {
        assert!(v.state.status_message.as_ref().unwrap().contains("Photos"))
    });
    cx.read(|app| assert!(app.global::<Fixture>().launches.try_recv().is_err()));
    cx.simulate_keystrokes("alt-space enter");
    view.read_with(cx, |v, _| {
        assert!(v.state.status_message.as_ref().unwrap().contains("DoTools"))
    });
    click(cx, "item-key-alternative");
    click(cx, "item-key-save");
    let saved = service.item_hotkeys_ui().unwrap();
    let shortcut = &saved[1];
    assert!(service.resolve_item_hotkey_ui(shortcut).is_ok());
    let mut manifest = service.current_manifest_ui(&record).unwrap();
    manifest.action = Some(ActionSpec::OpenUrl {
        url: "https://example.org/updated".into(),
    });
    service
        .manage_shortcut_ui(
            &record,
            dotools_core::ShortcutChange::Edit(Box::new(manifest)),
        )
        .unwrap();
    assert!(service.resolve_item_hotkey_ui(shortcut).is_err());
    // An edit can also land between catalog resolution and the worker snapshot.
    assert_eq!(
        service
            .activate_ui_item(&item, "", false)
            .await
            .unwrap_err()
            .code,
        ErrorCode::RevisionConflict
    );
    let (id, generation) = route(cx, &shortcut.key);
    view.update(cx, |v, cx| v.dispatch_item_hotkey(id, generation, cx));
    wait_for(&view, cx, |v| v.activating.is_empty());
    view.read_with(cx, |v, _| {
        assert_eq!(
            v.state.status_message.as_deref(),
            Some(msg::item_key_stale())
        )
    });
    let updated = service.plugin_record_ui(&record.id).unwrap();
    let current = service.search_local("dt", 1).unwrap().remove(0);
    let rebound = ItemHotkey::for_item(&current).unwrap();
    service
        .manage_shortcut_ui(&updated, dotools_core::ShortcutChange::Toggle(false))
        .unwrap();
    assert!(service.resolve_item_hotkey_ui(&rebound).is_err());
}
