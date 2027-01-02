//! Enumerate native Windows application registrations in addition to shortcuts.
use super::{DiscoveredApp, ShellApartment, discovery_id};
use dotools_protocol::{DomainError, DomainResult, ErrorCode};
use std::collections::HashSet;
use windows::{
    Win32::{
        System::Com::{CLSCTX_LOCAL_SERVER, CoCreateInstance, CoTaskMemFree},
        UI::Shell::{
            AO_NONE, ApplicationActivationManager, BHID_EnumItems, FOLDERID_AppsFolder,
            IApplicationActivationManager, IEnumShellItems, IShellItem, KF_FLAG_DEFAULT,
            SHGetKnownFolderItem, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
        },
    },
    core::{HSTRING, PCWSTR},
};

pub(super) const PREFIX: &str = "shell:AppsFolder\\";

pub(super) fn auxiliary(name: &str) -> bool {
    let name = name.trim().to_lowercase();
    name.contains("卸载")
        || name.ends_with("帮助")
        || name.ends_with("使用说明")
        || name.split(|c: char| !c.is_alphanumeric()).any(|word| {
            matches!(
                word,
                "uninstall" | "uninstaller" | "help" | "readme" | "manual"
            )
        })
}

pub(super) fn package_name(id: &str) -> Option<&str> {
    // A packaged AUMID is a package family plus an application ID.
    // Ignore desktop links, paths and standalone shell commands.
    let (family, app) = id.split_once('!')?;
    let (package, publisher) = family.rsplit_once('_')?;
    if package.is_empty()
        || publisher.len() != 13
        || app.is_empty()
        || !publisher.bytes().all(|c| c.is_ascii_alphanumeric())
        || !package
            .bytes()
            .chain(app.bytes())
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_'))
    {
        return None;
    }
    Some(package.rsplit('.').next().unwrap_or(package))
}

fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    // SAFETY: the shell item is live in the current COM apartment. The Shell
    // allocates the returned UTF-16 string with CoTaskMemAlloc.
    unsafe {
        let value = item.GetDisplayName(kind).ok()?;
        if value.is_null() {
            return None;
        }
        let name = value.to_string().ok();
        CoTaskMemFree(Some(value.0.cast()));
        name.filter(|s| !s.trim().is_empty())
    }
}

pub(super) fn discover() -> windows::core::Result<Vec<DiscoveredApp>> {
    let _com = ShellApartment::new();
    // SAFETY: known-folder and handler IDs are static. All COM objects are
    // released on this thread before the apartment guard is dropped.
    let items: IEnumShellItems = unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
        folder.BindToHandler(None, &BHID_EnumItems)?
    };
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    loop {
        let mut slot = [None];
        // SAFETY: a single slot may be fetched without a separate count.
        unsafe {
            items.Next(&mut slot, None)?;
        }
        let Some(item) = slot[0].take() else {
            break;
        };
        let Some(id) = display_name(&item, SIGDN_PARENTRELATIVEPARSING) else {
            continue;
        };
        let Some(name) = package_name(&id) else {
            continue;
        };
        let Some(label) = display_name(&item, SIGDN_NORMALDISPLAY) else {
            continue;
        };
        if !seen.insert(id.to_lowercase()) {
            continue;
        }
        let path = format!("{PREFIX}{id}");
        apps.push(DiscoveredApp {
            app_id: discovery_id(&path),
            name: name.to_owned(),
            localized_name: Some(label),
            path,
            icon: None,
        });
    }
    Ok(apps)
}

pub(super) fn activate(id: &str, args: &[String]) -> DomainResult<()> {
    if package_name(id).is_none() || !args.is_empty() {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "invalid packaged application request",
        ));
    }
    let _com = ShellApartment::new();
    // SAFETY: no aggregation, COM is initialized and the UTF-16 ID lives
    // through the synchronous activation request. No arguments are forwarded.
    unsafe {
        CoCreateInstance::<_, IApplicationActivationManager>(
            &ApplicationActivationManager,
            None,
            CLSCTX_LOCAL_SERVER,
        )
        .and_then(|manager| {
            manager.ActivateApplication(&HSTRING::from(id), PCWSTR::null(), AO_NONE)
        })
        .map(|_| ())
        .map_err(|e| {
            DomainError::new(
                ErrorCode::Internal,
                format!("Windows activation failed: {e}"),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_identity_is_unambiguous_and_never_forwards_arguments() {
        let id = "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App";
        assert_eq!(package_name(id), Some("WindowsCalculator"));
        for invalid in [
            "shell:AppsFolder",
            "cmd.exe",
            "test!app",
            "bad_8wekyb3d8bbwe!a/b",
        ] {
            assert!(package_name(invalid).is_none());
        }
        assert!(activate(id, &["--extra".into()]).is_err());
        let path = format!("{PREFIX}{id}");
        assert_eq!(super::super::plugin_launch_path(&path, &[]).unwrap(), path);
        assert!(super::super::plugin_launch_path(&path, &["--extra".into()]).is_err());
        assert!(super::super::plugin_launch_path(&format!("{PREFIX}invalid"), &[]).is_err());
        for name in ["Uninstall Demo", "产品卸载", "Demo Help", "README"] {
            assert!(auxiliary(name));
        }
        assert!(!auxiliary("Helper Studio"));
    }

    #[test]
    fn start_menu_omits_uninstall_and_help_entries() {
        let root = std::env::temp_dir().join(format!("dotools-menu-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        for name in [
            "Notes.exe",
            "Demo Help.lnk",
            "卸载程序.lnk",
            "Uninstall Notes.lnk",
        ] {
            std::fs::write(root.join(name), []).unwrap();
        }
        let apps = super::super::discover_apps_in(std::slice::from_ref(&root));
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "Notes");
    }

    #[test]
    fn native_enumeration_returns_only_localized_packaged_apps_when_available() {
        if let Ok(apps) = discover() {
            eprintln!("AppsFolder packaged registrations: {}", apps.len());
            if !apps.is_empty() {
                assert!(
                    super::super::discover_installed_apps()
                        .iter()
                        .any(|item| item.path.starts_with(PREFIX))
                );
            }
            for app in apps {
                assert!(app.localized_name.is_some());
                assert!(package_name(app.path.strip_prefix(PREFIX).unwrap()).is_some());
            }
        }
    }
}
