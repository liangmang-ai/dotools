use dotools_protocol::{DomainError, DomainResult, ErrorCode};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

mod launch_policy;
pub use launch_policy::{plugin_launch_path, validate_document_path};
#[cfg(any(target_os = "macos", test))]
mod mac_apps;
#[cfg(windows)]
mod store_apps;
#[cfg(windows)]
mod win_apps;

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn is_app_running(path: &str) -> DomainResult<bool> {
    #[cfg(windows)]
    {
        Ok(win_apps::find(path)?.is_some())
    }
    #[cfg(target_os = "macos")]
    {
        Ok(objc2::rc::autoreleasepool(|_| mac_apps::has_window(path)))
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl crate::RunningAppControl for crate::OsPlatformActions {
    fn focus(&self, path: &str) -> DomainResult<()> {
        #[cfg(windows)]
        let activated = win_apps::focus(path)?;
        #[cfg(target_os = "macos")]
        let activated = mac_apps::focus(path);
        if activated {
            Ok(())
        } else {
            Err(DomainError::new(
                ErrorCode::PlatformUnsupported,
                "application closed or the OS refused foreground activation",
            ))
        }
    }

    fn launch_new(&self, path: &str, args: &[String]) -> DomainResult<()> {
        #[cfg(windows)]
        {
            // The workflow passes the catalog-resolved executable. Windows
            // applications may enforce their own single-instance policy.
            if let Some(id) = path.strip_prefix(store_apps::PREFIX) {
                return store_apps::activate(id, args);
            }
            windows_app_command(path, args)?
                .spawn()
                .map(|_| ())
                .map_err(|e| {
                    DomainError::new(
                        ErrorCode::Internal,
                        format!("application launch failed: {e}"),
                    )
                })
        }
        #[cfg(target_os = "macos")]
        {
            let mut open = std::process::Command::new("/usr/bin/open");
            open.arg("-n").arg(plugin_launch_path(path, args)?);
            if !args.is_empty() {
                open.arg("--args").args(args);
            }
            let status = open.status().map_err(|e| {
                DomainError::new(
                    ErrorCode::Internal,
                    format!("application launch failed: {e}"),
                )
            })?;
            if !status.success() {
                return Err(DomainError::new(
                    ErrorCode::PlatformUnsupported,
                    "macOS refused to launch another instance",
                ));
            }
            Ok(())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredApp {
    pub app_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub localized_name: Option<String>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

#[cfg(any(target_os = "macos", windows))]
fn discovery_id(path: &str) -> String {
    // Two shortcuts with the same name may launch entirely different targets.
    // IDs must also work for clients without permission to see file paths.
    #[cfg(windows)]
    if path.to_ascii_lowercase().ends_with(".lnk")
        && let Ok(target) = plugin_launch_path(path, &[])
    {
        // Bind approval to the resolved executable even if a shortcut is edited
        // in place. Never store the resolved path in the public ID.
        return link_id(path, &target);
    }
    format!("app:{}", dotools_protocol::sha256_hex(path.as_bytes()))
}

#[cfg(windows)]
fn link_id(path: &str, target: &str) -> String {
    format!(
        "app:{}",
        dotools_protocol::sha256_hex(format!("{path}\0{target}").as_bytes())
    )
}

impl DiscoveredApp {
    /// Names protected from automated keyword registration and used by search.
    pub fn search_names(&self) -> Vec<String> {
        let mut names = vec![self.name.clone()];
        if let Some(label) = &self.localized_name
            && label != &self.name
        {
            names.push(label.clone());
        }
        let chinese = match self.name.to_ascii_lowercase().as_str() {
            "wechat" | "weixin" => Some("微信"),
            "notes" => Some("备忘录"),
            "system settings" | "system preferences" => Some("系统设置"),
            _ => None,
        };
        if let Some(alias) = chinese
            && !names.iter().any(|name| name == alias)
        {
            names.push(alias.to_owned());
        }
        names
    }

    /// Resolve the approved launch target again, without following an edited shortcut.
    pub fn plugin_target(&self, args: &[String]) -> DomainResult<String> {
        let target = plugin_launch_path(&self.path, args)?;
        #[cfg(windows)]
        if self.path.to_ascii_lowercase().ends_with(".lnk")
            && self.app_id != link_id(&self.path, &target)
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "shortcut target changed",
            ));
        }
        Ok(target)
    }
}

/// Discovers installed desktop applications on macOS and Windows.
pub fn discover_installed_apps() -> Vec<DiscoveredApp> {
    #[cfg(target_os = "macos")]
    {
        discover_macos_apps()
    }
    #[cfg(target_os = "windows")]
    {
        discover_windows_apps()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Vec::new()
    }
}

#[cfg(target_os = "macos")]
fn discover_macos_apps() -> Vec<DiscoveredApp> {
    let mut dirs_to_scan = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Applications/Utilities"),
    ];
    if let Some(home) = dirs::home_dir() {
        dirs_to_scan.push(home.join("Applications"));
    }

    discover_apps_in(&dirs_to_scan)
}

#[cfg(target_os = "macos")]
fn scan_macos_dir(
    dir: &Path,
    depth: usize,
    seen: &mut std::collections::HashSet<String>,
    out: &mut Vec<DiscoveredApp>,
) {
    if depth > 2 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("app") {
            let path_str = path.to_string_lossy().to_string();
            if !seen.insert(path_str.clone()) {
                continue;
            }
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("App")
                .to_string();
            let app_id = discovery_id(&path_str);
            out.push(DiscoveredApp {
                app_id,
                name,
                localized_name: localized_name(&path),
                path: path_str,
                icon: None,
            });
        } else if path.is_dir() && !path.is_symlink() {
            scan_macos_dir(&path, depth + 1, seen, out);
        }
    }
}

#[cfg(target_os = "windows")]
fn discover_windows_apps() -> Vec<DiscoveredApp> {
    let mut dirs_to_scan = Vec::new();
    if let Ok(program_data) = std::env::var("ProgramData") {
        dirs_to_scan.push(
            PathBuf::from(program_data)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Ok(app_data) = std::env::var("APPDATA") {
        dirs_to_scan.push(
            PathBuf::from(app_data)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    let mut apps = discover_apps_in(&dirs_to_scan);
    // AppsFolder can be unavailable on a headless host. Preserve the
    // traditional Start menu results if the Shell namespace cannot be read.
    if let Ok(packaged) = store_apps::discover() {
        apps.extend(packaged);
    }
    apps
}

#[cfg(target_os = "windows")]
fn scan_windows_start_menu(
    dir: &Path,
    depth: usize,
    seen: &mut std::collections::HashSet<String>,
    out: &mut Vec<DiscoveredApp>,
) {
    if depth > 3 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan_windows_start_menu(&path, depth + 1, seen, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk") || e.eq_ignore_ascii_case("exe"))
        {
            let path_str = path.to_string_lossy().to_string();
            if !seen.insert(path_str.clone()) {
                continue;
            }
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("App")
                .to_string();
            let localized_name = localized_name(&path);
            if store_apps::auxiliary(&name)
                || localized_name.as_deref().is_some_and(store_apps::auxiliary)
            {
                continue;
            }
            let app_id = discovery_id(&path_str);
            out.push(DiscoveredApp {
                app_id,
                name,
                localized_name,
                path: path_str,
                icon: None,
            });
        }
    }
}

pub fn open_url_native(url: &str) -> DomainResult<()> {
    open::that_detached(url).map_err(|e| {
        DomainError::new(
            ErrorCode::Internal,
            format!("failed to open URL `{url}`: {e}"),
        )
    })
}

pub fn open_path_native(path: &str) -> DomainResult<()> {
    let p = Path::new(path);
    if !p.exists() {
        return Err(DomainError::new(
            ErrorCode::NotFound,
            format!("target path `{path}` does not exist"),
        ));
    }
    open::that_detached(p).map_err(|e| {
        DomainError::new(
            ErrorCode::Internal,
            format!("failed to open path `{path}`: {e}"),
        )
    })
}

#[cfg(windows)]
fn windows_app_command(path: &str, args: &[String]) -> DomainResult<std::process::Command> {
    // Workflow targets have already passed the catalog and argument grant
    // checks. Direct native calls can still supply a raw shortcut. Reuse the
    // same resolver so arguments cannot be sent to a terminal via either path.
    let mut command = std::process::Command::new(plugin_launch_path(path, args)?);
    command.args(args);
    Ok(command)
}

pub fn launch_app_native(app_id_or_path: &str, args: &[String]) -> DomainResult<()> {
    #[cfg(target_os = "macos")]
    {
        if !args.is_empty() {
            plugin_launch_path(app_id_or_path, args)?;
        }
        let mut cmd = std::process::Command::new("open");
        if Path::new(app_id_or_path).exists() {
            cmd.arg(app_id_or_path);
        } else {
            cmd.arg("-a").arg(app_id_or_path);
        }
        if !args.is_empty() {
            cmd.arg("--args").args(args);
        }
        let status = cmd.status().map_err(|e| {
            DomainError::new(
                ErrorCode::Internal,
                format!("failed to launch `{app_id_or_path}`: {e}"),
            )
        })?;
        if !status.success() {
            return Err(DomainError::new(
                ErrorCode::NotFound,
                format!("application `{app_id_or_path}` failed to launch (exit {status})"),
            ));
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(id) = app_id_or_path.strip_prefix(store_apps::PREFIX) {
            return store_apps::activate(id, args);
        }
        if args.is_empty() {
            open::that_detached(app_id_or_path).map_err(|e| {
                DomainError::new(
                    ErrorCode::Internal,
                    format!("failed to launch `{app_id_or_path}`: {e}"),
                )
            })
        } else {
            windows_app_command(app_id_or_path, args)?
                .spawn()
                .map(|_| ())
                .map_err(|e| {
                    DomainError::new(
                        ErrorCode::Internal,
                        format!("failed to launch `{app_id_or_path}`: {e}"),
                    )
                })
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = args;
        open::that_detached(app_id_or_path).map_err(|e| {
            DomainError::new(
                ErrorCode::Internal,
                format!("failed to launch `{app_id_or_path}`: {e}"),
            )
        })
    }
}

/// Checks whether a visible application/window matching `app_or_title` is currently running.
pub fn is_window_or_app_running(app_or_title: &str) -> DomainResult<bool> {
    let needle = app_or_title.trim();
    if needle.is_empty() {
        return Ok(false);
    }
    #[cfg(target_os = "macos")]
    {
        Ok(objc2::rc::autoreleasepool(|_| mac_apps::has_window(needle)))
    }
    #[cfg(target_os = "windows")]
    {
        win_apps::has_window(needle)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Ok(false)
    }
}

/// Discover applications inside specified platform application directories.
#[cfg(any(target_os = "macos", windows))]
pub fn discover_apps_in(roots: &[PathBuf]) -> Vec<DiscoveredApp> {
    #[cfg(windows)]
    let _com = ShellApartment::new();
    let mut apps = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in roots {
        #[cfg(target_os = "macos")]
        scan_macos_dir(dir, 0, &mut seen, &mut apps);
        #[cfg(windows)]
        scan_windows_start_menu(dir, 0, &mut seen, &mut apps);
    }
    apps
}

#[cfg(windows)]
struct ShellApartment(bool);

#[cfg(windows)]
impl ShellApartment {
    fn new() -> Self {
        use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        // SAFETY: reserved pointer must be null. A successful call is balanced
        // on this scan thread, including when COM was already initialized.
        Self(unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) } >= 0)
    }
}

#[cfg(windows)]
impl Drop for ShellApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: the guard is scoped to discover_apps_in on this thread.
            unsafe { windows_sys::Win32::System::Com::CoUninitialize() }
        }
    }
}

#[cfg(windows)]
fn localized_name(path: &Path) -> Option<String> {
    use windows_sys::Win32::UI::Shell::{SHFILEINFOW, SHGFI_DISPLAYNAME, SHGetFileInfoW};
    let name = widestring::U16CString::from_os_str(path).ok()?;
    let mut info = SHFILEINFOW::default();
    // SAFETY: name is NUL-terminated, info points to writable storage of the
    // specified size, and SHGFI_DISPLAYNAME does not allocate an icon.
    if unsafe {
        SHGetFileInfoW(
            name.as_ptr(),
            0,
            &mut info,
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_DISPLAYNAME,
        )
    } == 0
    {
        return None;
    }
    let units = info.szDisplayName;
    let len = units.iter().position(|c| *c == 0)?;
    display_stem(String::from_utf16_lossy(&units[..len]), path)
}

#[cfg(target_os = "macos")]
fn localized_name(path: &Path) -> Option<String> {
    use objc2_foundation::{NSFileManager, NSString};
    let name =
        NSFileManager::defaultManager().displayNameAtPath(&NSString::from_str(path.to_str()?));
    display_stem(name.to_string(), path)
}

#[cfg(any(target_os = "macos", windows))]
fn display_stem(name: String, path: &Path) -> Option<String> {
    let mut display = name.trim();
    if let Some((stem, ext)) = display.rsplit_once('.')
        && path.extension()?.eq_ignore_ascii_case(ext)
    {
        display = stem;
    }
    (!display.is_empty()).then(|| display.to_owned())
}
