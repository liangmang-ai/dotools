#![cfg(windows)]

use std::ptr::null_mut;
use windows_sys::Win32::UI::Shell::ExtractIconExW;

#[test]
fn both_portable_binaries_have_embedded_icons() {
    for path in [
        env!("CARGO_BIN_EXE_dotools"),
        env!("CARGO_BIN_EXE_dotools-plugin-worker"),
    ] {
        let name: Vec<u16> = path.encode_utf16().chain([0]).collect();
        // SAFETY: the UTF-16 string remains alive through this synchronous
        // count-only call. No icon handles are allocated for index -1.
        let count = unsafe { ExtractIconExW(name.as_ptr(), -1, null_mut(), null_mut(), 0) };
        assert!(count > 0 && count != u32::MAX, "missing icon in {path}");
    }
}
