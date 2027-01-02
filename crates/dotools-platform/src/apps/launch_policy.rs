use dotools_protocol::{DomainError, DomainResult, ErrorCode};
use std::path::Path;

#[cfg(any(windows, target_os = "macos"))]
fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "cannot verify the executable or shortcut arguments",
    )
}

fn stem(path: &str) -> &str {
    path.rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim_end_matches([' ', '.'])
}

fn is_interpreter(path: &str) -> bool {
    let label = stem(path).to_lowercase();
    let executable = label
        .strip_suffix(".app")
        .or_else(|| label.strip_suffix(".exe"))
        .unwrap_or(&label);
    let executable =
        executable.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.' || c.is_whitespace());
    matches!(
        executable,
        "cmd"
            | "command"
            | "powershell"
            | "powershell_ise"
            | "pwsh"
            | "windows powershell"
            | "windows terminal"
            | "windowsterminal"
            | "ghostty"
            | "alacritty"
            | "kitty"
            | "wezterm"
            | "wezterm-gui"
            | "warp"
            | "warp-terminal"
            | "hyper"
            | "tabby"
            | "terminal"
            | "iterm"
            | "wt"
            | "sh"
            | "bash"
            | "dash"
            | "ksh"
            | "zsh"
            | "fish"
            | "wsl"
            | "osascript"
            | "script editor"
            | "automator"
            | "python"
            | "pythonw"
            | "py"
            | "ruby"
            | "perl"
            | "lua"
            | "node"
            | "deno"
            | "bun"
            | "java"
            | "javaw"
            | "php"
            | "mshta"
            | "wscript"
            | "cscript"
            | "rundll"
            | "regsvr"
            | "msiexec"
            | "cmdkey"
            | "msbuild"
            | "open"
            | "env"
            | "busybox"
    )
}

/// Check both the submitted name and the resolved filesystem target. Opening
/// a document must not silently turn into invoking an application or script.
pub fn validate_document_path(path: &str) -> DomainResult<()> {
    let label = stem(path).to_lowercase();
    let ext = label.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    if cfg!(windows) && label.contains(':') {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "documents cannot target a Windows alternate data stream",
        ));
    }
    if !dotools_protocol::supported_document_type(path) {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            format!("files of type .{ext} cannot be opened as documents"),
        ));
    }
    if let Ok(meta) = std::fs::metadata(path) {
        if !meta.is_file() {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "documents must be regular files",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            validate_unix_file(Path::new(path), meta.permissions().mode())?;
        }
    }
    Ok(())
}

// FAT and network mounts may mark every document executable. For named
// documents inspect only the magic bytes, without parsing or logging contents.
#[cfg(any(unix, test))]
fn validate_unix_file(path: &Path, mode: u32) -> DomainResult<()> {
    use std::io::Read;
    if mode & 0o111 == 0 {
        return Ok(());
    }
    if path
        .extension()
        .is_none_or(|extension| extension.is_empty())
    {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "executable files without a document extension cannot be opened",
        ));
    }
    let mut header = Vec::with_capacity(4);
    std::fs::File::open(path)
        .and_then(|file| file.take(4).read_to_end(&mut header))
        .map_err(|_| {
            DomainError::new(
                ErrorCode::PermissionDenied,
                "cannot verify the file header of an executable document",
            )
        })?;
    if header.starts_with(b"#!")
        || header.starts_with(b"MZ")
        || matches!(
            header.as_slice(),
            b"\x7fELF"
            // Mach-O and universal binaries, both byte orders and word sizes.
            | b"\xfe\xed\xfa\xce" | b"\xce\xfa\xed\xfe"
            | b"\xfe\xed\xfa\xcf" | b"\xcf\xfa\xed\xfe"
            | b"\xca\xfe\xba\xbe" | b"\xbe\xba\xfe\xca"
            | b"\xca\xfe\xba\xbf" | b"\xbf\xba\xfe\xca"
        )
    {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "document contains a script or executable file header",
        ));
    }
    Ok(())
}

/// Catalog-backed plugin launches are always parameterless. An executable
/// name is not sufficient evidence that forwarding arguments is safe.
pub fn plugin_launch_path(path: &str, args: &[String]) -> DomainResult<String> {
    if !args.is_empty() {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "plugins cannot supply application launch arguments",
        ));
    }
    native_launch_path(path, args)
}

/// Native calls keep their existing argument and shortcut restrictions.
/// Embedded shortcut arguments are never accepted, even on a plain launch.
pub(super) fn native_launch_path(path: &str, args: &[String]) -> DomainResult<String> {
    #[cfg(windows)]
    if let Some(id) = path.strip_prefix(super::store_apps::PREFIX) {
        return if args.is_empty() && super::store_apps::package_name(id).is_some() {
            Ok(path.to_owned())
        } else {
            Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "packaged applications require a valid ID and no arguments",
            ))
        };
    }
    #[cfg(windows)]
    let path = if path.to_ascii_lowercase().ends_with(".lnk") {
        shortcut_executable(path).ok_or_else(denied)?
    } else {
        path.to_owned()
    };
    #[cfg(not(windows))]
    let path = path.to_owned();
    let target = Path::new(&path);
    let check = |name: &str| {
        if !args.is_empty() && is_interpreter(name) {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "terminals and interpreters cannot receive launch arguments",
            ));
        }
        Ok(())
    };
    check(&path)?;
    if !args.is_empty()
        && let Ok(resolved) = target.canonicalize()
    {
        check(&resolved.to_string_lossy())?;
    }
    #[cfg(target_os = "macos")]
    if target.is_dir() {
        use objc2_foundation::{NSBundle, NSString};
        let executable = NSBundle::bundleWithPath(&NSString::from_str(&path))
            .and_then(|b| b.executablePath())
            .ok_or_else(denied)?;
        check(&executable.to_string())?;
    }
    Ok(path)
}

#[cfg(windows)]
fn shortcut_executable(path: &str) -> Option<String> {
    use windows::Win32::{
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ},
        UI::Shell::{IShellLinkW, ShellLink},
    };
    use windows::core::{HSTRING, Interface};
    let _com = super::ShellApartment::new();
    let mut target = vec![0u16; 32768];
    let mut arguments = vec![0u16; 32768];
    // SAFETY: the COM guard outlives the shell objects. The link is only
    // loaded, never invoked. Both output slices have space for the final NUL.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(path), STGM_READ).ok()?;
        link.GetArguments(&mut arguments).ok()?;
        if arguments[0] != 0 {
            return None;
        }
        link.GetPath(&mut target, std::ptr::null_mut(), 0).ok()?;
    }
    let end = target.iter().position(|u| *u == 0)?;
    let path = String::from_utf16(&target[..end]).ok()?;
    let file = Path::new(&path);
    (file.is_absolute() && file.is_file() && file.extension()?.eq_ignore_ascii_case("exe"))
        .then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpreters_reject_arguments_and_scripts_are_not_documents() {
        for target in [
            "cmd.exe",
            "rundll32.exe",
            "regsvr32.exe",
            "C:\\tools\\pwsh.EXE",
            "python3.12",
            "zsh",
            "Script Editor.app",
        ] {
            assert!(is_interpreter(target), "{target}");
            assert!(
                native_launch_path(target, &["arg".into()]).is_err(),
                "{target}"
            );
        }
        for path in ["auto.COMMAND", "test.js. ", "foo.PS1", "program.lnk"] {
            assert!(validate_document_path(path).is_err());
        }
        assert!(validate_document_path("meeting notes.docx").is_ok());
    }

    #[test]
    fn common_terminals_and_versioned_names_are_recognized() {
        for path in [
            "Ghostty.app",
            "Alacritty.exe",
            "kitty.app",
            "WezTerm.app",
            "wezterm-gui.exe",
            "Warp.app",
            "Hyper.exe",
            "Tabby.app",
            "iTerm 2.app",
            "Python 3.12.exe",
        ] {
            assert!(is_interpreter(path), "{path}");
            assert!(native_launch_path(path, &["arg".into()]).is_err(), "{path}");
        }
    }

    #[test]
    fn plain_launches_do_not_depend_on_the_app_name() {
        for name in [
            "Dash",
            "Fish",
            "Command",
            "Open",
            "Node",
            "Terminal",
            "iTerm",
            "Automator",
        ] {
            let path = format!("{name}.app");
            assert_eq!(plugin_launch_path(&path, &[]).unwrap(), path);
        }
        for path in ["Notes.app", "notepad.exe"] {
            assert_eq!(
                native_launch_path(path, &["two words".into()]).unwrap(),
                path
            );
        }
    }

    #[test]
    fn platform_launch_files_cannot_be_opened_as_documents() {
        for ext in ["terminal", "MsC", "chm", "appref-ms", "inetloc"] {
            let name = format!("example.{ext}");
            assert!(validate_document_path(&name).is_err(), "{name}");
        }
    }

    #[test]
    fn launch_policy_only_accepts_supported_document_types_and_plain_apps() {
        for ext in [
            "tool",
            "csh",
            "ksh",
            "pyz",
            "wsc",
            "ahk",
            "jnlp",
            "msp",
            "appinstaller",
            "mpkg",
            "dmg",
            "iso",
            "docm",
            "XLSM",
            "xll",
            "settingcontent-ms",
            "diagcab",
            "webloc",
            "mobileconfig",
            "shortcut",
            "prefPane",
            "unknown",
            "",
        ] {
            assert!(
                validate_document_path(&format!("report.{ext}")).is_err(),
                "{ext}"
            );
        }
        for path in [
            "report.PDF",
            "text.md",
            "plan.docx",
            "photo.jpg",
            "sound.mp3",
            "movie.mp4",
        ] {
            validate_document_path(path).unwrap();
        }
        for path in [
            "Emacs.app",
            "Code.exe",
            "Cursor.app",
            "Chrome.app",
            "unknown.exe",
        ] {
            assert!(plugin_launch_path(path, &["arg".into()]).is_err(), "{path}");
        }
    }

    #[test]
    fn document_denials_explain_the_restriction() {
        let error = validate_document_path("install.command").unwrap_err();
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        assert!(error.message.contains(".command"));
        #[cfg(windows)]
        {
            let error = validate_document_path("x.exe:run").unwrap_err();
            assert!(error.message.contains("stream"));
            assert!(validate_document_path(r"C:\docs\plan.pdf").is_ok());
        }
    }

    #[test]
    fn unix_file_check_distinguishes_documents_from_disguised_programs() {
        let path = std::env::temp_dir().join(format!("dt-test-{}.docx", uuid::Uuid::new_v4()));
        for mode in [0o700, 0o777] {
            std::fs::write(&path, b"PK\x03\x04").unwrap();
            validate_unix_file(&path, mode).unwrap();
            assert!(
                validate_unix_file(&path.with_extension(""), mode)
                    .unwrap_err()
                    .message
                    .contains("without a document extension")
            );
            for header in [
                b"#!/b",
                b"\x7fELF",
                b"\xcf\xfa\xed\xfe",
                b"\xca\xfe\xba\xbe",
                b"MZ\0\0",
            ] {
                std::fs::write(&path, header).unwrap();
                let error = validate_unix_file(&path, mode).unwrap_err();
                assert!(error.message.contains("header"));
            }
        }
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn mounted_documents_can_have_execute_bits_and_colons() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("dt-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        for name in ["plan.docx", "week:1.pdf"] {
            let path = dir.join(name);
            std::fs::write(&path, b"ordinary file").unwrap();
            for mode in [0o700, 0o777] {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
                validate_document_path(path.to_str().unwrap()).unwrap();
            }
            std::fs::write(&path, b"#!/bin/sh").unwrap();
            assert!(validate_document_path(path.to_str().unwrap()).is_err());
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn shortcuts_cannot_hide_arguments_or_change_the_approved_executable() {
        use windows::Win32::{
            System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile},
            UI::Shell::{IShellLinkW, ShellLink},
        };
        use windows::core::{HSTRING, Interface};
        let _com = super::super::ShellApartment::new();
        let exe = std::env::current_exe().unwrap();
        let path = std::env::temp_dir().join(format!("dt-test-{}.lnk", uuid::Uuid::new_v4()));
        let write = |arg: &str| {
            // SAFETY: the apartment and paths outlive the shell link. The test
            // creates a unique fixture pointing at the test executable itself.
            unsafe {
                let link: IShellLinkW =
                    CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                link.SetPath(&HSTRING::from(exe.as_os_str())).unwrap();
                link.SetArguments(&HSTRING::from(arg)).unwrap();
                let file: IPersistFile = link.cast().unwrap();
                file.Save(&HSTRING::from(path.as_os_str()), true).unwrap();
            }
        };
        write("");
        let source = path.to_str().unwrap();
        let mut app = super::super::DiscoveredApp {
            app_id: super::super::discovery_id(source),
            name: "test".into(),
            localized_name: None,
            path: source.into(),
            icon: None,
        };
        assert_eq!(app.plugin_target(&[]).unwrap(), exe.to_string_lossy());
        let args = vec!["--list".to_owned(), "argument with spaces".to_owned()];
        let mut command = super::super::windows_app_command(source, &args).unwrap();
        assert_eq!(command.get_program(), exe);
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["--list", "argument with spaces"]
        );
        // Run only this test binary's listing mode, without executing tests.
        assert!(command.output().unwrap().status.success());
        write("extra");
        assert!(app.plugin_target(&[]).is_err());
        assert!(super::super::launch_app_native(source, &args).is_err());
        write("");
        app.app_id = super::super::link_id(source, "another target");
        assert!(app.plugin_target(&[]).is_err());
        std::fs::remove_file(path).unwrap();
    }
}
