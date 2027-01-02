//! Cross-platform native application icon extraction with private profile disk caching,
//! no-follow bundle/cache traversal, pure-Rust PNG validation/encoding, and `Arc<gpui::Image>`
//! in-memory caching so GPUI renders already-validated bytes without reopening paths.

use dotools_protocol::{ItemKind, SearchItem, sha256_hex};
use gpui::{Image, ImageFormat};
use std::collections::{HashMap, VecDeque};
use std::fs;
#[cfg(target_os = "windows")]
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::Path;
#[cfg(target_os = "windows")]
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

#[cfg(target_os = "macos")]
const MAX_PLIST_BYTES: u64 = 256 * 1024;
#[cfg(target_os = "macos")]
const MAX_ICNS_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CACHED_PNG_BYTES: u64 = 512 * 1024;
const MAX_ICON_DIMENSION: u32 = 512;
const MAX_MEMORY_CACHE_ENTRIES: usize = 64;
const POSITIVE_RECHECK_TTL: Duration = Duration::from_secs(60);
const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(30);
#[cfg(target_os = "macos")]
const HELPER_PROCESS_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(test)]
pub(super) type TestIconLoader = Arc<dyn Fn(&Path, &Path) -> Option<Arc<Image>> + Send + Sync>;

/// Bounded in-memory LRU cache mapping application paths to validated `Arc<gpui::Image>` assets.
/// Freshness checks happen purely in memory (zero UI-thread filesystem syscalls); mtime checks
/// run strictly on the background worker thread when refreshing an expired entry.
#[derive(Debug, Default)]
pub struct IconMemoryCache {
    entries: HashMap<String, CachedIconEntry>,
    lru: VecDeque<String>,
}

#[derive(Debug, Clone)]
struct CachedIconEntry {
    image: Option<Arc<Image>>,
    recorded_at: Instant,
}

impl IconMemoryCache {
    /// Returns true if `app_path` is absent or its positive/negative TTL has expired.
    pub fn needs_load(&mut self, app_path: &str, now: Instant) -> bool {
        let Some(entry) = self.entries.get(app_path) else {
            return true;
        };
        let ttl = if entry.image.is_some() {
            POSITIVE_RECHECK_TTL
        } else {
            NEGATIVE_CACHE_TTL
        };
        if now.saturating_duration_since(entry.recorded_at) >= ttl {
            return true;
        }
        self.touch(app_path);
        false
    }

    /// Reads the currently cached validated `Arc<Image>` without mutating LRU order.
    pub fn peek_image(&self, app_path: &str) -> Option<&Arc<Image>> {
        self.entries.get(app_path)?.image.as_ref()
    }

    /// Different applications can share the same decoded GPUI asset.
    pub(super) fn contains_image(&self, image: &Image) -> bool {
        self.entries.values().any(|entry| {
            entry
                .image
                .as_ref()
                .is_some_and(|cached| cached.id() == image.id())
        })
    }

    /// Inserts or updates a cache entry and returns any evicted `Arc<Image>` assets so callers
    /// can drop their decoded GPUI textures immediately.
    pub fn insert(
        &mut self,
        app_path: String,
        image: Option<Arc<Image>>,
        now: Instant,
    ) -> Vec<Arc<Image>> {
        // GPUI caches decoded images by content. Refreshing an identical
        // PNG must retain the old Arc and its decoded texture.
        if let Some(entry) = self.entries.get_mut(&app_path)
            && entry.image == image
        {
            entry.recorded_at = now;
            self.touch(&app_path);
            return Vec::new();
        }
        let mut evicted = Vec::new();
        if let Some(prev) = self.entries.insert(
            app_path.clone(),
            CachedIconEntry {
                image,
                recorded_at: now,
            },
        ) && let Some(old_img) = prev.image
        {
            evicted.push(old_img);
        }
        self.touch(&app_path);
        while self.entries.len() > MAX_MEMORY_CACHE_ENTRIES {
            if let Some(oldest_key) = self.lru.pop_front()
                && let Some(removed) = self.entries.remove(&oldest_key)
                && let Some(img) = removed.image
            {
                evicted.push(img);
            }
        }
        evicted
    }

    /// Clears all entries and returns every cached `Arc<Image>` for GPUI asset eviction (PRD §4.3).
    pub fn clear(&mut self) -> Vec<Arc<Image>> {
        let images = self
            .entries
            .drain()
            .filter_map(|(_, entry)| entry.image)
            .collect();
        self.lru.clear();
        images
    }

    fn touch(&mut self, key: &str) {
        if let Some(pos) = self.lru.iter().position(|k| k == key) {
            self.lru.remove(pos);
        }
        self.lru.push_back(key.to_string());
    }
}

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

/// Validates that `bytes` is a complete, bounded PNG image (signature, valid IHDR within
/// `MAX_ICON_DIMENSION`, and an IEND chunk terminator).
pub fn is_valid_bounded_png(bytes: &[u8]) -> bool {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 33 || bytes.len() as u64 > MAX_CACHED_PNG_BYTES || &bytes[..8] != PNG_SIG {
        return false;
    }
    let ihdr_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if ihdr_len != 13 || &bytes[12..16] != b"IHDR" {
        return false;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 || width > MAX_ICON_DIMENSION || height > MAX_ICON_DIMENSION {
        return false;
    }
    let mut offset = 8usize;
    while offset + 12 <= bytes.len() {
        let len = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let chunk_type = &bytes[offset + 4..offset + 8];
        let Some(next) = offset.checked_add(12).and_then(|v| v.checked_add(len)) else {
            return false;
        };
        if next > bytes.len() {
            return false;
        }
        if chunk_type == b"IEND" {
            return len == 0 && next == bytes.len();
        }
        offset = next;
    }
    false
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
    let png = extract_macos_app_icon_png(app_path)?;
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
        let png = extract_windows_app_icon_png(app_path)?;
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

/// Extracts the best valid, bounded PNG icon chunk from an Apple `.icns` container in pure Rust
/// without spawning any subprocesses. Rejects oversized (>512px) or truncated PNG chunks.
#[cfg(any(target_os = "macos", test))]
pub fn extract_png_from_icns(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 8 || &data[0..4] != b"icns" {
        return None;
    }
    let declared_len = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let limit = declared_len.min(data.len());
    let mut offset = 8usize;
    let mut best: Option<(u8, &[u8])> = None;

    while offset + 8 <= limit {
        let tag = &data[offset..offset + 4];
        let chunk_len = u32::from_be_bytes([
            data[offset + 4],
            data[offset + 5],
            data[offset + 6],
            data[offset + 7],
        ]) as usize;
        if chunk_len < 8 || offset + chunk_len > limit {
            break;
        }
        let payload = &data[offset + 8..offset + chunk_len];
        if is_valid_bounded_png(payload) {
            let rank = match tag {
                b"ic07" => 1, // 128x128 PNG
                b"ic13" => 2, // 128x128@2x (256x256) PNG
                b"ic08" => 3, // 256x256 PNG
                b"ic12" => 4, // 32x32@2x (64x64) PNG
                b"ic09" => 5, // 512x512 PNG
                b"ic14" => 6, // 256x256@2x (512x512) PNG
                _ => 7,
            };
            if best.is_none_or(|(best_rank, _)| rank < best_rank) {
                best = Some((rank, payload));
            }
        }
        offset += chunk_len;
    }
    best.map(|(_, bytes)| bytes.to_vec())
}

#[cfg(target_os = "macos")]
mod macos_bundle {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Component;

    /// Walks every component of `path` strictly via `openat(O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)`
    /// starting from `/` (normalizing only macOS's root-level `/var`, `/tmp`, `/etc` aliases into
    /// `/private/...` before traversal). Never resolves symlinks at any ancestor or leaf component.
    pub(super) fn open_dir_chain_nofollow(path: &Path, create_missing: bool) -> Option<OwnedFd> {
        let mut components: Vec<Vec<u8>> = Vec::new();
        let mut has_root = false;
        for comp in path.components() {
            match comp {
                Component::RootDir => has_root = true,
                Component::CurDir => {}
                Component::Normal(seg) => components.push(seg.as_bytes().to_vec()),
                Component::ParentDir | Component::Prefix(_) => return None,
            }
        }
        if !has_root || components.is_empty() {
            return None;
        }
        // On macOS, `/var`, `/tmp`, and `/etc` are system root symlinks to `/private/*`.
        if matches!(components[0].as_slice(), b"var" | b"tmp" | b"etc") {
            components.insert(0, b"private".to_vec());
        }

        let c_root = CString::new("/").ok()?;
        // SAFETY: `c_root` is a valid NUL-terminated path string; flags open `/` read-only as a directory.
        let root_fd = unsafe {
            libc::open(
                c_root.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if root_fd < 0 {
            return None;
        }
        // SAFETY: `root_fd >= 0` is a newly opened, uniquely owned file descriptor.
        let mut cur = unsafe { OwnedFd::from_raw_fd(root_fd) };
        for seg in components {
            if seg.is_empty() || seg.contains(&b'/') || seg == b"." || seg == b".." {
                return None;
            }
            let c_seg = CString::new(seg).ok()?;
            // SAFETY: `cur` is an open directory FD and `c_seg` is a NUL-terminated single-segment name.
            let mut next = unsafe {
                libc::openat(
                    cur.as_raw_fd(),
                    c_seg.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if next < 0 && create_missing {
                // SAFETY: `cur` is an open directory FD and `c_seg` is a NUL-terminated single-segment name.
                let _ = unsafe { libc::mkdirat(cur.as_raw_fd(), c_seg.as_ptr(), 0o700) };
                // SAFETY: `cur` is an open directory FD and `c_seg` is a NUL-terminated single-segment name.
                next = unsafe {
                    libc::openat(
                        cur.as_raw_fd(),
                        c_seg.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
            }
            if next < 0 {
                return None;
            }
            // SAFETY: `next >= 0` is a newly opened, uniquely owned file descriptor.
            cur = unsafe { OwnedFd::from_raw_fd(next) };
        }
        Some(cur)
    }

    /// Opens an existing directory via strict component-by-component `O_NOFOLLOW` traversal.
    pub(super) fn open_dir_nofollow(path: &Path) -> Option<OwnedFd> {
        open_dir_chain_nofollow(path, false)
    }

    /// Opens a single-segment child directory relative to `parent_fd` without following symlinks.
    pub(super) fn open_child_dir_nofollow(parent_fd: &OwnedFd, name: &str) -> Option<OwnedFd> {
        if name.is_empty() || name.contains('/') || name == "." || name == ".." {
            return None;
        }
        let c_name = CString::new(name).ok()?;
        // SAFETY: `parent_fd` is an open directory FD and `c_name` is a NUL-terminated single-segment name.
        let fd = unsafe {
            libc::openat(
                parent_fd.as_raw_fd(),
                c_name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        // SAFETY: When `fd >= 0`, it is a newly opened, uniquely owned file descriptor.
        (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Creates and opens `cache_root/app-icons` via strict ancestor-to-leaf `openat(O_NOFOLLOW)`
    /// and `mkdirat` + `fchmod`, with zero full-pathname resolution or ancestor symlink traversal.
    pub(super) fn open_safe_cache_dir_fd(cache_root: &Path) -> Option<OwnedFd> {
        let root_fd = open_dir_chain_nofollow(cache_root, true)?;
        let c_child = CString::new("app-icons").ok()?;
        // SAFETY: `root_fd` is an open directory FD and `c_child` is a valid NUL-terminated name.
        let _ = unsafe { libc::mkdirat(root_fd.as_raw_fd(), c_child.as_ptr(), 0o700) };
        let icons_fd = open_child_dir_nofollow(&root_fd, "app-icons")?;
        // SAFETY: `icons_fd` is an open directory FD owned by this function.
        let _ = unsafe { libc::fchmod(icons_fd.as_raw_fd(), 0o700) };
        Some(icons_fd)
    }

    pub(super) fn unlink_child(dir_fd: &OwnedFd, name: &str) {
        if name.is_empty() || name.contains('/') || name == "." || name == ".." {
            return;
        }
        if let Ok(c_name) = CString::new(name) {
            // SAFETY: `dir_fd` is an open directory FD and `c_name` is a NUL-terminated child name.
            let _ = unsafe { libc::unlinkat(dir_fd.as_raw_fd(), c_name.as_ptr(), 0) };
        }
    }

    /// Atomically writes validated PNG bytes relative to `dir_fd` using `openat(O_EXCL|O_NOFOLLOW)`
    /// and `renameat` so parent directory substitution cannot redirect cache writes.
    pub(super) fn write_validated_png_at_fd(
        dir_fd: &OwnedFd,
        file_name: &str,
        png_bytes: &[u8],
    ) -> Option<()> {
        if !is_valid_bounded_png(png_bytes)
            || file_name.is_empty()
            || file_name.contains('/')
            || file_name == "."
            || file_name == ".."
        {
            return None;
        }
        let tmp_name = format!(".{file_name}.{}.tmp", uuid::Uuid::new_v4());
        let c_tmp = CString::new(tmp_name.as_str()).ok()?;
        let c_dest = CString::new(file_name).ok()?;
        // SAFETY: `dir_fd` is an open directory FD, `c_tmp` is NUL-terminated, and mode is passed for `O_CREAT`.
        let fd = unsafe {
            libc::openat(
                dir_fd.as_raw_fd(),
                c_tmp.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600u32,
            )
        };
        if fd < 0 {
            return None;
        }
        // SAFETY: `fd >= 0` is a newly created, uniquely owned regular file descriptor.
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        if file.write_all(png_bytes).is_err() || file.sync_all().is_err() {
            drop(file);
            unlink_child(dir_fd, &tmp_name);
            return None;
        }
        drop(file);
        // SAFETY: `dir_fd` is an open directory FD and both `c_tmp` and `c_dest` are valid NUL-terminated names.
        let rc = unsafe {
            libc::renameat(
                dir_fd.as_raw_fd(),
                c_tmp.as_ptr(),
                dir_fd.as_raw_fd(),
                c_dest.as_ptr(),
            )
        };
        if rc != 0 {
            unlink_child(dir_fd, &tmp_name);
            return None;
        }
        Some(())
    }

    /// Reads a single-segment regular file relative to `dir_fd` using `O_NOFOLLOW | O_NONBLOCK`.
    pub(super) fn read_child_file_bounded(
        dir_fd: &OwnedFd,
        name: &str,
        max_bytes: u64,
    ) -> Option<Vec<u8>> {
        if name.is_empty() || name.contains('/') || name == "." || name == ".." {
            return None;
        }
        let c_name = CString::new(name).ok()?;
        // SAFETY: `dir_fd` is an open directory FD and `c_name` is a NUL-terminated single-segment name.
        let fd = unsafe {
            libc::openat(
                dir_fd.as_raw_fd(),
                c_name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return None;
        }
        // SAFETY: `fd >= 0` is a newly opened, uniquely owned file descriptor.
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        read_bounded_open_file(file, max_bytes)
    }

    /// Enumerates child entry names strictly from an already-opened directory descriptor via
    /// `dup` + `fdopendir` + `readdir` (zero pathname resolution).
    pub(super) fn list_child_names_fd(dir_fd: &OwnedFd) -> Option<Vec<String>> {
        // SAFETY: `dir_fd` is a valid open directory FD.
        let dup_fd = unsafe { libc::dup(dir_fd.as_raw_fd()) };
        if dup_fd < 0 {
            return None;
        }
        // SAFETY: `dup_fd >= 0` is a uniquely owned duplicated directory FD transferred to `fdopendir`.
        let dirp = unsafe { libc::fdopendir(dup_fd) };
        if dirp.is_null() {
            // SAFETY: `fdopendir` failed so ownership of `dup_fd` remains with us and must be closed.
            unsafe { libc::close(dup_fd) };
            return None;
        }
        let mut names = Vec::new();
        loop {
            // SAFETY: `dirp` is a valid non-null `DIR*` exclusively owned by this function.
            let entry = unsafe { libc::readdir(dirp) };
            if entry.is_null() {
                break;
            }
            // SAFETY: `entry` is non-null and its `d_name` buffer is NUL-terminated until the next `readdir`/`closedir`.
            let c_name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            if let Ok(s) = c_name.to_str()
                && s != "."
                && s != ".."
            {
                names.push(s.to_owned());
            }
        }
        // SAFETY: `dirp` is closed exactly once here, also releasing `dup_fd`.
        unsafe { libc::closedir(dirp) };
        Some(names)
    }
}

/// Runs a bounded helper process using pure pipe stdin/stdout (zero filesystem paths or temp files).
/// A dedicated writer thread feeds stdin so a stalled helper never blocks the timeout watchdog;
/// killing the child immediately closes both pipes so the helper threads exit cleanly.
#[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
fn extract_macos_app_icon_png(app_bundle: &Path) -> Option<Vec<u8>> {
    // Pure-Rust PNG chunk extraction from `.icns` (zero temp files, zero `sips` path TOCTOU).
    // Legacy pre-PNG `.icns` bundles cleanly fall back to the launcher's deterministic tile badge.
    let bytes = read_macos_icns_bytes_safely(app_bundle)?;
    extract_png_from_icns(&bytes)
}

#[cfg(target_os = "windows")]
struct ComGuard(bool);

#[cfg(target_os = "windows")]
impl ComGuard {
    fn init() -> Self {
        use windows_sys::Win32::Foundation::{S_FALSE, S_OK};
        use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

        // SAFETY: Initializing COM on this background thread with null reserved pointer and valid COINIT flags.
        let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
        Self(hr == S_OK || hr == S_FALSE)
    }
}

#[cfg(target_os = "windows")]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Paired 1:1 with a successful `CoInitializeEx` on the same thread.
            unsafe {
                windows_sys::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn extract_windows_app_icon_png(app_path: &Path) -> Option<Vec<u8>> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, ReleaseDC,
    };
    use windows_sys::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};

    let _com = ComGuard::init();
    let wide: Vec<u16> = OsStr::new(app_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `SHFILEINFOW` is a plain Win32 C struct that accepts all-zero initialization.
    let mut shfi: SHFILEINFOW = unsafe { std::mem::zeroed() };
    // SAFETY: `wide` is NUL-terminated UTF-16 and `shfi` is writable with matching byte size.
    let ok = unsafe {
        SHGetFileInfoW(
            wide.as_ptr(),
            0,
            &mut shfi,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    if ok == 0 || shfi.hIcon.is_null() {
        return None;
    }

    // SAFETY: `ICONINFO` is a plain Win32 C struct that accepts all-zero initialization.
    let mut icon_info: ICONINFO = unsafe { std::mem::zeroed() };
    // SAFETY: `shfi.hIcon` is a valid HICON returned by `SHGetFileInfoW` and `icon_info` is writable.
    let got_info = unsafe { GetIconInfo(shfi.hIcon, &mut icon_info) };
    if got_info == 0 {
        // SAFETY: `shfi.hIcon` is owned by this function and not destroyed elsewhere.
        unsafe { DestroyIcon(shfi.hIcon) };
        return None;
    }

    let result = (|| {
        // SAFETY: Null HWND requests the screen DC, which is always paired with `ReleaseDC` below.
        let hdc = unsafe { GetDC(std::ptr::null_mut()) };
        if hdc.is_null() {
            return None;
        }
        let extracted = (|| {
            let read_top_down_bgra =
                |hbm: *mut core::ffi::c_void, width: u32, height: u32| -> Option<Vec<u8>> {
                    // SAFETY: `BITMAPINFO` is a plain Win32 C struct that accepts all-zero initialization.
                    let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
                    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                    bmi.bmiHeader.biWidth = width as i32;
                    bmi.bmiHeader.biHeight = -(height as i32);
                    bmi.bmiHeader.biPlanes = 1;
                    bmi.bmiHeader.biBitCount = 32;
                    bmi.bmiHeader.biCompression = BI_RGB;
                    let byte_len = (width as usize)
                        .checked_mul(height as usize)?
                        .checked_mul(4)?;
                    let mut buf = vec![0u8; byte_len];
                    // SAFETY: `hdc` and `hbm` are valid handles, and `buf` holds exactly `width * height * 4` bytes.
                    let lines = unsafe {
                        GetDIBits(
                            hdc,
                            hbm,
                            0,
                            height,
                            buf.as_mut_ptr().cast(),
                            &mut bmi,
                            DIB_RGB_COLORS,
                        )
                    };
                    (lines == height as i32).then_some(buf)
                };

            let (width, height, rgba) = if !icon_info.hbmColor.is_null() {
                // SAFETY: `BITMAP` is a plain Win32 C struct that accepts all-zero initialization.
                let mut bmp: BITMAP = unsafe { std::mem::zeroed() };
                // SAFETY: `icon_info.hbmColor` is a valid HBITMAP and `bmp` is writable with matching size.
                let got_obj = unsafe {
                    GetObjectW(
                        icon_info.hbmColor,
                        std::mem::size_of::<BITMAP>() as i32,
                        (&mut bmp as *mut BITMAP).cast(),
                    )
                };
                if got_obj == 0
                    || bmp.bmWidth <= 0
                    || bmp.bmHeight <= 0
                    || bmp.bmWidth as u32 > MAX_ICON_DIMENSION
                    || bmp.bmHeight as u32 > MAX_ICON_DIMENSION
                {
                    return None;
                }
                let width = bmp.bmWidth as u32;
                let height = bmp.bmHeight as u32;
                let color_bgra = read_top_down_bgra(icon_info.hbmColor, width, height)?;
                let mask_bgra = if !icon_info.hbmMask.is_null() {
                    read_top_down_bgra(icon_info.hbmMask, width, height)
                } else {
                    None
                };
                let rgba = bgra_and_mask_to_rgba(&color_bgra, mask_bgra.as_deref());
                (width, height, rgba)
            } else if !icon_info.hbmMask.is_null() {
                // SAFETY: `BITMAP` is a plain Win32 C struct that accepts all-zero initialization.
                let mut bmp: BITMAP = unsafe { std::mem::zeroed() };
                // SAFETY: `icon_info.hbmMask` is a valid HBITMAP and `bmp` is writable with matching size.
                let got_obj = unsafe {
                    GetObjectW(
                        icon_info.hbmMask,
                        std::mem::size_of::<BITMAP>() as i32,
                        (&mut bmp as *mut BITMAP).cast(),
                    )
                };
                if got_obj == 0
                    || bmp.bmWidth <= 0
                    || bmp.bmHeight < 2
                    || bmp.bmWidth as u32 > MAX_ICON_DIMENSION
                    || (bmp.bmHeight / 2) as u32 > MAX_ICON_DIMENSION
                {
                    return None;
                }
                let width = bmp.bmWidth as u32;
                let full_h = bmp.bmHeight as u32;
                let height = full_h / 2;
                let combined = read_top_down_bgra(icon_info.hbmMask, width, full_h)?;
                let half_bytes = (width as usize)
                    .checked_mul(height as usize)?
                    .checked_mul(4)?;
                let and_mask = &combined[..half_bytes];
                let xor_color = &combined[half_bytes..half_bytes * 2];
                let rgba = bgra_and_mask_to_rgba(xor_color, Some(and_mask));
                (width, height, rgba)
            } else {
                return None;
            };

            encode_rgba32_png(width, height, &rgba)
        })();
        // SAFETY: Releases the screen DC acquired via `GetDC(null)` above.
        unsafe { ReleaseDC(std::ptr::null_mut(), hdc) };
        extracted
    })();

    // SAFETY: Each non-null GDI/User handle returned by `GetIconInfo`/`SHGetFileInfoW` is freed exactly once.
    unsafe {
        if !icon_info.hbmColor.is_null() {
            DeleteObject(icon_info.hbmColor);
        }
        if !icon_info.hbmMask.is_null() {
            DeleteObject(icon_info.hbmMask);
        }
        DestroyIcon(shfi.hIcon);
    }
    result
}

/// Converts top-down 32-bit BGRA pixels (with optional Windows AND mask) into straight RGBA32.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn bgra_and_mask_to_rgba(color_bgra: &[u8], and_mask_bgra: Option<&[u8]>) -> Vec<u8> {
    let pixels = color_bgra.as_chunks::<4>().0;
    let has_alpha = pixels.iter().any(|px| px[3] != 0);
    let mut out = Vec::with_capacity(color_bgra.len());
    for (idx, px) in pixels.iter().enumerate() {
        let b = px[0];
        let g = px[1];
        let r = px[2];
        let a = if has_alpha {
            px[3]
        } else if let Some(mask) = and_mask_bgra {
            let off = idx * 4;
            if mask.get(off).copied().unwrap_or(0) != 0 {
                0
            } else {
                255
            }
        } else {
            255
        };
        out.extend_from_slice(&[r, g, b, a]);
    }
    out
}

/// Pure-Rust lossless uncompressed RGBA32 PNG encoder (RFC 2083 + RFC 1950 stored deflate blocks).
#[cfg(any(target_os = "windows", test))]
pub(crate) fn encode_rgba32_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    if width == 0
        || height == 0
        || width > MAX_ICON_DIMENSION
        || height > MAX_ICON_DIMENSION
        || rgba.len()
            != (width as usize)
                .checked_mul(height as usize)?
                .checked_mul(4)?
    {
        return None;
    }

    let stride = (width as usize) * 4;
    let mut raw_scanlines = Vec::with_capacity((stride + 1) * (height as usize));
    for row in rgba.chunks_exact(stride) {
        raw_scanlines.push(0u8);
        raw_scanlines.extend_from_slice(row);
    }

    let mut zlib = Vec::with_capacity(raw_scanlines.len() + 64);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut pos = 0usize;
    while pos < raw_scanlines.len() {
        let take = (raw_scanlines.len() - pos).min(65_535);
        let is_final = pos + take == raw_scanlines.len();
        zlib.push(u8::from(is_final));
        let len = take as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw_scanlines[pos..pos + take]);
        pos += take;
    }
    zlib.extend_from_slice(&adler32(&raw_scanlines).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8);
    ihdr.push(6);
    ihdr.push(0);
    ihdr.push(0);
    ihdr.push(0);
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    Some(png)
}

#[cfg(any(target_os = "windows", test))]
fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc = 0xffff_ffffu32;
    crc = crc32_update(crc, chunk_type);
    crc = crc32_update(crc, data);
    out.extend_from_slice(&(!crc).to_be_bytes());
}

#[cfg(any(target_os = "windows", test))]
fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

#[cfg(any(target_os = "windows", test))]
fn adler32(bytes: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in bytes {
        a = (a + u32::from(byte)) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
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

#[cfg(test)]
mod tests {
    use super::*;

    fn make_icns(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        for (tag, payload) in chunks {
            let len = (8 + payload.len()) as u32;
            body.extend_from_slice(*tag);
            body.extend_from_slice(&len.to_be_bytes());
            body.extend_from_slice(payload);
        }
        let total = (8 + body.len()) as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(b"icns");
        out.extend_from_slice(&total.to_be_bytes());
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn icns_png_extractor_prefers_valid_128px_chunk_and_rejects_corrupt_or_oversized() {
        let valid_64 = encode_rgba32_png(64, 64, &vec![0xffu8; 64 * 64 * 4]).unwrap();
        let valid_128 = encode_rgba32_png(128, 128, &vec![0x80u8; 128 * 128 * 4]).unwrap();
        let fake_sig_only = b"\x89PNG\r\n\x1a\nTRUNCATED";

        let icns = make_icns(&[
            (b"ic07", fake_sig_only),
            (b"ic12", &valid_64),
            (b"ic08", &valid_128),
        ]);
        assert_eq!(extract_png_from_icns(&icns), Some(valid_128));
        assert_eq!(extract_png_from_icns(b"bad"), None);
    }

    #[test]
    fn rgba_png_encoder_preserves_alpha_and_and_mask_transparency() {
        let color_bgra = vec![
            0, 0, 255, 0, // (0,0) red
            99, 99, 99, 0, // (1,0) masked out
            0, 255, 0, 0, // (0,1) green
            255, 0, 0, 0, // (1,1) blue
        ];
        let and_mask = vec![
            0, 0, 0, 0, // opaque
            255, 255, 255, 0, // transparent
            0, 0, 0, 0, // opaque
            0, 0, 0, 0, // opaque
        ];
        let rgba = bgra_and_mask_to_rgba(&color_bgra, Some(&and_mask));
        assert_eq!(&rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(rgba[7], 0);
        assert_eq!(&rgba[8..12], &[0, 255, 0, 255]);
        assert_eq!(&rgba[12..16], &[0, 0, 255, 255]);

        let png = encode_rgba32_png(2, 2, &rgba).expect("encode valid png");
        assert!(is_valid_bounded_png(&png));
        let img = gpui::Image::from_bytes(gpui::ImageFormat::Png, png);
        let decoded = img
            .to_image_data(gpui::SvgRenderer::new(std::sync::Arc::new(())))
            .unwrap();
        assert_eq!(
            decoded.size(0),
            gpui::size(gpui::DevicePixels(2), gpui::DevicePixels(2))
        );
    }

    #[test]
    fn replacing_one_icon_keeps_assets_shared_by_other_paths() {
        let mut cache = IconMemoryCache::default();
        let now = Instant::now();
        let icon = |channel| {
            Arc::new(Image::from_bytes(
                ImageFormat::Png,
                encode_rgba32_png(2, 2, &[channel; 16]).unwrap(),
            ))
        };
        cache.insert("a".into(), Some(icon(255)), now);
        cache.insert("b".into(), Some(icon(255)), now);
        let old = cache.insert("a".into(), Some(icon(128)), now);
        assert_eq!(old.len(), 1);
        assert!(cache.contains_image(&old[0]));
        let last = cache.insert("b".into(), None, now);
        assert_eq!(last, old);
        assert!(!cache.contains_image(&old[0]));
    }

    #[test]
    fn memory_cache_enforces_lru_eviction_and_negative_ttl() {
        let mut cache = IconMemoryCache::default();
        let t0 = Instant::now();
        cache.insert("neg".into(), None, t0);
        assert!(!cache.needs_load("neg", t0 + Duration::from_secs(5)));
        assert!(cache.needs_load("neg", t0 + NEGATIVE_CACHE_TTL));

        let sample_png = encode_rgba32_png(2, 2, &[255u8; 16]).unwrap();
        let mut total_evicted = 0;
        for i in 0..(MAX_MEMORY_CACHE_ENTRIES + 5) {
            let img = Arc::new(Image::from_bytes(ImageFormat::Png, sample_png.clone()));
            let ev = cache.insert(format!("app-{i}"), Some(img), t0);
            total_evicted += ev.len();
        }
        assert!(total_evicted >= 4);
        assert!(!cache.clear().is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_cache_dir_fd_rejects_symlinked_ancestor_and_enumerates_via_fd() {
        let dir = tempfile::tempdir().unwrap();
        let real_cache = dir.path().join("profile").join("cache");
        let fd = open_icon_cache_dir_fd(&real_cache).expect("clean cache dir opens via fd chain");
        let png = encode_rgba32_png(2, 2, &[255u8; 16]).unwrap();
        macos_bundle::write_validated_png_at_fd(&fd, "sample.png", &png).unwrap();
        let names = macos_bundle::list_child_names_fd(&fd).unwrap();
        assert!(names.iter().any(|n| n == "sample.png"));

        // Replace an ancestor directory with a symlink and verify traversal is rejected.
        let target_dir = dir.path().join("outside");
        fs::create_dir_all(&target_dir).unwrap();
        let sym_profile = dir.path().join("sym-profile");
        std::os::unix::fs::symlink(&target_dir, &sym_profile).unwrap();
        assert!(open_icon_cache_dir_fd(&sym_profile.join("cache")).is_none());
    }
}
