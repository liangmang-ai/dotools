use chrono::{DateTime, Duration, NaiveTime, TimeZone, Utc};
use dotools_platform::NotificationBackend;
use dotools_protocol::{
    ActionSpec, DomainError, DomainResult, ErrorCode, MissedPolicy, NotificationPermissionStatus,
    OccurrenceStatus, ReminderDefinition, ReminderDefinitionStatus, ReminderOccurrence,
    ScheduleSpec,
};
use dotools_storage::Storage;
use std::sync::Arc;
use uuid::Uuid;

/// Three-dimensional reminder scheduler & wake/restart reconciler (PRD §8).
pub struct ReminderService {
    storage: Storage,
    notifier: Arc<dyn NotificationBackend>,
}

impl ReminderService {
    pub fn new(storage: Storage, notifier: Arc<dyn NotificationBackend>) -> Self {
        Self { storage, notifier }
    }

    pub async fn permission_status(&self) -> NotificationPermissionStatus {
        self.notifier.permission_status().await
    }

    pub async fn create_reminder(
        &self,
        actor_client_id: Option<String>,
        title: String,
        body: Option<String>,
        schedule: ScheduleSpec,
        on_click_url: Option<String>,
    ) -> DomainResult<(
        ReminderDefinition,
        ReminderOccurrence,
        NotificationPermissionStatus,
    )> {
        let now = Utc::now();
        if title.trim().is_empty() {
            return Err(DomainError::new(
                ErrorCode::ValidationFailed,
                "reminder title cannot be empty",
            ));
        }
        schedule.validate(now)?;
        let next_fire = compute_next_fire_time(&schedule, now)?;
        let perm = self.notifier.permission_status().await;

        let on_click_action = if let Some(u) = on_click_url {
            let parsed = url::Url::parse(&u).map_err(|e| {
                DomainError::new(ErrorCode::ValidationFailed, format!("invalid URL: {e}"))
            })?;
            if parsed.scheme() != "https" {
                return Err(DomainError::new(
                    ErrorCode::PermissionDenied,
                    "reminder on_click_url only allows https:// URLs",
                ));
            }
            Some(ActionSpec::OpenUrl { url: u })
        } else {
            None
        };

        let def = ReminderDefinition {
            id: Uuid::new_v4().to_string(),
            title,
            body,
            schedule,
            status: ReminderDefinitionStatus::Enabled,
            missed_policy: MissedPolicy::DeliverOnWake,
            on_click_action,
            revision: 1,
            created_by_client: actor_client_id,
            created_at: now,
            updated_at: now,
        };

        let occ_status =
            match perm {
                NotificationPermissionStatus::Denied
                | NotificationPermissionStatus::Unavailable => OccurrenceStatus::PendingSchedule,
                NotificationPermissionStatus::Granted
                | NotificationPermissionStatus::NotDetermined => OccurrenceStatus::Scheduled,
            };

        let occ = ReminderOccurrence {
            occurrence_id: Uuid::new_v4().to_string(),
            reminder_id: def.id.clone(),
            definition_revision: def.revision,
            scheduled_for: next_fire,
            status: occ_status,
            permission_status: perm,
            os_notification_id: None,
            error_message: matches!(
                perm,
                NotificationPermissionStatus::Denied | NotificationPermissionStatus::Unavailable
            )
            .then(|| "system notification permission denied or unavailable".into()),
            updated_at: now,
        };

        self.storage
            .insert_reminder_with_occurrence(&def, Some(&occ))?;
        Ok((def, occ, perm))
    }

    pub async fn update_reminder(
        &self,
        reminder_id: &str,
        expected_revision: u64,
        title: Option<String>,
        body: Option<String>,
        schedule: Option<ScheduleSpec>,
    ) -> DomainResult<(
        ReminderDefinition,
        Option<ReminderOccurrence>,
        NotificationPermissionStatus,
    )> {
        let updated = self.storage.update_reminder_cas(
            reminder_id,
            expected_revision,
            title,
            body,
            schedule,
        )?;
        let now = Utc::now();
        let perm = self.notifier.permission_status().await;
        let next_fire = compute_next_fire_time(&updated.schedule, now)?;
        let occ = ReminderOccurrence {
            occurrence_id: Uuid::new_v4().to_string(),
            reminder_id: updated.id.clone(),
            definition_revision: updated.revision,
            scheduled_for: next_fire,
            status: if matches!(
                perm,
                NotificationPermissionStatus::Denied | NotificationPermissionStatus::Unavailable
            ) {
                OccurrenceStatus::PendingSchedule
            } else {
                OccurrenceStatus::Scheduled
            },
            permission_status: perm,
            os_notification_id: None,
            error_message: None,
            updated_at: now,
        };
        self.storage.upsert_occurrence(&occ)?;
        Ok((updated, Some(occ), perm))
    }

    pub fn delete_reminder(&self, reminder_id: &str, expected_revision: u64) -> DomainResult<()> {
        self.storage
            .cancel_reminder_cas(reminder_id, expected_revision)
    }

    pub async fn list_reminders(
        &self,
        include_inactive: bool,
    ) -> DomainResult<(
        Vec<ReminderDefinition>,
        Vec<ReminderOccurrence>,
        NotificationPermissionStatus,
    )> {
        let defs = self.storage.list_reminders(include_inactive)?;
        let occs = self.storage.list_occurrences(None)?;
        let perm = self.notifier.permission_status().await;
        Ok((defs, occs, perm))
    }

    /// Reconciles and delivers all due occurrences; handles wake/missed policies and schedules next daily instance.
    pub async fn reconcile_due(&self, now: DateTime<Utc>) -> DomainResult<usize> {
        let due = self.storage.list_due_occurrences(now)?;
        let mut processed = 0usize;
        for mut occ in due {
            let Some(def) = self.storage.get_reminder(&occ.reminder_id)? else {
                continue;
            };
            if def.status != ReminderDefinitionStatus::Enabled
                || def.revision != occ.definition_revision
            {
                continue;
            }

            let overdue_secs = (now - occ.scheduled_for).num_seconds();
            if overdue_secs > 300 && def.missed_policy == MissedPolicy::MarkMissedOnly {
                occ.status = OccurrenceStatus::Missed;
                occ.updated_at = now;
                self.storage.upsert_occurrence(&occ)?;
                processed += 1;
                continue;
            }

            let body = def.body.as_deref().unwrap_or("");
            let url = match &def.on_click_action {
                Some(ActionSpec::OpenUrl { url }) => Some(url.as_str()),
                _ => None,
            };
            let receipt = self.notifier.send_now(&def.title, body, url).await?;
            occ.status = receipt.status;
            occ.permission_status = receipt.permission_status;
            occ.os_notification_id = receipt.os_notification_id;
            occ.error_message = receipt.detail;
            occ.updated_at = Utc::now();
            self.storage.upsert_occurrence(&occ)?;
            processed += 1;

            // Schedule next occurrence for recurring Daily reminders
            if let ScheduleSpec::Daily { .. } = def.schedule
                && let Ok(next_fire) =
                    compute_next_fire_time(&def.schedule, now + Duration::seconds(61))
            {
                let next_occ = ReminderOccurrence {
                    occurrence_id: Uuid::new_v4().to_string(),
                    reminder_id: def.id.clone(),
                    definition_revision: def.revision,
                    scheduled_for: next_fire,
                    status: OccurrenceStatus::Scheduled,
                    permission_status: receipt.permission_status,
                    os_notification_id: None,
                    error_message: None,
                    updated_at: Utc::now(),
                };
                let _ = self.storage.upsert_occurrence(&next_occ);
            }
        }
        Ok(processed)
    }
}

pub fn compute_next_fire_time(
    schedule: &ScheduleSpec,
    now: DateTime<Utc>,
) -> DomainResult<DateTime<Utc>> {
    match schedule {
        ScheduleSpec::RelativeSeconds { delay_seconds } => {
            Ok(now + Duration::seconds(*delay_seconds as i64))
        }
        ScheduleSpec::Absolute { fire_at, .. } => Ok(*fire_at),
        ScheduleSpec::Daily { hour, minute, .. } => {
            let local_now = chrono::Local::now();
            let target_time =
                NaiveTime::from_hms_opt(*hour as u32, *minute as u32, 0).ok_or_else(|| {
                    DomainError::new(ErrorCode::ValidationFailed, "invalid daily hour/minute")
                })?;
            let today_naive = local_now.date_naive().and_time(target_time);
            let candidate_local = chrono::Local
                .from_local_datetime(&today_naive)
                .earliest()
                .unwrap_or(local_now);
            let fire_local = if candidate_local <= local_now {
                candidate_local + Duration::days(1)
            } else {
                candidate_local
            };
            Ok(fire_local.with_timezone(&Utc))
        }
    }
}
