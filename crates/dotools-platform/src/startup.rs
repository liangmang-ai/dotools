/// Called on the GUI main thread, including when GPUI could not start.
pub fn show_startup_error(details: &str) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        let title = windows_sys::w!("DoTools 启动失败");
        let message: Vec<_> = details.encode_utf16().chain([0]).collect();
        // SAFETY: both strings are NUL-terminated and live until the dialog closes.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                message.as_ptr(),
                title,
                MB_ICONERROR | MB_OK,
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSAlert, NSApplication};
        use objc2_foundation::NSString;
        if let Some(mtm) = MainThreadMarker::new() {
            NSApplication::sharedApplication(mtm);
            let alert = NSAlert::new(mtm);
            alert.setMessageText(&NSString::from_str("DoTools 启动失败"));
            alert.setInformativeText(&NSString::from_str(details));
            alert.runModal();
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = details;
}
