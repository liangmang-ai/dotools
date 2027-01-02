//! Place the launcher on the screen under the pointer. Windows reports physical
//! monitor rectangles, while AppKit's screen and window frames are both in points.

#[cfg(any(windows, target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[cfg(any(windows, target_os = "macos", test))]
fn centered(work: Rect, width: f64, height: f64, scale: f64) -> Rect {
    let width = (width * scale).round().min(work.width);
    let height = (height * scale).round().min(work.height);
    Rect {
        x: work.x + ((work.width - width) / 2.).round(),
        y: work.y + ((work.height - height) / 2.).round(),
        width,
        height,
    }
}

#[cfg(windows)]
pub(super) fn center_window(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::{
        Foundation::{POINT, RECT},
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
        UI::{
            HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
            WindowsAndMessaging::{
                GetCursorPos, GetWindowRect, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
            },
        },
    };

    // SAFETY: the caller holds a borrowed GPUI handle throughout. All out
    // parameters point to initialized stack values and are checked before use.
    unsafe {
        let mut point = POINT::default();
        let mut frame = RECT::default();
        if GetCursorPos(&mut point) == 0 || GetWindowRect(hwnd, &mut frame) == 0 {
            return;
        }
        let display = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if display.is_null() || GetMonitorInfoW(display, &mut info) == 0 {
            return;
        }
        let source_dpi = GetDpiForWindow(hwnd);
        let (mut dpi, mut vertical) = (0, 0);
        if source_dpi == 0
            || GetDpiForMonitor(display, MDT_EFFECTIVE_DPI, &mut dpi, &mut vertical) < 0
            || dpi == 0
        {
            return;
        }
        let work = info.rcWork;
        let target = centered(
            Rect {
                x: work.left.into(),
                y: work.top.into(),
                width: (work.right - work.left).into(),
                height: (work.bottom - work.top).into(),
            },
            (frame.right - frame.left).into(),
            (frame.bottom - frame.top).into(),
            f64::from(dpi) / f64::from(source_dpi),
        );
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            target.x as i32,
            target.y as i32,
            target.width as i32,
            target.height as i32,
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }
}

#[cfg(target_os = "macos")]
pub(super) fn center_window(view: &objc2_app_kit::NSView) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSEvent, NSScreen};
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(window) = view.window() else {
        return;
    };
    let pointer = NSEvent::mouseLocation();
    let screen = NSScreen::screens(mtm)
        .iter()
        .find(|screen| {
            let f = screen.frame();
            pointer.x >= f.origin.x
                && pointer.x < f.origin.x + f.size.width
                && pointer.y >= f.origin.y
                && pointer.y < f.origin.y + f.size.height
        })
        .or_else(|| NSScreen::mainScreen(mtm));
    if let Some(screen) = screen {
        let work = screen.visibleFrame();
        let size = window.frame().size;
        let rect = centered(
            Rect {
                x: work.origin.x,
                y: work.origin.y,
                width: work.size.width,
                height: work.size.height,
            },
            size.width,
            size.height,
            1.,
        );
        window.setFrame_display(
            NSRect::new(
                NSPoint::new(rect.x, rect.y),
                NSSize::new(rect.width, rect.height),
            ),
            true,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centers_in_the_target_work_area_including_negative_monitor_origins() {
        let display = Rect {
            x: -2560.,
            y: -320.,
            width: 2560.,
            height: 1400.,
        };
        // Move from 100% scaling to 150%; taskbar already excluded by rcWork.
        assert_eq!(
            centered(display, 720., 480., 1.5),
            Rect {
                x: -1820.,
                y: 20.,
                width: 1080.,
                height: 720.
            }
        );
        let primary = Rect {
            x: 0.,
            y: 0.,
            width: 1920.,
            height: 1040.,
        };
        assert_eq!(
            centered(primary, 1080., 720., 1. / 1.5),
            Rect {
                x: 600.,
                y: 280.,
                width: 720.,
                height: 480.
            }
        );
    }

    #[test]
    fn centers_appkit_points_without_double_scaling_and_fits_small_displays() {
        let visible = Rect {
            x: 1440.,
            y: 80.,
            width: 1280.,
            height: 800.,
        };
        assert_eq!(
            centered(visible, 720., 480., 1.),
            Rect {
                x: 1720.,
                y: 240.,
                width: 720.,
                height: 480.
            }
        );
        let tiny = Rect {
            width: 650.,
            height: 375.,
            ..visible
        };
        assert_eq!(centered(tiny, 720., 480., 1.), tiny);
    }
}
