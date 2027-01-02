use dotools_protocol::{DomainError, DomainResult, ErrorCode};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM},
    UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_RESTORE,
        SetForegroundWindow, ShowWindowAsync,
    },
};

struct Lookup<'a> {
    path: &'a str,
    window: Option<HWND>,
}

fn same_executable(path: &str, candidate: &str) -> bool {
    let normalize = |s: &str| {
        s.trim_start_matches(r"\\?\")
            .replace('/', "\\")
            .to_lowercase()
    };
    normalize(path) == normalize(candidate)
}

unsafe extern "system" fn check_window(hwnd: HWND, param: LPARAM) -> i32 {
    // SAFETY: EnumWindows invokes this callback synchronously on this thread,
    // with the same pointer to the stack-local Lookup supplied in find().
    let lookup = unsafe { &mut *(param as *mut Lookup<'_>) };
    let mut pid = 0;
    // SAFETY: hwnd comes from EnumWindows, and pid is writable for this call.
    if unsafe { IsWindowVisible(hwnd) } != 0
        && unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } != 0
        && let Some(candidate) = crate::windows::process_image_path(pid)
        && same_executable(lookup.path, &candidate)
    {
        lookup.window = Some(hwnd);
        return 0;
    }
    1
}

pub(super) fn find(path: &str) -> DomainResult<Option<HWND>> {
    let mut lookup = Lookup { path, window: None };
    // SAFETY: the callback only borrows lookup until EnumWindows returns.
    let ok = unsafe {
        EnumWindows(
            Some(check_window),
            (&mut lookup as *mut Lookup<'_>) as LPARAM,
        )
    };
    if ok == 0 && lookup.window.is_none() {
        return Err(DomainError::new(
            ErrorCode::Internal,
            "could not enumerate application windows",
        ));
    }
    Ok(lookup.window)
}

pub(super) fn focus(path: &str) -> DomainResult<bool> {
    let Some(hwnd) = find(path)? else {
        return Ok(false);
    };
    // SAFETY: hwnd identifies the selected top-level window. If it was closed
    // after enumeration, these functions fail without dereferencing it here.
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindowAsync(hwnd, SW_RESTORE);
        }
        Ok(SetForegroundWindow(hwnd) != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_probe_finds_an_offscreen_application_window_without_activating_it() {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
            WS_VISIBLE,
        };

        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let current = std::env::current_exe().unwrap();
        // SAFETY: STATIC is a system class, its name is NUL-terminated and
        // valid for this call. No menu, parent or extra parameters are used.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class.as_ptr(),
                null(),
                WS_VISIBLE | WS_POPUP,
                -32000,
                -32000,
                1,
                1,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        assert!(!hwnd.is_null(), "{}", std::io::Error::last_os_error());
        let found = find(current.to_str().unwrap());
        // SAFETY: this test created the window on the current thread.
        unsafe {
            DestroyWindow(hwnd);
        }
        assert_eq!(found.unwrap(), Some(hwnd));
    }

    #[test]
    fn foreground_target_uses_the_full_executable_path() {
        assert!(same_executable(
            r"\\?\C:\Tools\Notes.exe",
            "C:/tools/NOTES.exe"
        ));
        assert!(!same_executable(
            r"C:\Tools\Notes.exe",
            r"D:\Other\Notes.exe"
        ));
        assert!(!same_executable("Notes", r"C:\Tools\Notes.exe"));
        let current = std::env::current_exe().unwrap();
        let image = crate::windows::process_image_path(std::process::id()).unwrap();
        assert!(same_executable(current.to_str().unwrap(), &image));
        assert!(
            find(r"C:\__dotools_missing_app_31b08f\test.exe")
                .unwrap()
                .is_none()
        );
    }
}
