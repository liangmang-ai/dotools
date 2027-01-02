//! User-controlled login items. Query OS state on every visit; there is no
//! shadow "enabled" flag that can drift away from system settings.
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoginState {
    Disabled,
    Registered,
    #[cfg(target_os = "macos")]
    RequiresApproval,
    Unavailable(&'static str),
}

pub(crate) trait LoginItem {
    fn state(&self) -> LoginState;
    fn set_enabled(&self, enabled: bool) -> Result<(), &'static str>;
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
        return Err("登录项路径无效");
    }
    let mut command = format!("{} --hidden", quote(program));
    if let Some(profile) = profile {
        command.push_str(&format!(" --data-dir {}", quote(profile)));
    }
    if command.encode_utf16().count() > 260 {
        return Err("登录项命令过长，请将 DoTools 移到较短路径");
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
    const READ_ERROR: &str = "无法读取当前用户的登录项";
    const WRITE_ERROR: &str = "无法更改当前用户的登录项";

    impl NativeLoginItem {
        fn command(&self) -> Result<String, &'static str> {
            let binary = std::env::current_exe().map_err(|_| "无法定位 DoTools")?;
            let profile = self
                .profile
                .as_ref()
                .map(|p| p.to_str().ok_or("数据目录路径无效"))
                .transpose()?;
            windows_command(binary.to_str().ok_or("程序路径无效")?, profile)
        }

        fn registered(&self) -> Result<bool, &'static str> {
            let command = self.command()?;
            let current = RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey(RUN)
                .and_then(|key| key.get_value::<String, _>(NAME));
            match current {
                Ok(value) if value == command => Ok(true),
                Ok(_) => Err("已存在其他路径或配置的 DoTools 登录项，请先在原应用中关闭"),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
                Err(_) => Err(READ_ERROR),
            }
        }
    }

    impl LoginItem for NativeLoginItem {
        fn state(&self) -> LoginState {
            match self.registered() {
                Ok(true) => LoginState::Registered,
                Ok(false) => LoginState::Disabled,
                Err(error) => LoginState::Unavailable(error),
            }
        }

        fn set_enabled(&self, enabled: bool) -> Result<(), &'static str> {
            if self.registered()? == enabled {
                return Ok(());
            }
            let user = RegKey::predef(HKEY_CURRENT_USER);
            if enabled {
                let (key, _) = user
                    .create_subkey_with_flags(RUN, KEY_SET_VALUE)
                    .map_err(|_| WRITE_ERROR)?;
                key.set_value(NAME, &self.command()?)
                    .map_err(|_| WRITE_ERROR)?;
            } else {
                let key = user
                    .open_subkey_with_flags(RUN, KEY_SET_VALUE)
                    .map_err(|_| WRITE_ERROR)?;
                key.delete_value(NAME).map_err(|_| WRITE_ERROR)?;
            }
            Ok(())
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
                return Err("登录启动需要 macOS 13 或更高版本");
            }
            if self.profile.is_some() {
                return Err("macOS 登录项仅支持默认数据目录");
            }
            if !std::env::current_exe().is_ok_and(|p| p.ends_with("Contents/MacOS/dotools")) {
                return Err("请使用已签名的 DoTools.app 设置登录启动");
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
                _ => LoginState::Unavailable("请检查 DoTools.app 的位置和签名"),
            }
        }

        fn set_enabled(&self, enabled: bool) -> Result<(), &'static str> {
            self.check_bundle()?;
            // SAFETY: same availability and main-thread checks as state(); the
            // OS owns registration and any required user approval.
            unsafe {
                let service = SMAppService::mainAppService();
                if enabled {
                    service
                        .registerAndReturnError()
                        .map_err(|_| "无法登记登录项，请检查应用签名和系统设置")
                } else {
                    service
                        .unregisterAndReturnError()
                        .map_err(|_| "无法取消登录项，请检查系统设置")
                }
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
impl LoginItem for NativeLoginItem {
    fn state(&self) -> LoginState {
        let _ = &self.profile;
        LoginState::Unavailable("此系统暂不支持登录启动")
    }
    fn set_enabled(&self, _: bool) -> Result<(), &'static str> {
        Err("此系统暂不支持登录启动")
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
