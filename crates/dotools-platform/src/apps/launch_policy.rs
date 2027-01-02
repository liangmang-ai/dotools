use dotools_protocol::{DomainError, DomainResult, ErrorCode};
use std::path::Path;

fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "unsafe application or document target",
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
    let executable = executable.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    matches!(
        executable,
        "cmd"
            | "command"
            | "powershell"
            | "powershell_ise"
            | "pwsh"
            | "windows powershell"
            | "windows terminal"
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
    if label.contains(':')
        || matches!(
            ext,
            "app"
                | "exe"
                | "com"
                | "cmd"
                | "bat"
                | "ps1"
                | "psm1"
                | "psd1"
                | "vbs"
                | "vbe"
                | "js"
                | "jse"
                | "wsf"
                | "wsh"
                | "hta"
                | "scr"
                | "pif"
                | "lnk"
                | "url"
                | "msi"
                | "msix"
                | "cpl"
                | "reg"
                | "inf"
                | "jar"
                | "command"
                | "sh"
                | "bash"
                | "zsh"
                | "fish"
                | "scpt"
                | "applescript"
                | "workflow"
                | "py"
                | "pyw"
                | "pl"
                | "rb"
                | "pkg"
                | "desktop"
        )
    {
        return Err(denied());
    }
    #[cfg(unix)]
    if let Ok(meta) = std::fs::metadata(path) {
        use std::os::unix::fs::PermissionsExt;
        if meta.is_file() && meta.permissions().mode() & 0o111 != 0 {
            return Err(denied());
        }
    }
    Ok(())
}

/// Resolve a host-discovered target, rejecting implicit shortcut arguments
/// and command interpreters before preview, approval and dispatch.
pub fn plugin_launch_path(path: &str) -> DomainResult<String> {
    // Package IDs may point to an interpreter and cannot be checked as
    // executable paths. Only the native launcher can activate these targets.
    #[cfg(windows)]
    if path.starts_with(super::store_apps::PREFIX) {
        return Err(denied());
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
    let resolved = target.canonicalize().unwrap_or_else(|_| target.to_owned());
    if is_interpreter(&path) || is_interpreter(&resolved.to_string_lossy()) {
        return Err(denied());
    }
    #[cfg(target_os = "macos")]
    if target.is_dir() {
        use objc2_foundation::{NSBundle, NSString};
        let executable = NSBundle::bundleWithPath(&NSString::from_str(&path))
            .and_then(|b| b.executablePath())
            .ok_or_else(denied)?;
        if is_interpreter(&executable.to_string()) {
            return Err(denied());
        }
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
    fn interpreters_and_script_documents_are_not_launch_targets() {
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
            assert!(plugin_launch_path(target).is_err(), "{target}");
        }
        for path in [
            "auto.COMMAND",
            "test.js. ",
            "foo.PS1",
            "program.lnk",
            "x.exe:run",
        ] {
            assert!(validate_document_path(path).is_err());
        }
        assert!(validate_document_path("meeting notes.docx").is_ok());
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
        assert_eq!(app.plugin_target().unwrap(), exe.to_string_lossy());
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
        assert!(app.plugin_target().is_err());
        assert!(super::super::launch_app_native(source, &args).is_err());
        write("");
        app.app_id = super::super::link_id(source, "another target");
        assert!(app.plugin_target().is_err());
        std::fs::remove_file(path).unwrap();
    }
}
