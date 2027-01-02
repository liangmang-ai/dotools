use global_hotkey::{
    GlobalHotKeyManager,
    hotkey::{Code, HotKey, Modifiers},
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

/// Holds live OS global hotkey manager and tray icon handles for the lifetime of the GUI host.
pub struct HostShellHandles {
    pub _hotkey_manager: Option<GlobalHotKeyManager>,
    pub toggle_hotkey_id: Option<u32>,
    pub hotkey_registered: bool,
    pub _tray_icon: Option<TrayIcon>,
    pub menu_ids: Option<TrayMenuIds>,
    approval_item: Option<MenuItem>,
}

impl HostShellHandles {
    /// Registers default global hotkey (`Alt+Space`) and creates the system tray menu.
    /// Conflicts or unavailable display environments degrade gracefully rather than crashing (PRD §4.3).
    pub fn initialize() -> Self {
        let (hotkey_manager, toggle_hotkey_id, hotkey_registered) = match GlobalHotKeyManager::new()
        {
            Ok(mgr) => {
                let hotkey = HotKey::new(Some(Modifiers::ALT), Code::Space);
                let id = hotkey.id();
                match mgr.register(hotkey) {
                    Ok(()) => (Some(mgr), Some(id), true),
                    Err(e) => {
                        tracing::warn!("global hotkey Alt+Space registration conflict: {e}");
                        (Some(mgr), None, false)
                    }
                }
            }
            Err(e) => {
                tracing::warn!("global hotkey manager unavailable: {e}");
                (None, None, false)
            }
        };

        let (tray_icon, menu_ids, approval_item) = match build_tray_icon() {
            Some((icon, ids, item)) => (Some(icon), Some(ids), Some(item)),
            None => (None, None, None),
        };
        Self {
            _hotkey_manager: hotkey_manager,
            toggle_hotkey_id,
            hotkey_registered,
            _tray_icon: tray_icon,
            menu_ids,
            approval_item,
        }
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

fn build_tray_icon() -> Option<(TrayIcon, TrayMenuIds, MenuItem)> {
    let menu = Menu::new();
    let open = MenuItem::new("打开 DoTools (Alt+Space)", true, None);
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
        Ok(tray) => Some((tray, ids, approvals)),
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
