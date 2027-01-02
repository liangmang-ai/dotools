use async_trait::async_trait;
use dotools_protocol::{DomainResult, NotificationPermissionStatus, OccurrenceStatus};

#[cfg(target_os = "macos")]
mod apple;

#[cfg(any(windows, target_os = "macos", test))]
const APP_ID: &str = "ai.liangmang.dotools";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationReceipt {
    pub status: OccurrenceStatus,
    pub permission_status: NotificationPermissionStatus,
    pub os_notification_id: Option<String>,
    pub detail: Option<String>,
}

#[async_trait]
pub trait NotificationBackend: Send + Sync {
    async fn permission_status(&self) -> NotificationPermissionStatus;

    /// Start any interactive authorization asynchronously. Return false when
    /// reminders must remain unclaimed until permission is resolved.
    /// Some platforms (notably Windows) cannot query permission in advance.
    fn prepare_reminder(&self, _status: NotificationPermissionStatus) -> bool {
        true
    }

    async fn send_now(
        &self,
        title: &str,
        body: &str,
        on_click_url: Option<&str>,
    ) -> DomainResult<NotificationReceipt>;
}

/// Native OS notification backend. Permission and delivery are reported independently.
/// - Never hardcodes `Granted` when permission cannot be verified via OS authorization APIs.
/// - Returns `OccurrenceStatus::Submitted` when OS accepts the request (not `Delivered`).
#[derive(Debug, Default, Clone)]
pub struct OsNotificationBackend;

#[async_trait]
impl NotificationBackend for OsNotificationBackend {
    #[cfg(target_os = "macos")]
    fn prepare_reminder(&self, status: NotificationPermissionStatus) -> bool {
        if status == NotificationPermissionStatus::NotDetermined {
            // The OS retains the callback. The scheduler will check again.
            drop(apple::request_authorization());
        }
        status == NotificationPermissionStatus::Granted
    }

    async fn permission_status(&self) -> NotificationPermissionStatus {
        #[cfg(target_os = "macos")]
        {
            tokio::task::spawn_blocking(apple::permission)
                .await
                .unwrap_or(NotificationPermissionStatus::Unavailable)
        }
        #[cfg(windows)]
        {
            // A registered AUMID does not imply the user has enabled notifications.
            NotificationPermissionStatus::NotDetermined
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            NotificationPermissionStatus::Unavailable
        }
    }

    async fn send_now(
        &self,
        title: &str,
        body: &str,
        _on_click_url: Option<&str>,
    ) -> DomainResult<NotificationReceipt> {
        let title_owned = title.to_string();
        let body_owned = body.to_string();
        let perm = self.permission_status().await;

        #[cfg(target_os = "macos")]
        let perm = if perm == NotificationPermissionStatus::NotDetermined {
            // Direct notifications have no persisted occurrence. Await the
            // user's answer asynchronously, sharing any outstanding prompt.
            let mut pending = apple::request_authorization();
            let _ = pending.wait_for(|pending| !*pending).await;
            self.permission_status().await
        } else {
            perm
        };

        let res =
            tokio::task::spawn_blocking(move || submit(&title_owned, &body_owned, perm)).await;
        Ok(receipt(
            perm,
            res.unwrap_or_else(|error| Submission::Unknown(error.to_string())),
        ))
    }
}

enum Submission {
    Accepted(Option<String>),
    Failed(String),
    Unknown(String),
}

fn receipt(perm: NotificationPermissionStatus, result: Submission) -> NotificationReceipt {
    let (status, os_notification_id, detail) = match result {
        Submission::Accepted(id) => (
            OccurrenceStatus::Submitted,
            id,
            "submitted to OS notification daemon".to_owned(),
        ),
        Submission::Failed(reason) => (OccurrenceStatus::Failed, None, reason),
        Submission::Unknown(reason) => (OccurrenceStatus::OutcomeUnknown, None, reason),
    };
    NotificationReceipt {
        status,
        permission_status: perm,
        os_notification_id,
        detail: Some(detail),
    }
}

#[cfg(target_os = "macos")]
use apple::submit;

#[cfg(windows)]
fn register_app_id() -> std::io::Result<()> {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(format!(r"Software\Classes\AppUserModelId\{APP_ID}"))?;
    key.set_value("DisplayName", &"DoTools")?;
    key.set_value("ShowInSettings", &1u32)
}

#[cfg(not(target_os = "macos"))]
fn submit(title: &str, body: &str, _: NotificationPermissionStatus) -> Submission {
    let mut toast = notify_rust::Notification::new();
    #[cfg(windows)]
    {
        if let Err(error) = register_app_id() {
            return Submission::Failed(format!(
                "notification identity registration failed: {error}"
            ));
        }
        toast.app_id(APP_ID);
    }
    match toast.appname("DoTools").summary(title).body(body).show() {
        Ok(_) => Submission::Accepted(None),
        Err(error) => Submission::Failed(error.to_string()),
    }
}

#[test]
fn submissions_require_native_acceptance_and_the_packaged_identity() {
    assert!(
        include_str!("../../../scripts/package-macos.sh")
            .contains(&format!("<string>{APP_ID}</string>"))
    );
    let permission = NotificationPermissionStatus::Granted;
    let failed = receipt(permission, Submission::Failed("rejected".into()));
    assert_eq!(failed.status, OccurrenceStatus::Failed);
    assert_eq!(failed.detail.as_deref(), Some("rejected"));
    assert_eq!(
        receipt(permission, Submission::Unknown("timeout".into())).status,
        OccurrenceStatus::OutcomeUnknown
    );
    let accepted = receipt(permission, Submission::Accepted(Some("request".into())));
    assert_eq!(accepted.status, OccurrenceStatus::Submitted);
    assert_eq!(accepted.os_notification_id.as_deref(), Some("request"));
}
