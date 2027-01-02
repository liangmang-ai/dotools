use global_hotkey::{
    GlobalHotKeyManager,
    hotkey::{HotKey, Modifiers},
};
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
    pub approvals_id: String,
    pub mcp_id: String,
    pub diagnostics_id: String,
    pub quit_id: String,
}

pub(crate) const HOTKEY_SETTING: &str = "launcher.hotkey";
pub(crate) const DEFAULT_HOTKEY: &str = "Alt+Space";

pub(crate) trait HotkeyRegistrar {
    fn register(&self, key: HotKey) -> bool;
    fn unregister(&self, key: HotKey) -> bool;
}

impl HotkeyRegistrar for GlobalHotKeyManager {
    fn register(&self, key: HotKey) -> bool {
        GlobalHotKeyManager::register(self, key).is_ok()
    }

    fn unregister(&self, key: HotKey) -> bool {
        GlobalHotKeyManager::unregister(self, key).is_ok()
    }
}

fn parse_key(input: &str) -> Result<HotKey, &'static str> {
    let key = input
        .trim()
        .parse::<HotKey>()
        .map_err(|_| "格式无效，请输入如 Ctrl+Shift+K 的组合键")?;
    if !key
        .mods
        .intersects(Modifiers::ALT | Modifiers::CONTROL | Modifiers::META)
    {
        return Err("请包含 Ctrl、Alt 或 Cmd 等修饰键");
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

/// Only the registered ID is shared with the event thread. Native handles remain on the UI thread.
pub struct HostShellHandles {
    registrar: Option<Box<dyn HotkeyRegistrar>>,
    active: Option<HotKey>,
    pub(crate) toggle_hotkey_id: Arc<AtomicU32>,
    pub _tray_icon: Option<TrayIcon>,
    pub menu_ids: Option<TrayMenuIds>,
    approval_item: Option<MenuItem>,
    open_item: Option<MenuItem>,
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
        if let Some((icon, ids, approvals, open)) = build_tray_icon(&shell.open_label()) {
            shell._tray_icon = Some(icon);
            shell.menu_ids = Some(ids);
            shell.approval_item = Some(approvals);
            shell.open_item = Some(open);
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
            tracing::warn!("launcher hotkey unavailable; choose a replacement in Diagnostics");
        }
        Self {
            registrar,
            active,
            toggle_hotkey_id: Arc::new(AtomicU32::new(active.map_or(0, |k| k.id()))),
            _tray_icon: None,
            menu_ids: None,
            approval_item: None,
            open_item: None,
        }
    }

    pub(crate) fn active_name(&self) -> Option<String> {
        self.active.map(key_name)
    }

    pub(crate) fn open_label(&self) -> String {
        match self.active_name() {
            Some(name) => format!("打开 DoTools ({name})"),
            None => "打开 DoTools（热键未注册）".into(),
        }
    }

    fn publish(&mut self, active: Option<HotKey>) {
        self.active = active;
        self.toggle_hotkey_id
            .store(active.map_or(0, |k| k.id()), Ordering::Release);
        if let Some(item) = &self.open_item {
            item.set_text(self.open_label());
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
            .ok_or("系统热键服务不可用，请通过托盘打开")?;
        if self.active == Some(key) {
            return Ok(key_name(key));
        }
        if !mgr.register(key) {
            return Err("热键被占用或不可用，请换一个组合键");
        }
        if let Some(old) = self.active
            && !mgr.unregister(old)
        {
            mgr.unregister(key);
            return Err("原热键释放失败，请重试");
        }
        if !save(&key.to_string()) {
            mgr.unregister(key);
            let restored = self.active.filter(|old| mgr.register(*old));
            self.publish(restored);
            return Err("热键设置保存失败，请重试");
        }
        self.publish(Some(key));
        Ok(key_name(key))
    }

    pub(crate) fn update_approval_count(&self, count: usize) {
        let text = if count == 0 {
            "待审批列表".to_owned()
        } else {
            format!("待审批列表 ({count})")
        };
        if let Some(item) = &self.approval_item {
            item.set_text(&text);
        }
        if let Some(icon) = &self._tray_icon {
            let tooltip = if count == 0 {
                "DoTools".to_owned()
            } else {
                format!("DoTools · {count} 项待审批")
            };
            if let Err(error) = icon.set_tooltip(Some(tooltip)) {
                tracing::debug!("cannot update approval tooltip: {error}");
            }
        }
    }
}

fn build_tray_icon(open_label: &str) -> Option<(TrayIcon, TrayMenuIds, MenuItem, MenuItem)> {
    let menu = Menu::new();
    let open = MenuItem::new(open_label, true, None);
    let approvals = MenuItem::new("待审批列表", true, None);
    let mcp = MenuItem::new("MCP 配置与权限", true, None);
    let diagnostics = MenuItem::new("诊断与状态", true, None);
    let quit = MenuItem::new("退出 DoTools", true, None);
    let sep = PredefinedMenuItem::separator();

    if menu
        .append_items(&[&open, &approvals, &mcp, &diagnostics, &sep, &quit])
        .is_err()
    {
        return None;
    }

    let ids = TrayMenuIds {
        open_id: open.id().0.clone(),
        approvals_id: approvals.id().0.clone(),
        mcp_id: mcp.id().0.clone(),
        diagnostics_id: diagnostics.id().0.clone(),
        quit_id: quit.id().0.clone(),
    };

    let Ok(icon) = make_dotools_icon_rgba() else {
        return None;
    };

    match TrayIconBuilder::new()
        .with_tooltip("DoTools — Local AI Launcher")
        .with_icon(icon)
        .with_menu(Box::new(menu))
        .build()
    {
        Ok(tray) => Some((tray, ids, approvals, open)),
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
