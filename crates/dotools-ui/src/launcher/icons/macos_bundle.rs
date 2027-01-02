//! Pinned file descriptor traversal and atomic icon cache writes on macOS.
use super::{is_valid_bounded_png, read_bounded_open_file};
use std::ffi::{CStr, CString};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Component;
use std::path::Path;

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

#[cfg(test)]
mod tests {
    use super::super::{codec::encode_rgba32_png, open_icon_cache_dir_fd};
    use super::*;
    use std::fs;

    #[test]
    fn macos_cache_dir_fd_rejects_symlinked_ancestor_and_enumerates_via_fd() {
        let dir = tempfile::tempdir().unwrap();
        let real_cache = dir.path().join("profile").join("cache");
        let fd = open_icon_cache_dir_fd(&real_cache).expect("clean cache dir opens via fd chain");
        let png = encode_rgba32_png(2, 2, &[255u8; 16]).unwrap();
        write_validated_png_at_fd(&fd, "sample.png", &png).unwrap();
        let names = list_child_names_fd(&fd).unwrap();
        assert!(names.iter().any(|n| n == "sample.png"));

        // Replace an ancestor directory with a symlink and verify traversal is rejected.
        let target_dir = dir.path().join("outside");
        fs::create_dir_all(&target_dir).unwrap();
        let sym_profile = dir.path().join("sym-profile");
        std::os::unix::fs::symlink(&target_dir, &sym_profile).unwrap();
        assert!(open_icon_cache_dir_fd(&sym_profile.join("cache")).is_none());
    }
}
