//! Place the launcher horizontally centered in the upper third of the screen
//! under the pointer (like Spotlight / Raycast / uTools), and keep its top edge
//! anchored as content height grows or shrinks downward. Windows reports
//! physical monitor rectangles (Y downward), while AppKit screen and window
//! frames are in points (Y upward).

#[cfg(any(windows, target_os = "macos", test))]
const TOP_MARGIN_RATIO: f64 = 0.20;

#[cfg(any(windows, target_os = "macos", test))]
const MAX_LAUNCHER_HEIGHT: f64 = 480.0;

#[cfg(any(windows, target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[cfg(any(windows, target_os = "macos", test))]
fn placed_upper_center(
    work: Rect,
    width: f64,
    height: f64,
    scale: f64,
    max_target_height: f64,
    y_up: bool,
) -> Rect {
    let width = (width * scale).round().min(work.width);
    let height = (height * scale).round().min(work.height);
    let reserved_height = height.max(max_target_height.round()).min(work.height);
    let top_margin = (work.height * TOP_MARGIN_RATIO)
        .round()
        .min((work.height - reserved_height).max(0.0));
    let x = work.x + ((work.width - width) / 2.).round();
    let y = if y_up {
        work.y + (work.height - top_margin - height).max(0.0)
    } else {
        work.y + top_margin
    };
    Rect {
        x,
        y,
        width,
        height,
    }
}

#[cfg(any(target_os = "macos", test))]
fn resized_keeping_top_y_up(frame: Rect, work: Rect, new_width: f64, new_height: f64) -> Rect {
    let width = new_width.round().min(work.width);
    let height = new_height.round().min(work.height);
    let old_top = frame.y + frame.height;
    let max_y = work.y + (work.height - height).max(0.0);
    let y = (old_top - height).clamp(work.y, max_y);
    let max_x = work.x + (work.width - width).max(0.0);
    let x = frame.x.clamp(work.x, max_x);
    Rect {
        x,
        y,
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
        let max_target_height = MAX_LAUNCHER_HEIGHT * f64::from(dpi) / 96.0;
        let target = placed_upper_center(
            Rect {
                x: work.left.into(),
                y: work.top.into(),
                width: (work.right - work.left).into(),
                height: (work.bottom - work.top).into(),
            },
            (frame.right - frame.left).into(),
            (frame.bottom - frame.top).into(),
            f64::from(dpi) / f64::from(source_dpi),
            max_target_height,
            false,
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
        let rect = placed_upper_center(
            Rect {
                x: work.origin.x,
                y: work.origin.y,
                width: work.size.width,
                height: work.size.height,
            },
            size.width,
            size.height,
            1.,
            MAX_LAUNCHER_HEIGHT,
            true,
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

#[cfg(target_os = "macos")]
pub(super) fn resize_window_keeping_top(
    view: &objc2_app_kit::NSView,
    new_width: f64,
    new_height: f64,
) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSScreen;
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(window) = view.window() else {
        return;
    };
    let frame = window.frame();
    let screen = window.screen().or_else(|| NSScreen::mainScreen(mtm));
    let work = screen
        .map(|s| {
            let f = s.visibleFrame();
            Rect {
                x: f.origin.x,
                y: f.origin.y,
                width: f.size.width,
                height: f.size.height,
            }
        })
        .unwrap_or(Rect {
            x: frame.origin.x,
            y: frame.origin.y,
            width: frame.size.width.max(new_width),
            height: frame.size.height.max(new_height),
        });
    let rect = resized_keeping_top_y_up(
        Rect {
            x: frame.origin.x,
            y: frame.origin.y,
            width: frame.size.width,
            height: frame.size.height,
        },
        work,
        new_width,
        new_height,
    );
    window.setFrame_display(
        NSRect::new(
            NSPoint::new(rect.x, rect.y),
            NSSize::new(rect.width, rect.height),
        ),
        window.isVisible(),
    );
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
        // Upper-third placement anchors the top edge at 20% of work height.
        assert_eq!(
            placed_upper_center(display, 720., 480., 1.5, 480. * 1.5, false),
            Rect {
                x: -1820.,
                y: -40.,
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
            placed_upper_center(primary, 1080., 720., 1. / 1.5, 480., false),
            Rect {
                x: 600.,
                y: 208.,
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
        // AppKit Y grows upward: top of visibleFrame is 880, 20% margin = 160,
        // so the window's top edge sits at 720 regardless of height (480 or 220).
        let full = placed_upper_center(visible, 720., 480., 1., MAX_LAUNCHER_HEIGHT, true);
        assert_eq!(
            full,
            Rect {
                x: 1720.,
                y: 240.,
                width: 720.,
                height: 480.
            }
        );
        let compact = placed_upper_center(visible, 720., 220., 1., MAX_LAUNCHER_HEIGHT, true);
        assert_eq!(compact.x, full.x);
        assert_eq!(compact.y + compact.height, full.y + full.height);

        let tiny = Rect {
            width: 650.,
            height: 375.,
            ..visible
        };
        assert_eq!(
            placed_upper_center(tiny, 720., 480., 1., MAX_LAUNCHER_HEIGHT, true),
            tiny
        );
    }

    #[test]
    fn macos_resize_keeps_top_edge_anchored_while_growing_downward() {
        let work = Rect {
            x: 0.,
            y: 80.,
            width: 1440.,
            height: 800.,
        };
        let compact = placed_upper_center(work, 720., 220., 1., MAX_LAUNCHER_HEIGHT, true);
        let expanded = resized_keeping_top_y_up(compact, work, 720., 480.);
        assert_eq!(expanded.x, compact.x);
        assert_eq!(expanded.y + expanded.height, compact.y + compact.height);
        assert_eq!(expanded.height, 480.);

        // If dragged near the bottom, expanding clamps cleanly above the Dock.
        let low = Rect {
            x: 360.,
            y: 90.,
            width: 720.,
            height: 220.,
        };
        let clamped = resized_keeping_top_y_up(low, work, 720., 480.);
        assert_eq!(clamped.y, work.y);
        assert_eq!(clamped.height, 480.);
    }
}
