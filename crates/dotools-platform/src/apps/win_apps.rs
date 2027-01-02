use dotools_protocol::{DomainError, DomainResult, ErrorCode};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM},
    UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible, SW_RESTORE, SetForegroundWindow, ShowWindowAsync,
    },
};

enum Target<'a> {
    Executable(&'a str),
    Window(&'a str),
}

struct Lookup<'a> {
    target: Target<'a>,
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

fn matches_window(hwnd: HWND, target: &Target<'_>) -> bool {
    let mut pid = 0;
    // SAFETY: all HWND values come from EnumWindows; pid is writable.
    if unsafe { IsWindowVisible(hwnd) } == 0
        // SAFETY: EnumWindows supplied hwnd and pid is a writable stack variable.
        || unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } == 0
    {
        return false;
    }
    if let Target::Window(needle) = target {
        // SAFETY: querying the enumerated handle does not take ownership.
        if unsafe { IsIconic(hwnd) } != 0 {
            return false;
        }
        // SAFETY: The enumerated HWND is borrowed. A closed window gives a zero length.
        let len = unsafe { GetWindowTextLengthW(hwnd) }.clamp(0, 32767);
        if len > 0 {
            let mut text = vec![0u16; len as usize + 1];
            // SAFETY: the UTF-16 buffer includes space for the terminator.
            let copied = unsafe { GetWindowTextW(hwnd, text.as_mut_ptr(), len + 1) };
            if copied > 0
                && String::from_utf16_lossy(&text[..copied as usize])
                    .to_lowercase()
                    .contains(*needle)
            {
                return true;
            }
        }
    }
    let Some(candidate) = crate::windows::process_image_path(pid) else {
        return false;
    };
    match target {
        Target::Executable(path) => same_executable(path, &candidate),
        Target::Window(needle) => {
            let path = std::path::Path::new(&candidate);
            same_executable(needle, &candidate)
                || [path.file_name(), path.file_stem()]
                    .into_iter()
                    .flatten()
                    .any(|name| name.to_string_lossy().to_lowercase() == *needle)
        }
    }
}

unsafe extern "system" fn check_window(hwnd: HWND, param: LPARAM) -> i32 {
    // SAFETY: EnumWindows invokes this callback synchronously on this thread,
    // with the same pointer to the stack-local Lookup supplied in find().
    let lookup = unsafe { &mut *(param as *mut Lookup<'_>) };
    if matches_window(hwnd, &lookup.target) {
        lookup.window = Some(hwnd);
        return 0;
    }
    1
}

pub(super) fn find(path: &str) -> DomainResult<Option<HWND>> {
    enumerate(Target::Executable(path))
}

pub(super) fn has_window(needle: &str) -> DomainResult<bool> {
    Ok(enumerate(Target::Window(&needle.to_lowercase()))?.is_some())
}

fn enumerate(target: Target<'_>) -> DomainResult<Option<HWND>> {
    let mut lookup = Lookup {
        target,
        window: None,
    };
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
            CreateWindowExW, DestroyWindow, SW_HIDE, ShowWindow, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
        };

        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let label = format!("窗口检查-{}", uuid::Uuid::new_v4());
        let title: Vec<u16> = format!("项目 · {label}\0").encode_utf16().collect();
        let current = std::env::current_exe().unwrap();
        // SAFETY: STATIC is a system class, its name is NUL-terminated and
        // valid for this call. No menu, parent or extra parameters are used.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class.as_ptr(),
                title.as_ptr(),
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
        let by_title = super::super::is_window_or_app_running(&label);
        let by_name = has_window(current.file_stem().unwrap().to_str().unwrap());
        // SAFETY: the window is still valid and owned by this test thread.
        unsafe {
            ShowWindow(hwnd, SW_HIDE);
        }
        let hidden = has_window(&label);
        // SAFETY: this test created the window on the current thread.
        unsafe {
            DestroyWindow(hwnd);
        }
        assert_eq!(found.unwrap(), Some(hwnd));
        assert!(by_title.unwrap());
        assert!(by_name.unwrap());
        assert!(!hidden.unwrap());
        assert!(!has_window(&label).unwrap());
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
