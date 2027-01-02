//! Extract application icons from the Windows shell and release native handles.
use super::{
    MAX_ICON_DIMENSION,
    codec::{bgra_and_mask_to_rgba, encode_rgba32_png},
};
use std::path::Path;

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        use windows_sys::Win32::Foundation::{S_FALSE, S_OK};
        use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

        // SAFETY: Initializing COM on this background thread with null reserved pointer and valid COINIT flags.
        let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
        Self(hr == S_OK || hr == S_FALSE)
    }
}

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

pub(super) fn extract_windows_app_icon_png(app_path: &Path) -> Option<Vec<u8>> {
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
