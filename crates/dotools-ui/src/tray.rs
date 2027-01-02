use global_hotkey::{
    GlobalHotKeyManager,
    hotkey::{HotKey, Modifiers},
};
mod item_keys;
pub(crate) use item_keys::ItemRoutes;
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuItem, PredefinedMenuItem},
};

/// Identifiers for tray menu actions.
#[derive(Debug, Clone)]
pub struct TrayMenuIds {
    pub open_id: String,
    pub settings_id: String,
    pub quit_id: String,
}

pub(crate) const DEFAULT_HOTKEY: &str = "Alt+Space";

pub(crate) trait HotkeyRegistrar {
    fn register(&self, key: HotKey) -> bool;
    fn try_register(&self, key: HotKey) -> Result<(), &'static str> {
        self.register(key)
            .then_some(())
            .ok_or_else(crate::messages::conflict_key)
    }
    fn unregister(&self, key: HotKey) -> bool;
}

impl HotkeyRegistrar for GlobalHotKeyManager {
    fn register(&self, key: HotKey) -> bool {
        GlobalHotKeyManager::register(self, key).is_ok()
    }

    fn try_register(&self, key: HotKey) -> Result<(), &'static str> {
        GlobalHotKeyManager::register(self, key).map_err(|err| match err {
            global_hotkey::Error::AlreadyRegistered(_) => crate::messages::conflict_key(),
            _ => crate::messages::registration_failed(),
        })
    }

    fn unregister(&self, key: HotKey) -> bool {
        GlobalHotKeyManager::unregister(self, key).is_ok()
    }
}

fn parse_key(input: &str) -> Result<HotKey, &'static str> {
    let key = input
        .trim()
        .parse::<HotKey>()
        .map_err(|_| crate::messages::invalid_key())?;
    if !key
        .mods
        .intersects(Modifiers::ALT | Modifiers::CONTROL | Modifiers::META)
    {
        return Err(crate::messages::missing_modifier());
    }
    #[cfg(windows)]
    {
        use global_hotkey::hotkey::Code;
        let reserved = match key.key {
            Code::Delete => key.mods.contains(Modifiers::CONTROL | Modifiers::ALT),
            Code::Tab | Code::Escape => key.mods.contains(Modifiers::ALT),
            Code::KeyL => key.mods == Modifiers::META,
            Code::F12 => true,
            _ => false,
        };
        if reserved {
            return Err(crate::messages::reserved_key());
        }
    }
    Ok(key)
}

fn key_name(key: HotKey) -> String {
    let mut parts = Vec::new();
    for (modifier, name) in [
        (Modifiers::CONTROL, "Ctrl"),
        (Modifiers::ALT, "Alt"),
        (Modifiers::SHIFT, "Shift"),
        (
            Modifiers::META,
            if cfg!(target_os = "macos") {
                "Cmd"
            } else {
                "Super"
            },
        ),
    ] {
        if key.mods.contains(modifier) {
            parts.push(name);
        }
    }
    let code = key.key.to_string();
    parts.push(
        code.strip_prefix("Key")
            .filter(|letter| letter.len() == 1)
            .unwrap_or(&code),
    );
    parts.join("+")
}

/// Only registered IDs and route generations cross threads. Native handles stay on the UI thread.
pub struct HostShellHandles {
    registrar: Option<Box<dyn HotkeyRegistrar>>,
    active: Option<HotKey>,
    item_keys: item_keys::ItemKeys,
    pub(crate) toggle_hotkey_id: Arc<AtomicU32>,
    pub _tray_icon: Option<TrayIcon>,
    pub menu_ids: Option<TrayMenuIds>,
    items: Option<[MenuItem; 3]>,
}

impl HostShellHandles {
    pub fn initialize(configured: &str) -> Self {
        let mgr = GlobalHotKeyManager::new()
            .map_err(|e| tracing::warn!("hotkey manager unavailable: {e}"))
            .ok();
        let mut shell = Self::with_registrar(
            mgr.map(|m| Box::new(m) as Box<dyn HotkeyRegistrar>),
            configured,
        );
        if let Some((icon, ids, open)) = build_tray_icon(&shell.open_label()) {
            shell._tray_icon = Some(icon);
            shell.menu_ids = Some(ids);
            shell.items = Some(open);
        }
        shell
    }

    pub(crate) fn with_registrar(
        registrar: Option<Box<dyn HotkeyRegistrar>>,
        configured: &str,
    ) -> Self {
        let active = parse_key(configured)
            .ok()
            .filter(|key| registrar.as_ref().is_some_and(|mgr| mgr.register(*key)));
        if active.is_none() {
            tracing::warn!("launcher hotkey unavailable; choose a replacement in Settings");
        }
        Self {
            registrar,
            active,
            item_keys: Default::default(),
            toggle_hotkey_id: Arc::new(AtomicU32::new(active.map_or(0, |k| k.id()))),
            _tray_icon: None,
            menu_ids: None,
            items: None,
        }
    }

    pub(crate) fn active_name(&self) -> Option<String> {
        self.active.map(key_name)
    }

    pub(crate) fn open_label(&self) -> String {
        match self.active_name() {
            Some(name) => crate::messages::open(name),
            None => crate::messages::open_no_key().into(),
        }
    }

    fn publish(&mut self, active: Option<HotKey>) {
        self.active = active;
        self.toggle_hotkey_id
            .store(active.map_or(0, |k| k.id()), Ordering::Release);
        self.refresh_labels();
    }

    pub(crate) fn refresh_labels(&self) {
        if let Some([open, settings, quit]) = &self.items {
            open.set_text(self.open_label());
            settings.set_text(crate::messages::settings());
            quit.set_text(crate::messages::quit());
        }
        if let Some(tray) = &self._tray_icon {
            let _ = tray.set_tooltip(Some(crate::messages::tray_name()));
        }
    }

    /// Reserve the replacement first so a conflict cannot remove the current shortcut.
    pub(crate) fn change_hotkey(
        &mut self,
        input: &str,
        save: impl FnOnce(&str) -> bool,
    ) -> Result<String, &'static str> {
        let key = parse_key(input)?;
        let mgr = self
            .registrar
            .as_ref()
            .ok_or(crate::messages::no_registrar())?;
        if self.active == Some(key) {
            return Ok(key_name(key));
        }
        if self.item_key_owner(input).is_some() {
            return Err(crate::messages::conflict_key());
        }
        mgr.try_register(key)?;
        if let Some(old) = self.active
            && !mgr.unregister(old)
        {
            mgr.unregister(key);
            return Err(crate::messages::release_key());
        }
        if !save(&key.to_string()) {
            mgr.unregister(key);
            let restored = self.active.filter(|old| mgr.register(*old));
            self.publish(restored);
            return Err(crate::messages::save_key_error());
        }
        self.publish(Some(key));
        Ok(key_name(key))
    }
}

fn build_tray_icon(open_label: &str) -> Option<(TrayIcon, TrayMenuIds, [MenuItem; 3])> {
    let menu = Menu::new();
    let open = MenuItem::new(open_label, true, None);
    let settings = MenuItem::new(crate::messages::settings(), true, None);
    let quit = MenuItem::new(crate::messages::quit(), true, None);
    let sep = PredefinedMenuItem::separator();

    if menu.append_items(&[&open, &settings, &sep, &quit]).is_err() {
        return None;
    }

    let ids = TrayMenuIds {
        open_id: open.id().0.clone(),
        settings_id: settings.id().0.clone(),
        quit_id: quit.id().0.clone(),
    };

    let Ok(icon) = make_dotools_icon_rgba() else {
        return None;
    };

    match TrayIconBuilder::new()
        .with_tooltip(crate::messages::tray_name())
        .with_icon(icon)
        .with_menu(Box::new(menu))
        .build()
    {
        Ok(tray) => Some((tray, ids, [open, settings, quit])),
        Err(e) => {
            tracing::warn!("system tray icon unavailable: {e}");
            None
        }
    }
}

/// Generates a crisp 16x16 RGBA rounded-square icon for the system tray without external assets.
fn make_dotools_icon_rgba() -> Result<Icon, tray_icon::BadIcon> {
    const W: u32 = 16;
    const H: u32 = 16;
    let mut rgba = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        for x in 0..W {
            let corner = !(2..W - 2).contains(&x) && !(2..H - 2).contains(&y);
            let inner_bolt = (5..=10).contains(&x) && (4..=11).contains(&y) && (x + y) % 3 == 0;
            if corner {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            } else if inner_bolt {
                rgba.extend_from_slice(&[255, 255, 255, 255]);
            } else {
                rgba.extend_from_slice(&[79, 140, 255, 255]);
            }
        }
    }
    Icon::from_rgba(rgba, W, H)
}

#[cfg(all(test, windows))]
#[test]
fn reserved_shortcuts_do_not_replace_a_working_binding() {
    struct Working;
    impl HotkeyRegistrar for Working {
        fn register(&self, _: HotKey) -> bool {
            true
        }
        fn unregister(&self, _: HotKey) -> bool {
            true
        }
    }
    let mut shell = HostShellHandles::with_registrar(Some(Box::new(Working)), DEFAULT_HOTKEY);
    for key in ["Ctrl+Alt+Delete", "Alt+Tab", "Ctrl+F12", "Super+L"] {
        assert_eq!(
            shell.change_hotkey(key, |_| panic!("not expected")),
            Err(crate::messages::reserved_key()),
            "{key}"
        );
        assert_eq!(shell.active_name().unwrap(), DEFAULT_HOTKEY);
    }
}
