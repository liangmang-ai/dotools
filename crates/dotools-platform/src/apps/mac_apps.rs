//! Compare AppKit application metadata literally. Never interpret workflow
//! text as a process-query option, a regular expression or a command line.
use std::path::Path;

fn matches(needle: &str, pid: i32, name: &str, bundle_id: &str, bundle_path: &str) -> bool {
    if pid <= 0 || pid as u32 == std::process::id() || needle.is_empty() {
        return false;
    }
    if Path::new(needle).is_absolute() {
        return Path::new(needle) == Path::new(bundle_path);
    }
    let stem = Path::new(bundle_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    [name, bundle_id, stem]
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(needle))
}

#[cfg(target_os = "macos")]
pub(super) fn find(
    needle: &str,
) -> Option<objc2::rc::Retained<objc2_app_kit::NSRunningApplication>> {
    let apps = objc2_app_kit::NSWorkspace::sharedWorkspace().runningApplications();
    (0..apps.count())
        .map(|index| apps.objectAtIndex(index))
        .find(|app| {
            !app.isTerminated()
                && matches(
                    needle,
                    app.processIdentifier(),
                    &app.localizedName()
                        .map(|s| s.to_string())
                        .unwrap_or_default(),
                    &app.bundleIdentifier()
                        .map(|s| s.to_string())
                        .unwrap_or_default(),
                    &app.bundleURL()
                        .and_then(|url| url.path())
                        .map(|s| s.to_string())
                        .unwrap_or_default(),
                )
        })
}

#[cfg(target_os = "macos")]
pub(super) fn has_window(needle: &str) -> bool {
    use core_foundation::{base::TCFType, number::CFNumber, string::CFString};
    use core_graphics::window::*;
    let Some(windows) = create_window_list(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
        kCGNullWindowID,
    )
    .and_then(create_description_from_array) else {
        return false;
    };
    let app_pid = find(needle).map(|app| app.processIdentifier());
    let require_owner = Path::new(needle).is_absolute();
    let needle = needle.to_lowercase();
    // SAFETY: CoreGraphics exports these non-null CFString constants for
    // CGWindow dictionaries. The get rule retains them for this lookup.
    let (pid_key, owner_key, title_key, layer_key, alpha_key) = unsafe {
        (
            CFString::wrap_under_get_rule(kCGWindowOwnerPID),
            CFString::wrap_under_get_rule(kCGWindowOwnerName),
            CFString::wrap_under_get_rule(kCGWindowName),
            CFString::wrap_under_get_rule(kCGWindowLayer),
            CFString::wrap_under_get_rule(kCGWindowAlpha),
        )
    };
    windows.iter().any(|window| {
        let number = |key: &CFString| window.find(key)?.downcast::<CFNumber>();
        let text = |key: &CFString| {
            window
                .find(key)?
                .downcast::<CFString>()
                .map(|s| s.to_string().to_lowercase())
        };
        let pid = number(&pid_key).and_then(|n| n.to_i32());
        if pid.is_none_or(|p| p <= 0 || p as u32 == std::process::id())
            || number(&layer_key).and_then(|n| n.to_i32()) != Some(0)
            || number(&alpha_key).and_then(|n| n.to_f64()) == Some(0.0)
        {
            return false;
        }
        // The OS may redact another app's title; still require an on-screen
        // normal-layer window owned by the matched application.
        app_pid == pid
            || (!require_owner
                && (text(&owner_key).is_some_and(|owner| owner == needle)
                    || text(&title_key).is_some_and(|title| title.contains(&needle))))
    })
}

#[cfg(target_os = "macos")]
pub(super) fn focus(path: &str) -> bool {
    objc2::rc::autoreleasepool(|_| {
        find(path).is_some_and(|app| {
            app.activateWithOptions(
                objc2_app_kit::NSApplicationActivationOptions::ActivateAllWindows,
            )
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn native_lookup_does_not_treat_patterns_as_matches() {
        objc2::rc::autoreleasepool(|_| {
            assert!(find(".*").is_none());
            assert!(find("--help").is_none());
        });
    }

    #[test]
    fn punctuation_and_leading_dashes_are_literal_application_names() {
        let other = (std::process::id() as i32).saturating_add(1);
        for name in ["-test", "--help", "Node.js", "C++", "App (Beta)", "工具["] {
            assert!(matches(name, other, name, "", ""));
            assert!(!matches(
                name,
                other,
                "NodeXjs",
                "com.example.App",
                "/Applications/App.app"
            ));
        }
        assert!(!matches(".*", other, "Notes", "", ""));
        assert!(!matches(
            "Notes",
            std::process::id() as i32,
            "Notes",
            "",
            ""
        ));
        assert!(matches(
            "notes",
            other,
            "备忘录",
            "",
            "/Applications/Notes.app"
        ));
        assert!(matches(
            "com.apple.Notes",
            other,
            "备忘录",
            "com.apple.Notes",
            ""
        ));
    }
}
