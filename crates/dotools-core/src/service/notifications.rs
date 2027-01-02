use super::AppService;
use async_trait::async_trait;
use dotools_platform::{NotificationBackend, NotificationReceipt};
use dotools_protocol::{DomainError, DomainResult, ErrorCode, NotificationPermissionStatus};
use uuid::Uuid;

/// Bind notifications to the invocation, never to a mutable shared caller ID.
pub(super) struct CallerNotifier<'a> {
    service: &'a AppService,
    actor: &'a str,
}

impl<'a> CallerNotifier<'a> {
    pub(super) fn new(service: &'a AppService, actor: &'a str) -> Self {
        Self { service, actor }
    }

    pub(super) fn authorize(&self) -> DomainResult<()> {
        if self.actor != "host_ui"
            && (self.service.mcp_write_guard().read_only
                || !self
                    .service
                    .storage
                    .get_or_create_client_grants(self.actor)?
                    .allow_reminders_write)
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "client is not authorized to send system notifications",
            ));
        }
        Ok(())
    }
}

#[async_trait]
impl NotificationBackend for CallerNotifier<'_> {
    async fn permission_status(&self) -> NotificationPermissionStatus {
        self.service.notifier.permission_status().await
    }

    async fn send_now(
        &self,
        title: &str,
        body: &str,
        on_click_url: Option<&str>,
    ) -> DomainResult<NotificationReceipt> {
        // A queued workflow may outlive the permission that admitted it.
        self.authorize()?;
        let id = Uuid::new_v4().to_string();
        self.service.storage.append_audit_log(
            self.actor,
            "send_notification",
            Some(&id),
            &serde_json::json!({}),
        )?;
        let result = self
            .service
            .notifier
            .send_now(title, body, on_click_url)
            .await;
        let status = match &result {
            Ok(receipt) => format!("{:?}", receipt.status),
            Err(err) => format!("{:?}", err.code),
        };
        self.service
            .audit_receipt(self.actor, "notification_result", &id, &status);
        result
    }
}
