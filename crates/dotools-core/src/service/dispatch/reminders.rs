use super::Request;
use crate::service::notifications::CallerNotifier;
use dotools_platform::NotificationBackend;
use dotools_protocol::{
    DomainError, DomainResult, ErrorCode, IpcPayload, ScheduleSpec, sha256_hex,
};
use std::collections::HashMap;

impl Request<'_> {
    // Linking is directional and revocable. Only this authenticated proxy can
    // also see the reminders it created before the user linked it.
    fn owns_reminder(&self, owner: Option<&str>) -> bool {
        owner == Some(self.client) || owner == Some(self.session)
    }

    fn require_reminder_owner(&self, id: &str) -> DomainResult<()> {
        if self
            .service
            .storage
            .get_reminder(id)?
            .is_some_and(|r| self.owns_reminder(r.created_by_client.as_deref()))
        {
            return Ok(());
        }
        // Don't disclose whether a reminder owned by another client exists.
        Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "cannot change another owner's reminder",
        ))
    }

    pub(super) async fn list_reminders(
        &self,
        include_inactive: bool,
        limit: Option<usize>,
        offset: usize,
    ) -> DomainResult<IpcPayload> {
        if !self.grants.allow_reminders_summary_read {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "client is not authorized to read reminders",
            ));
        }
        let (mut reminders, mut occurrences, permission_status) = self
            .service
            .reminders
            .list_reminders(include_inactive)
            .await?;
        if !self.grants.allow_reminders_body_read {
            reminders.retain(|r| self.owns_reminder(r.created_by_client.as_deref()));
            for r in &mut reminders {
                r.body = None;
            }
        }
        // Filter first so page size and next_offset do not reveal
        // other clients' reminders. Bound escaped JSON and history.
        let limit = limit.unwrap_or(50);
        if !(1..=50).contains(&limit) {
            return Err(DomainError::new(
                ErrorCode::ValidationFailed,
                "reminder limit must be 1–50",
            ));
        }
        let end = offset.saturating_add(limit);
        let next_offset = (end < reminders.len()).then_some(end);
        let mut reminders: Vec<_> = reminders.into_iter().skip(offset).take(limit).collect();
        for reminder in &mut reminders {
            // Oversized records from earlier versions remain reachable
            // by ID for editing or deletion.
            let title_end = reminder.title.char_indices().nth(200).map(|(pos, _)| pos);
            if let Some(pos) = title_end {
                reminder.title.truncate(pos);
            }
            if let Some(body) = &mut reminder.body {
                body.truncate(body.floor_char_boundary(4096));
            }
        }
        let mut counts: HashMap<_, _> = reminders
            .iter()
            .map(|r| (r.id.as_str(), (r.revision, 0usize)))
            .collect();
        occurrences.reverse();
        occurrences.retain_mut(|o| {
            o.error_message = None;
            counts
                .get_mut(o.reminder_id.as_str())
                .filter(|(revision, _)| *revision == o.definition_revision)
                .is_some_and(|(_, count)| {
                    *count += 1;
                    *count <= 8
                })
        });
        occurrences.reverse();
        Ok(IpcPayload::Reminders {
            reminders,
            occurrences,
            next_offset,
            permission_status,
        })
    }

    pub(super) async fn create_reminder(
        &self,
        title: String,
        body: Option<String>,
        schedule: ScheduleSpec,
        on_click_url: Option<String>,
    ) -> DomainResult<IpcPayload> {
        if !self.grants.allow_reminders_write {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "client is not authorized to create reminders",
            ));
        }
        let req_hash = sha256_hex(
            serde_json::json!({
                "op": "create_reminder",
                "title": title,
                "body": body,
                "schedule": schedule,
                "on_click_url": on_click_url,
            })
            .to_string()
            .as_bytes(),
        );
        // The idempotency record must commit in the same transaction as the reminder.
        let (mut reminder, occurrence, permission_status) = self
            .service
            .reminders
            .create_reminder_idempotent(
                Some(self.client.to_string()),
                self.meta.idempotency_key.as_deref(),
                Some(&req_hash),
                title,
                body,
                schedule,
                on_click_url,
            )
            .await?;
        if !self.grants.allow_reminders_body_read {
            reminder.body = None;
        }
        Ok(IpcPayload::ReminderMutated {
            reminder,
            occurrence,
            permission_status,
        })
    }

    pub(super) async fn update_reminder(
        &self,
        reminder_id: String,
        expected_revision: u64,
        title: Option<String>,
        body: Option<String>,
        schedule: Option<ScheduleSpec>,
    ) -> DomainResult<IpcPayload> {
        if !self.grants.allow_reminders_write {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "client is not authorized to update reminders",
            ));
        }
        self.require_reminder_owner(&reminder_id)?;
        let (mut reminder, occurrence, permission_status) = self
            .service
            .reminders
            .update_reminder_as(
                dotools_storage::reminders::ReminderMutation {
                    actor: self.client,
                    id: &reminder_id,
                    expected_revision,
                },
                title,
                body,
                schedule,
            )
            .await?;
        if !self.grants.allow_reminders_body_read {
            reminder.body = None;
        }
        Ok(IpcPayload::ReminderMutated {
            reminder,
            occurrence,
            permission_status,
        })
    }

    pub(super) fn delete_reminder(
        &self,
        reminder_id: String,
        expected_revision: u64,
    ) -> DomainResult<IpcPayload> {
        if !self.grants.allow_reminders_write {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "client is not authorized to delete reminders",
            ));
        }
        self.require_reminder_owner(&reminder_id)?;
        self.service.reminders.delete_reminder_as(
            dotools_storage::reminders::ReminderMutation {
                actor: self.client,
                id: &reminder_id,
                expected_revision,
            },
        )?;
        Ok(IpcPayload::ReminderDeleted { reminder_id })
    }

    pub(super) async fn send_notification(
        &self,
        title: String,
        body: String,
        on_click_url: Option<String>,
    ) -> DomainResult<IpcPayload> {
        if !self.grants.allow_reminders_write {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "client is not authorized to send system notifications",
            ));
        }
        if title.trim().is_empty() {
            return Err(DomainError::new(
                ErrorCode::ValidationFailed,
                "notification title cannot be empty",
            ));
        }
        if on_click_url.is_some() {
            return Err(DomainError::new(
                ErrorCode::PlatformUnsupported,
                "notification on_click_url is unavailable",
            ));
        }
        let receipt = CallerNotifier::new(self.service, self.client)
            .send_now(&title, &body, None)
            .await?;
        Ok(IpcPayload::NotificationSent {
            status: receipt.status,
            permission_status: receipt.permission_status,
        })
    }
}
