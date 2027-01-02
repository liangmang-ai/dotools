//! Read a bounded icon from a macOS application bundle.
use super::{codec::extract_png_from_icns, macos_bundle};
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

const MAX_PLIST_BYTES: u64 = 256 * 1024;
const MAX_ICNS_BYTES: u64 = 4 * 1024 * 1024;
const HELPER_PROCESS_TIMEOUT: Duration = Duration::from_secs(2);

/// Runs a bounded helper process using pure pipe stdin/stdout (zero filesystem paths or temp files).
/// A dedicated writer thread feeds stdin so a stalled helper never blocks the timeout watchdog;
/// killing the child immediately closes both pipes so the helper threads exit cleanly.
fn run_command_piped_bounded(
    program: &str,
    args: &[&str],
    stdin_bytes: Vec<u8>,
    max_stdout: usize,
    timeout: Duration,
) -> Option<Vec<u8>> {
    use std::process::{Command, Stdio};

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let mut stdout = child.stdout.take()?;

    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&stdin_bytes);
        drop(stdin);
    });
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout
            .by_ref()
            .take((max_stdout as u64).saturating_add(1))
            .read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + timeout;
    let exited_ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let _ = writer.join();
    let output = reader.join().ok()?;
    if !exited_ok || output.len() > max_stdout {
        return None;
    }
    Some(output)
}

fn read_plist_icon_name(raw_plist: &[u8]) -> Option<String> {
    let xml = if raw_plist.starts_with(b"bplist") {
        // Convert binary plist purely via stdin/stdout pipes (zero temp files / zero path TOCTOU).
        let out = run_command_piped_bounded(
            "/usr/bin/plutil",
            &["-convert", "xml1", "-o", "-", "-"],
            raw_plist.to_vec(),
            (MAX_PLIST_BYTES * 4) as usize,
            HELPER_PROCESS_TIMEOUT,
        );
        String::from_utf8(out?).ok()?
    } else {
        String::from_utf8(raw_plist.to_vec()).ok()?
    };

    for key in ["CFBundleIconFile", "CFBundleIconName"] {
        let needle = format!("<key>{key}</key>");
        if let Some(pos) = xml.find(&needle) {
            let after = &xml[pos + needle.len()..];
            if let Some(start) = after.find("<string>") {
                let val_start = start + "<string>".len();
                if let Some(end) = after[val_start..].find("</string>") {
                    let val = after[val_start..val_start + end].trim();
                    if !val.is_empty()
                        && !val.contains('/')
                        && !val.contains('\\')
                        && !val.contains("..")
                        && !val.contains('\0')
                    {
                        return Some(val.to_string());
                    }
                }
            }
        }
    }
    None
}

fn read_macos_icns_bytes_safely(app_bundle: &Path) -> Option<Vec<u8>> {
    // Anchor traversal via no-follow directory descriptors (`openat` with `O_DIRECTORY | O_NOFOLLOW`).
    let bundle_fd = macos_bundle::open_dir_nofollow(app_bundle)?;
    let contents_fd = macos_bundle::open_child_dir_nofollow(&bundle_fd, "Contents")?;
    let resources_fd = macos_bundle::open_child_dir_nofollow(&contents_fd, "Resources")?;

    // 1. Try Info.plist icon name via `openat(contents_fd, "Info.plist")`.
    if let Some(raw_plist) =
        macos_bundle::read_child_file_bounded(&contents_fd, "Info.plist", MAX_PLIST_BYTES)
        && let Some(icon_name) = read_plist_icon_name(&raw_plist)
    {
        let file_name = if icon_name.ends_with(".icns") {
            icon_name
        } else {
            format!("{icon_name}.icns")
        };
        if let Some(bytes) =
            macos_bundle::read_child_file_bounded(&resources_fd, &file_name, MAX_ICNS_BYTES)
        {
            return Some(bytes);
        }
    }

    // 2. Common macOS icon names opened strictly via `openat(resources_fd, ...)`.
    for common in ["AppIcon.icns", "app.icns", "icon.icns", "electron.icns"] {
        if let Some(bytes) =
            macos_bundle::read_child_file_bounded(&resources_fd, common, MAX_ICNS_BYTES)
        {
            return Some(bytes);
        }
    }

    // 3. Fallback: enumerate entries strictly from `resources_fd` (`fdopendir` + `readdir`)
    // and open only single-segment `.icns` names via `openat(resources_fd, ...)`.
    for name_str in macos_bundle::list_child_names_fd(&resources_fd)? {
        if name_str.ends_with(".icns")
            && let Some(bytes) =
                macos_bundle::read_child_file_bounded(&resources_fd, &name_str, MAX_ICNS_BYTES)
        {
            return Some(bytes);
        }
    }
    None
}

pub(super) fn extract_macos_app_icon_png(app_bundle: &Path) -> Option<Vec<u8>> {
    // Pure-Rust PNG chunk extraction from `.icns` (zero temp files, zero `sips` path TOCTOU).
    // Legacy pre-PNG `.icns` bundles cleanly fall back to the launcher's deterministic tile badge.
    let bytes = read_macos_icns_bytes_safely(app_bundle)?;
    extract_png_from_icns(&bytes)
}
