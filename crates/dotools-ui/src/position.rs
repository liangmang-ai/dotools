//! Place the launcher on the screen under the pointer. Windows reports physical
//! monitor rectangles, while AppKit's screen and window frames are both in points.

pub(super) const MAX_HEIGHT: f32 = 480.;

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
    // Reserve room for the full results list, even when opening on the short
    // empty home page. A shorter window must not move the search field down.
    let reserved = (f64::from(MAX_HEIGHT) * scale)
        .round()
        .max(height)
        .min(work.height);
    let top = (work.height * 0.2).round().min(work.height - reserved);
    Rect {
        x: work.x + ((work.width - width) / 2.).round(),
        y: work.y + top,
        width,
        height,
    }
}

#[cfg(any(target_os = "macos", test))]
fn appkit_frame(work: Rect, width: f64, height: f64) -> Rect {
    // AppKit's y axis points up. Mirror the offset within the visible frame,
    // not within the primary display, which may be on a different desktop.
    let frame = centered(work, width, height, 1.);
    let top = work.y + work.height - (frame.y - work.y);
    Rect {
        y: top - frame.height,
        ..frame
    }
}

#[cfg(any(target_os = "macos", test))]
fn appkit_resize(frame: Rect, desired: f64, bottom: f64) -> Rect {
    let top = frame.y + frame.height;
    let height = desired.min((top - bottom).max(1.));
    Rect {
        y: top - height,
        height,
        ..frame
    }
}

#[cfg(any(windows, test))]
fn windows_frame(work: Rect, width: f64, height: f64, source_dpi: u32, dpi: u32) -> Rect {
    // The old window dimensions are physical pixels on its source screen.
    // The 480-point expansion allowance uses only the destination DPI.
    let source_scale = f64::from(source_dpi) / 96.;
    centered(
        work,
        width / source_scale,
        height / source_scale,
        f64::from(dpi) / 96.,
    )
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
        let target = windows_frame(
            Rect {
                x: work.left.into(),
                y: work.top.into(),
                width: (work.right - work.left).into(),
                height: (work.bottom - work.top).into(),
            },
            (frame.right - frame.left).into(),
            (frame.bottom - frame.top).into(),
            source_dpi,
            dpi,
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
        let rect = appkit_frame(
            Rect {
                x: work.origin.x,
                y: work.origin.y,
                width: work.size.width,
                height: work.size.height,
            },
            size.width,
            size.height,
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

/// Change both the frame origin and size in one operation. GPUI's macOS
/// resize queues setContentSize separately, so adjusting the origin after
/// calling it would expose a frame at the previous bottom edge.
#[cfg(target_os = "macos")]
pub(super) fn resize_window(window: &mut gpui::Window, height: f32, cx: &mut gpui::App) {
    use objc2_app_kit::NSView;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    if let Ok(handle) = HasWindowHandle::window_handle(&*window)
        && let RawWindowHandle::AppKit(app) = handle.as_raw()
    {
        // SAFETY: the view belongs to the live GPUI window on the main thread.
        let view = unsafe { app.ns_view.cast::<NSView>().as_ref() };
        if let Some(panel) = view.window() {
            let old = panel.frame();
            let bottom = panel
                .screen()
                .map_or(f64::NEG_INFINITY, |s| s.visibleFrame().origin.y);
            let rect = appkit_resize(
                Rect {
                    x: old.origin.x,
                    y: old.origin.y,
                    width: old.size.width,
                    height: old.size.height,
                },
                f64::from(height),
                bottom,
            );
            let frame = NSRect::new(
                NSPoint::new(rect.x, rect.y),
                NSSize::new(rect.width, rect.height),
            );
            if frame != old {
                panel.setFrame_display(frame, true);
                window.bounds_changed(cx);
            }
            return;
        }
    }
    // The GPUI test platform has no native panel.
    window.resize(gpui::size(gpui::px(720.), gpui::px(height)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_offset_reserves_space_for_expansion_on_short_screens() {
        let work = Rect {
            x: 0.,
            y: -10.,
            width: 960.,
            height: 540.,
        };
        for height in [148., 240., 480.] {
            let frame = centered(work, 720., height, 1.);
            assert_eq!(frame.x, 120.);
            assert_eq!(frame.y, 50.);
        }
    }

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
            windows_frame(display, 720., 480., 96, 144),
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
            windows_frame(primary, 1080., 720., 144, 96),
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
        assert_eq!(
            appkit_frame(visible, 720., 480.),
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
        assert_eq!(appkit_frame(tiny, 720., 480.), tiny);
    }

    #[test]
    fn appkit_expands_down_from_the_same_top_on_a_lower_display() {
        let work = Rect {
            x: -1440.,
            y: -1040.,
            width: 1440.,
            height: 1000.,
        };
        let mut frame = appkit_frame(work, 720., 148.);
        for height in [148., 480., 212., 480., 148.] {
            frame = appkit_resize(frame, height, work.y);
            assert_eq!(frame, appkit_frame(work, 720., height));
            assert_eq!(frame.y + frame.height, -240.);
            assert_eq!(frame.x, -1080.);
        }
        let small = Rect {
            height: 360.,
            ..work
        };
        let short = appkit_frame(small, 720., 148.);
        assert_eq!(
            appkit_resize(short, 480., small.y),
            appkit_frame(small, 720., 480.)
        );
    }
}
