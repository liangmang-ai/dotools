use async_trait::async_trait;
use dotools_protocol::{DomainResult, NotificationPermissionStatus, OccurrenceStatus};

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
    async fn send_now(
        &self,
        title: &str,
        body: &str,
        on_click_url: Option<&str>,
    ) -> DomainResult<NotificationReceipt>;
}

/// Native OS notification backend with honest permission & delivery semantics (fixes PF-06):
/// - Never hardcodes `Granted` when permission cannot be verified via OS authorization APIs.
/// - Returns `OccurrenceStatus::Submitted` when OS accepts the request (not `Delivered`).
#[derive(Debug, Default, Clone)]
pub struct OsNotificationBackend;

#[async_trait]
impl NotificationBackend for OsNotificationBackend {
    async fn permission_status(&self) -> NotificationPermissionStatus {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            // Without an active signed bundle + UNUserNotificationCenter / WinRT AppNotificationManager
            // runtime query, honestly report NotDetermined rather than fabricating Granted.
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

        let res = tokio::task::spawn_blocking(move || {
            notify_rust::Notification::new()
                .appname("DoTools")
                .summary(&title_owned)
                .body(&body_owned)
                .show()
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
        .await;

        match res {
            Ok(Ok(())) => Ok(NotificationReceipt {
                status: OccurrenceStatus::Submitted,
                permission_status: perm,
                os_notification_id: None,
                detail: Some("submitted to OS notification daemon".into()),
            }),
            Ok(Err(err_msg)) => Ok(NotificationReceipt {
                status: OccurrenceStatus::Failed,
                permission_status: perm,
                os_notification_id: None,
                detail: Some(err_msg),
            }),
            Err(join_err) => Ok(NotificationReceipt {
                status: OccurrenceStatus::OutcomeUnknown,
                permission_status: perm,
                os_notification_id: None,
                detail: Some(join_err.to_string()),
            }),
        }
    }
}
