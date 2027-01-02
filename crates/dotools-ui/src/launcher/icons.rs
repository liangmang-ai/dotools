//! Cross-platform native application icon extraction with private profile disk caching,
//! no-follow bundle/cache traversal, pure-Rust PNG validation/encoding, and `Arc<gpui::Image>`
//! in-memory caching so GPUI renders already-validated bytes without reopening paths.

mod cache;
mod codec;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_bundle;
#[cfg(windows)]
mod windows;

pub(super) use cache::IconMemoryCache;
#[cfg(all(test, debug_assertions))]
pub(super) use codec::encode_rgba32_png;
use codec::is_valid_bounded_png;
use dotools_protocol::{ItemKind, SearchItem, sha256_hex};
use gpui::{Image, ImageFormat};
use std::fs;
#[cfg(target_os = "windows")]
use std::fs::OpenOptions;
use std::io::Read;
#[cfg(windows)]
use std::io::Write;
use std::path::Path;
#[cfg(target_os = "windows")]
use std::path::PathBuf;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

const MAX_CACHED_PNG_BYTES: u64 = 512 * 1024;
const MAX_ICON_DIMENSION: u32 = 512;

#[cfg(test)]
pub(super) type TestIconLoader = Arc<dyn Fn(&Path, &Path) -> Option<Arc<Image>> + Send + Sync>;

/// Computes the deterministic v2 cache key incorporating app path and mtime (background thread only).
fn icon_cache_key(app_path: &Path) -> String {
    let mtime_secs = fs::metadata(app_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let raw = format!("v2::{}::{mtime_secs}", app_path.to_string_lossy());
    sha256_hex(raw.as_bytes())[..24].to_string()
}

/// Checks that `path` is not a symlink or Windows reparse point.
#[cfg(target_os = "windows")]
fn is_symlink_or_reparse(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

/// Ensures `cache_root` and its `app-icons` child exist without traversing symlinks/reparse points.
#[cfg(target_os = "windows")]
fn ensure_safe_icon_cache_dir(cache_root: &Path) -> Option<PathBuf> {
    if is_symlink_or_reparse(cache_root) {
        return None;
    }
    fs::create_dir_all(cache_root).ok()?;
    if is_symlink_or_reparse(cache_root) {
        return None;
    }
    let icons_dir = cache_root.join("app-icons");
    if is_symlink_or_reparse(&icons_dir) {
        return None;
    }
    fs::create_dir_all(&icons_dir).ok()?;
    if is_symlink_or_reparse(&icons_dir) {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&icons_dir, fs::Permissions::from_mode(0o700));
    }
    Some(icons_dir)
}

/// Opens a regular non-symlink file and reads at most `max_bytes`.
#[cfg(target_os = "windows")]
fn read_bounded_regular_file(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    if is_symlink_or_reparse(path) {
        return None;
    }
    let file = OpenOptions::new().read(true).open(path).ok()?;
    read_bounded_open_file(file, max_bytes)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn read_bounded_open_file(file: std::fs::File, max_bytes: u64) -> Option<Vec<u8>> {
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes as usize));
    file.take(max_bytes + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > max_bytes {
        return None;
    }
    Some(buf)
}

/// Opens and pins the profile's private `cache_dir/app-icons` directory descriptor on macOS
/// using strict component-by-component `openat(O_DIRECTORY | O_NOFOLLOW)` traversal so no
/// subsequent icon operation re-resolves ancestor pathnames.
#[cfg(target_os = "macos")]
pub fn open_icon_cache_dir_fd(cache_root: &Path) -> Option<std::os::fd::OwnedFd> {
    macos_bundle::open_safe_cache_dir_fd(cache_root)
}

/// Extracts and caches a validated native application icon on macOS using a pre-opened pinned
/// cache directory descriptor when available (falling back to FD-chain acquisition if absent).
#[cfg(target_os = "macos")]
pub fn extract_app_icon_image_macos_fd(
    pinned_fd: Option<&std::os::fd::OwnedFd>,
    cache_root: &Path,
    app_path: &Path,
) -> Option<Arc<Image>> {
    if !app_path.exists() {
        return None;
    }
    let fallback_fd;
    let icons_fd = match pinned_fd {
        Some(fd) => fd,
        None => {
            fallback_fd = macos_bundle::open_safe_cache_dir_fd(cache_root)?;
            &fallback_fd
        }
    };
    let key = icon_cache_key(app_path);
    let file_name = format!("{key}.png");
    if let Some(existing) =
        macos_bundle::read_child_file_bounded(icons_fd, &file_name, MAX_CACHED_PNG_BYTES)
    {
        if is_valid_bounded_png(&existing) {
            return Some(Arc::new(Image::from_bytes(ImageFormat::Png, existing)));
        }
        macos_bundle::unlink_child(icons_fd, &file_name);
    }
    let png = macos::extract_macos_app_icon_png(app_path)?;
    if !is_valid_bounded_png(&png) {
        return None;
    }
    let _ = macos_bundle::write_validated_png_at_fd(icons_fd, &file_name, &png);
    Some(Arc::new(Image::from_bytes(ImageFormat::Png, png)))
}

/// Extracts and caches a validated native application icon under the profile's private `cache_dir`,
/// returning an already-validated `Arc<gpui::Image>` so GPUI never reopens disk paths after check.
#[cfg(not(target_os = "macos"))]
pub fn extract_app_icon_image(cache_root: &Path, app_path: &Path) -> Option<Arc<Image>> {
    if !app_path.exists() {
        return None;
    }
    let key = icon_cache_key(app_path);
    let file_name = format!("{key}.png");

    #[cfg(target_os = "windows")]
    {
        let icons_dir = ensure_safe_icon_cache_dir(cache_root)?;
        let out_path = icons_dir.join(&file_name);
        if let Some(existing) = read_bounded_regular_file(&out_path, MAX_CACHED_PNG_BYTES) {
            if is_valid_bounded_png(&existing) {
                return Some(Arc::new(Image::from_bytes(ImageFormat::Png, existing)));
            }
            let _ = fs::remove_file(&out_path);
        } else if is_symlink_or_reparse(&out_path) {
            return None;
        }
        let png = windows::extract_windows_app_icon_png(app_path)?;
        if !is_valid_bounded_png(&png) {
            return None;
        }
        let _ = write_validated_png_atomically(&out_path, &png);
        Some(Arc::new(Image::from_bytes(ImageFormat::Png, png)))
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (cache_root, file_name);
        None
    }
}

/// Atomically writes validated PNG bytes to `dest` using an exclusive sibling temp file.
#[cfg(target_os = "windows")]
fn write_validated_png_atomically(dest: &Path, png_bytes: &[u8]) -> Option<PathBuf> {
    if !is_valid_bounded_png(png_bytes) || is_symlink_or_reparse(dest) {
        return None;
    }
    let parent = dest.parent()?;
    let tmp = parent.join(format!(
        ".{}.{}.tmp",
        dest.file_name()?.to_string_lossy(),
        uuid::Uuid::new_v4()
    ));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp).ok()?;
    if file.write_all(png_bytes).is_err() || file.sync_all().is_err() {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return None;
    }
    drop(file);
    if fs::rename(&tmp, dest).is_err() {
        let _ = fs::remove_file(&tmp);
        return None;
    }
    Some(dest.to_path_buf())
}

/// List icons can use 12px glyphs, so apply the normal text threshold.
pub(super) fn fallback_glyph_color(background: u32) -> u32 {
    if crate::theme::contrast_ratio(0xffffff, background) >= 4.5 {
        0xffffff
    } else {
        0x000000
    }
}

/// Crisp fallback glyph and vibrant tile background color for items without an extracted OS icon.
pub fn fallback_icon_tile(item: &SearchItem) -> (String, u32) {
    match item.kind {
        ItemKind::Calculator => ("=".into(), 0xf59e0b),
        ItemKind::BuiltinCommand => {
            if item.id.0.contains("uuid") {
                ("ID".into(), 0x8b5cf6)
            } else {
                ("⏱".into(), 0x0ea5e9)
            }
        }
        ItemKind::Clipboard => ("📋".into(), 0x3b82f6),
        ItemKind::Reminder => ("⏰".into(), 0xf97316),
        ItemKind::Shortcut => ("↗".into(), 0x10b981),
        ItemKind::Workflow => ("⚡".into(), 0x6366f1),
        ItemKind::Plugin => ("🧩".into(), 0x8b5cf6),
        ItemKind::Directory => ("📁".into(), 0x38bdf8),
        ItemKind::File => ("📄".into(), 0x64748b),
        ItemKind::Application => {
            let ch = item
                .title
                .chars()
                .find(|c| !c.is_whitespace())
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "A".into());
            const PALETTE: [u32; 8] = [
                0x3b82f6, 0x10b981, 0x6366f1, 0xf59e0b, 0xec4899, 0x0ea5e9, 0x8b5cf6, 0x14b8a6,
            ];
            let bucket = item
                .title
                .bytes()
                .fold(0usize, |acc, b| acc.wrapping_add(b as usize))
                % PALETTE.len();
            (ch, PALETTE[bucket])
        }
    }
}
