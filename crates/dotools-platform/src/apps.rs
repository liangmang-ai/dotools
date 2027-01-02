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
    AppDiscovery::default().scan(true)
}

/// Directory-backed sources used by both discovery and filesystem watchers.
pub fn application_directories() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let mut roots = vec![
            PathBuf::from("/Applications"),
            PathBuf::from("/System/Applications"),
            PathBuf::from("/System/Applications/Utilities"),
        ];
        if let Some(home) = dirs::home_dir() {
            roots.push(home.join("Applications"));
        }
        roots
    }
    #[cfg(windows)]
    {
        ["ProgramData", "APPDATA"]
            .into_iter()
            .filter_map(std::env::var_os)
            .filter(|path| !path.is_empty())
            .map(|dir| {
                PathBuf::from(dir)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
            })
            .collect()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Vec::new()
    }
}

/// State owned by one background monitor. Never cache a launch target or
/// permission decision. Only display names may be reused across directory events.
#[derive(Default)]
pub struct AppDiscovery {
    #[cfg(any(windows, target_os = "macos"))]
    names: DisplayNames,
    #[cfg(windows)]
    packaged: Vec<DiscoveredApp>,
}

impl AppDiscovery {
    /// Invalidate display names affected by directory events. An empty list
    /// denotes an incomplete event batch. Keep the separate Store snapshot.
    pub fn invalidate_display_names(&mut self, paths: &[PathBuf]) {
        #[cfg(any(windows, target_os = "macos"))]
        self.names.invalidate(paths);
        #[cfg(not(any(windows, target_os = "macos")))]
        let _ = paths;
    }

    /// Recheck package enumeration and localization on startup and periodic
    /// reconciliation. Directory changes reuse the latest Store snapshot.
    pub fn scan(&mut self, full: bool) -> Vec<DiscoveredApp> {
        #[cfg(any(windows, target_os = "macos"))]
        {
            if full {
                self.names = DisplayNames::default();
            }
            let apps = scan_directories(&application_directories(), &mut self.names);
            #[cfg(windows)]
            {
                if full && let Ok(packaged) = store_apps::discover() {
                    self.packaged = packaged;
                }
                let mut apps = apps;
                apps.extend(self.packaged.iter().cloned());
                apps
            }
            #[cfg(target_os = "macos")]
            {
                apps
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = full;
            Vec::new()
        }
    }
}

#[cfg(any(windows, target_os = "macos", test))]
#[derive(Default)]
struct DisplayNames {
    names: std::collections::HashMap<PathBuf, (std::time::SystemTime, u64, Option<String>)>,
}

#[cfg(any(windows, target_os = "macos", test))]
impl DisplayNames {
    fn invalidate(&mut self, paths: &[PathBuf]) {
        if paths.is_empty() {
            self.names.clear();
            return;
        }
        // macOS bundles keep their localized labels inside Contents. Windows
        // can localize shortcuts through a sibling desktop.ini. Neither write
        // necessarily changes the cached target's own mtime or size.
        self.names.retain(|app, _| {
            !paths.iter().any(|changed| {
                changed.starts_with(app)
                    || app.starts_with(changed)
                    || (changed
                        .file_name()
                        .is_some_and(|name| name.eq_ignore_ascii_case("desktop.ini"))
                        && changed.parent() == app.parent())
            })
        });
    }

    fn lookup(
        &mut self,
        path: &Path,
        resolve: impl FnOnce(&Path) -> Option<String>,
    ) -> Option<String> {
        let Ok(meta) = path.metadata() else {
            return resolve(path);
        };
        let Ok(modified) = meta.modified() else {
            return resolve(path);
        };
        if let Some((mtime, len, value)) = self.names.get(path)
            && *mtime == modified
            && *len == meta.len()
        {
            return value.clone();
        }
        let value = resolve(path);
        self.names
            .insert(path.to_owned(), (modified, meta.len(), value.clone()));
        value
    }
}

#[cfg(target_os = "macos")]
fn scan_macos_dir(
    dir: &Path,
    names: &mut DisplayNames,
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
                localized_name: names.lookup(&path, localized_name),
                path: path_str,
                icon: None,
            });
        } else if path.is_dir() && !path.is_symlink() {
            scan_macos_dir(&path, names, depth + 1, seen, out);
        }
    }
}

#[cfg(target_os = "windows")]
fn scan_windows_start_menu(
    dir: &Path,
    names: &mut DisplayNames,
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
            scan_windows_start_menu(&path, names, depth + 1, seen, out);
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
            let localized_name = names.lookup(&path, localized_name);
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

/// Reject UNC paths, device namespaces, mapped drives and reparse points
/// before following a path supplied by the launcher. This check is repeated
/// at activation. It does not expand shell variables or invoke a command.
#[cfg(windows)]
pub fn check_local_directory(path: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW};
    let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidInput);
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(invalid());
    };
    let Prefix::Disk(drive) = prefix.kind() else {
        return Err(invalid());
    };
    if parts.next() != Some(Component::RootDir) {
        return Err(invalid());
    }
    let root = [drive as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: root is NUL terminated and contains only a drive root.
    // Permit only removable, fixed and RAM disks.
    if !matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 6) {
        return Err(invalid());
    }
    let mut current = std::path::PathBuf::from(format!("{}:\\", drive as char));
    for part in parts {
        let Component::Normal(name) = part else {
            return Err(invalid());
        };
        let value = name.to_string_lossy();
        if value.contains([':', '"', '<', '>', '|', '*', '?']) || value.ends_with([' ', '.']) {
            return Err(invalid());
        }
        current.push(name);
        let metadata = current.symlink_metadata()?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid());
        }
        if !metadata.is_dir() {
            return Err(std::io::ErrorKind::NotADirectory.into());
        }
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn navigate_local(destination: &str) -> DomainResult<()> {
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let target = widestring::U16CString::from_str(destination)
        .map_err(|_| DomainError::new(ErrorCode::ValidationFailed, "invalid navigation target"))?;
    let _com = ShellApartment::new();
    // SAFETY: no arguments, working directory or command string. The shell
    // receives the validated, NUL-terminated destination as a single target.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            windows_sys::w!("open"),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize > 32 {
        Ok(())
    } else {
        Err(DomainError::new(
            ErrorCode::NotFound,
            "system navigation unavailable",
        ))
    }
}

/// A missing file can be removed from Recent only after a
/// positive absence check. Treat disconnected volumes and inaccessible
/// directories conservatively, and never follow a Windows reparse point.
pub fn confirmed_missing_local_path(path: &Path) -> bool {
    use std::path::Component;
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return false;
    }
    #[cfg(windows)]
    {
        local_path_exists(path) == Some(false)
    }
    #[cfg(not(windows))]
    {
        !path.starts_with("/Volumes")
            && !path.starts_with("/Network")
            && matches!(path.try_exists(), Ok(false))
    }
}

/// Check a local alias target without following reparse points.
#[cfg(windows)]
pub fn is_regular_local_path(path: &Path) -> bool {
    local_path_exists(path) == Some(true)
}

#[cfg(windows)]
fn local_path_exists(path: &Path) -> Option<bool> {
    use std::{
        os::windows::fs::MetadataExt,
        path::{Component, Prefix},
    };
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW};
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return None;
    };
    let Prefix::Disk(drive) = prefix.kind() else {
        return None;
    };
    let root = [drive as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: root is a NUL-terminated drive root. Require a fixed local drive.
    if unsafe { GetDriveTypeW(root.as_ptr()) } != 3 {
        return None;
    }
    for part in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        match part.symlink_metadata() {
            Ok(meta) if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
                return None;
            }
            Ok(_) => {}
            Err(error) => return (error.kind() == std::io::ErrorKind::NotFound).then_some(false),
        }
    }
    Some(true)
}
#[cfg(windows)]
pub(crate) fn reveal_file(path: &str) -> DomainResult<()> {
    use windows::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName},
    };
    use windows::core::HSTRING;
    let _com = ShellApartment::new();
    let mut item = std::ptr::null_mut();
    let failed = |_| DomainError::new(ErrorCode::Internal, "could not reveal file");
    // SAFETY: the absolute path and COM apartment outlive the call. With
    // no children the shell selects the item in its containing directory.
    // SHParseDisplayName allocates one PIDL, freed even on selection failure.
    unsafe {
        SHParseDisplayName(&HSTRING::from(path), None, &mut item, 0, None).map_err(failed)?;
        let result = SHOpenFolderAndSelectItems(item, None, 0);
        CoTaskMemFree(Some(item.cast()));
        result.map_err(failed)
    }
}

#[cfg(windows)]
pub(crate) fn choose_application(path: &str) -> DomainResult<()> {
    use windows::Win32::UI::Shell::{OAIF_EXEC, OPENASINFO, SHOpenWithDialog};
    use windows::core::{HSTRING, PCWSTR};
    let _com = ShellApartment::new();
    let path = HSTRING::from(path);
    let info = OPENASINFO {
        pcszFile: PCWSTR(path.as_ptr()),
        oaifInFlags: OAIF_EXEC,
        ..Default::default()
    };
    // SAFETY: info and its NUL-terminated file path remain live until the
    // dialog returns. No command line or file association is supplied.
    unsafe { SHOpenWithDialog(None, &info) }.map_err(|_| {
        DomainError::new(
            ErrorCode::Internal,
            "application selection did not complete",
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
    let mut command = std::process::Command::new(launch_policy::native_launch_path(path, args)?);
    command.args(args);
    Ok(command)
}

pub fn launch_app_native(app_id_or_path: &str, args: &[String]) -> DomainResult<()> {
    #[cfg(target_os = "macos")]
    {
        if !args.is_empty() {
            launch_policy::native_launch_path(app_id_or_path, args)?;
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
    scan_directories(roots, &mut DisplayNames::default())
}

#[cfg(any(windows, target_os = "macos"))]
fn scan_directories(roots: &[PathBuf], names: &mut DisplayNames) -> Vec<DiscoveredApp> {
    #[cfg(windows)]
    let _com = ShellApartment::new();
    let mut apps = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in roots {
        #[cfg(target_os = "macos")]
        scan_macos_dir(dir, names, 0, &mut seen, &mut apps);
        #[cfg(windows)]
        scan_windows_start_menu(dir, names, 0, &mut seen, &mut apps);
    }
    names
        .names
        .retain(|path, _| seen.contains(path.to_string_lossy().as_ref()));
    apps
}

/// Keep COM alive on this thread for one batch of synchronous shell-link
/// checks. Inner lookups still read each link and verify its current target.
/// No COM objects, target path or validation decisions survive this call.
pub fn with_shortcut_batch<R>(check: impl FnOnce() -> R) -> R {
    #[cfg(windows)]
    let _com = ShellApartment::new();
    check()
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
            // SAFETY: the guard is dropped on the same thread that called new().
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

#[test]
fn discovery_reuses_display_names_only_for_matching_path_and_metadata() {
    let base = std::env::temp_dir().join(format!("app-names-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&base).unwrap();
    let path = base.join("short.lnk");
    std::fs::write(&path, b"original").unwrap();
    let mut names = DisplayNames::default();
    assert_eq!(
        names.lookup(&path, |_| Some("first".into())).as_deref(),
        Some("first")
    );
    assert_eq!(
        names.lookup(&path, |_| panic!("uncached")).as_deref(),
        Some("first")
    );
    std::fs::write(&path, b"updated").unwrap();
    assert_eq!(
        names.lookup(&path, |_| Some("second".into())).as_deref(),
        Some("second")
    );
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(base).unwrap();
}

#[test]
fn application_names_refresh_after_external_localization_changes() {
    let base = std::env::temp_dir().join(format!("display-names-{}", uuid::Uuid::new_v4()));
    let bundle = base.join("Editor.app");
    let localization = bundle.join("Contents/Resources/en.lproj/InfoPlist.strings");
    let link = base.join("Tools/Terminal.lnk");
    let config = base.join("Tools/Desktop.ini");
    let other = base.join("Other.lnk");
    std::fs::create_dir_all(localization.parent().unwrap()).unwrap();
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::fs::write(&link, "target").unwrap();
    std::fs::write(&other, "other").unwrap();
    let mut names = DisplayNames::default();
    names.lookup(&other, |_| Some("unrelated".into()));

    for (app, metadata) in [(&bundle, &localization), (&link, &config)] {
        std::fs::write(metadata, "before").unwrap();
        let resolve = |_: &Path| std::fs::read_to_string(metadata).ok();
        assert_eq!(names.lookup(app, resolve).as_deref(), Some("before"));
        // The application or shortcut itself keeps the same timestamp and size.
        std::fs::write(metadata, "after").unwrap();
        names.invalidate(std::slice::from_ref(metadata));
        assert_eq!(names.lookup(app, resolve).as_deref(), Some("after"));
        assert_eq!(
            names
                .lookup(&other, |_| panic!("unrelated name was evicted"))
                .as_deref(),
            Some("unrelated")
        );
    }
    names.invalidate(&[]);
    assert!(names.names.is_empty());
    std::fs::remove_dir_all(base).unwrap();
}
