use dotools_protocol::{DomainError, DomainResult, ErrorCode};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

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

    let mut apps = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in dirs_to_scan {
        scan_macos_dir(&dir, 0, &mut seen, &mut apps);
    }
    apps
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
            let app_id = format!("app:{}", name.to_ascii_lowercase().replace(' ', "-"));
            out.push(DiscoveredApp {
                app_id,
                name,
                localized_name: None,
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
    let mut apps = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in dirs_to_scan {
        scan_windows_start_menu(&dir, 0, &mut seen, &mut apps);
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
            let app_id = format!("app:{}", name.to_ascii_lowercase().replace(' ', "-"));
            out.push(DiscoveredApp {
                app_id,
                name,
                localized_name: None,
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

pub fn launch_app_native(app_id_or_path: &str, args: &[String]) -> DomainResult<()> {
    #[cfg(target_os = "macos")]
    {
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
        if args.is_empty() {
            open::that_detached(app_id_or_path).map_err(|e| {
                DomainError::new(
                    ErrorCode::Internal,
                    format!("failed to launch `{app_id_or_path}`: {e}"),
                )
            })
        } else {
            std::process::Command::new(app_id_or_path)
                .args(args)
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
    let needle = app_or_title.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return Ok(false);
    }
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("pgrep")
            .arg("-if")
            .arg(&needle)
            .output()
            .map_err(|e| {
                DomainError::new(ErrorCode::Internal, format!("process check failed: {e}"))
            })?;
        Ok(output.status.success())
    }
    #[cfg(target_os = "windows")]
    {
        let output = std::process::Command::new("tasklist")
            .arg("/FO")
            .arg("CSV")
            .arg("/NH")
            .output()
            .map_err(|e| {
                DomainError::new(ErrorCode::Internal, format!("tasklist check failed: {e}"))
            })?;
        let text = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
        Ok(text.contains(&needle))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Ok(false)
    }
}
