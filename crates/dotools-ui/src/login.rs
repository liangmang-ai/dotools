//! User-controlled login items. Query OS state on every visit; there is no
//! shadow "enabled" flag that can drift away from system settings.
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LoginState {
    Disabled,
    Registered,
    #[cfg(windows)]
    Previous(String),
    #[cfg(target_os = "macos")]
    RequiresApproval,
    Unavailable(&'static str),
}

pub(crate) trait LoginItem {
    fn state(&self) -> LoginState;
    fn set_enabled(&self, enabled: bool, expected: &LoginState) -> Result<(), &'static str>;
}

pub(crate) struct NativeLoginItem {
    pub(crate) profile: Option<PathBuf>,
}

#[cfg(any(windows, test))]
fn windows_command(program: &str, profile: Option<&str>) -> Result<String, &'static str> {
    let quote = |value: &str| {
        // Windows requires trailing backslashes to be doubled before the closing quote.
        let trailing = value.len() - value.trim_end_matches('\\').len();
        format!("\"{value}{}\"", "\\".repeat(trailing))
    };
    if program.contains('"') || profile.is_some_and(|p| p.contains('"')) {
        return Err(crate::messages::login_path());
    }
    let mut command = format!("{} --hidden", quote(program));
    if let Some(profile) = profile {
        command.push_str(&format!(" --data-dir {}", quote(profile)));
    }
    if command.encode_utf16().count() > 260 {
        return Err(crate::messages::command_too_long());
    }
    Ok(command)
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::io::ErrorKind;
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, KEY_SET_VALUE},
    };

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "DoTools";

    // Only offer to take over entries matching our portable launch command.
    // A foreign command under the same Run value name must remain untouched.
    fn is_portable_command(value: &str) -> bool {
        let Some((exe, args)) = value.strip_prefix('"').and_then(|s| s.split_once('"')) else {
            return false;
        };
        let exe = std::path::Path::new(exe);
        exe.is_absolute()
            && exe
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("dotools.exe"))
            && !value.contains(['\n', '\r', '\0'])
            && (args == " --hidden"
                || args
                    .strip_prefix(" --hidden --data-dir \"")
                    .and_then(|s| s.strip_suffix('"'))
                    .is_some_and(|s| !s.is_empty() && !s.contains('"')))
    }

    impl NativeLoginItem {
        fn command(&self) -> Result<String, &'static str> {
            let binary = std::env::current_exe().map_err(|_| crate::messages::locate_error())?;
            let profile = self
                .profile
                .as_ref()
                .map(|p| p.to_str().ok_or(crate::messages::profile_error()))
                .transpose()?;
            windows_command(
                binary.to_str().ok_or(crate::messages::binary_error())?,
                profile,
            )
        }

        fn registered(&self, run: &str) -> Result<LoginState, &'static str> {
            let current = RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey(run)
                .and_then(|key| key.get_value::<String, _>(NAME));
            match current {
                Ok(value) if self.command().as_ref() == Ok(&value) => Ok(LoginState::Registered),
                Ok(value) if is_portable_command(&value) => Ok(LoginState::Previous(value)),
                Ok(_) => Err(crate::messages::invalid_login()),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(LoginState::Disabled),
                Err(_) => Err(crate::messages::read_login()),
            }
        }
    }

    impl LoginItem for NativeLoginItem {
        fn state(&self) -> LoginState {
            self.registered(RUN).unwrap_or_else(LoginState::Unavailable)
        }

        fn set_enabled(&self, enabled: bool, expected: &LoginState) -> Result<(), &'static str> {
            self.update_registry(RUN, enabled, expected)
        }
    }

    impl NativeLoginItem {
        fn update_registry(
            &self,
            run: &str,
            enabled: bool,
            expected: &LoginState,
        ) -> Result<(), &'static str> {
            let current = self.registered(run)?;
            if &current != expected {
                return Err(crate::messages::login_changed());
            }
            if matches!(
                (current, enabled),
                (LoginState::Registered, true) | (LoginState::Disabled, false)
            ) {
                return Ok(());
            }
            let user = RegKey::predef(HKEY_CURRENT_USER);
            if enabled {
                let (key, _) = user
                    .create_subkey_with_flags(run, KEY_SET_VALUE)
                    .map_err(|_| crate::messages::write_login())?;
                key.set_value(NAME, &self.command()?)
                    .map_err(|_| crate::messages::write_login())?;
            } else {
                let key = user
                    .open_subkey_with_flags(run, KEY_SET_VALUE)
                    .map_err(|_| crate::messages::write_login())?;
                key.delete_value(NAME)
                    .map_err(|_| crate::messages::write_login())?;
            }
            Ok(())
        }
    }

    #[test]
    fn moved_portable_login_can_be_repaired_or_removed() {
        use winreg::enums::{KEY_READ, REG_OPTION_VOLATILE};

        let user = RegKey::predef(HKEY_CURRENT_USER);
        let run = format!(r"Software\DoTools-login-test-{}", uuid::Uuid::new_v4());
        let (key, _) = user
            .create_subkey_with_options_flags(&run, REG_OPTION_VOLATILE, KEY_READ | KEY_SET_VALUE)
            .unwrap();
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                RegKey::predef(HKEY_CURRENT_USER)
                    .delete_subkey(&self.0)
                    .unwrap();
            }
        }
        let _cleanup = Cleanup(run.clone());
        let old = windows_command(r"C:\DoTools 0.1\dotools.exe", Some(r"C:\data\")).unwrap();
        let item = NativeLoginItem { profile: None };
        key.set_value(NAME, &old).unwrap();
        let previous = LoginState::Previous(old.clone());
        assert_eq!(item.registered(&run).unwrap(), previous);
        item.update_registry(&run, true, &previous).unwrap();
        assert_eq!(
            key.get_value::<String, _>(NAME).unwrap(),
            item.command().unwrap()
        );
        key.set_value(NAME, &old).unwrap();
        item.update_registry(&run, false, &previous).unwrap();
        assert_eq!(
            key.get_value::<String, _>(NAME).unwrap_err().kind(),
            ErrorKind::NotFound
        );
        for changed in [
            r#""C:\another\dotools.exe" --hidden"#,
            r#""C:\other.exe" --hidden"#,
            r#""C:\DoTools\dotools.exe" --hidden --unrecognized"#,
        ] {
            key.set_value(NAME, &changed).unwrap();
            for enabled in [true, false] {
                assert!(item.update_registry(&run, enabled, &previous).is_err());
                assert_eq!(key.get_value::<String, _>(NAME).unwrap(), changed);
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use objc2_service_management::{SMAppService, SMAppServiceStatus};

    impl NativeLoginItem {
        fn check_bundle(&self) -> Result<(), &'static str> {
            if !objc2::available!(macos = 13.0) {
                return Err(crate::messages::login_version());
            }
            if self.profile.is_some() {
                return Err(crate::messages::login_profile());
            }
            if !std::env::current_exe().is_ok_and(|p| p.ends_with("Contents/MacOS/dotools")) {
                return Err(crate::messages::login_sign());
            }
            Ok(())
        }
    }

    impl LoginItem for NativeLoginItem {
        fn state(&self) -> LoginState {
            if let Err(error) = self.check_bundle() {
                return LoginState::Unavailable(error);
            }
            // SAFETY: called on the GPUI main thread after checking OS availability
            // and the application bundle. No Objective-C object escapes this call.
            match unsafe { SMAppService::mainAppService().status() } {
                SMAppServiceStatus::Enabled => LoginState::Registered,
                SMAppServiceStatus::NotRegistered => LoginState::Disabled,
                SMAppServiceStatus::RequiresApproval => LoginState::RequiresApproval,
                _ => LoginState::Unavailable(crate::messages::check_bundle()),
            }
        }

        fn set_enabled(&self, enabled: bool, _: &LoginState) -> Result<(), &'static str> {
            self.check_bundle()?;
            // SAFETY: same availability and main-thread checks as state(); the
            // OS owns registration and any required user approval.
            unsafe {
                let service = SMAppService::mainAppService();
                if enabled {
                    service
                        .registerAndReturnError()
                        .map_err(|_| crate::messages::register_error())
                } else {
                    service
                        .unregisterAndReturnError()
                        .map_err(|_| crate::messages::unregister_error())
                }
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
impl LoginItem for NativeLoginItem {
    fn state(&self) -> LoginState {
        let _ = &self.profile;
        LoginState::Unavailable(crate::messages::login_unsupported())
    }
    fn set_enabled(&self, _: bool, _: &LoginState) -> Result<(), &'static str> {
        Err(crate::messages::login_unsupported())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_login_preserves_program_and_profile_arguments() {
        let program = r"C:\Program Files\DoTools\dotools.exe";
        assert_eq!(
            windows_command(program, None).unwrap(),
            r#""C:\Program Files\DoTools\dotools.exe" --hidden"#
        );
        assert_eq!(
            windows_command(program, Some(r"D:\数据 folder\")).unwrap(),
            r#""C:\Program Files\DoTools\dotools.exe" --hidden --data-dir "D:\数据 folder\\""#
        );
        assert!(windows_command(program, Some(&"a".repeat(260))).is_err());
        assert!(windows_command(program, Some("bad\"name")).is_err());
    }
}
