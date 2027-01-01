use chrono::{DateTime, Duration, Utc};
use dotools_platform::NotificationBackend;
use dotools_protocol::{
    ActionSpec, DomainError, DomainResult, ErrorCode, IpcPayload, MissedPolicy,
    NotificationPermissionStatus, OccurrenceStatus, ReminderDefinition, ReminderDefinitionStatus,
    ReminderOccurrence, ScheduleSpec,
};
use dotools_storage::{IdempotencyLookup, PluginStore, Storage};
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

    #[allow(clippy::too_many_arguments)]
    pub async fn create_reminder_idempotent(
        &self,
        actor_client_id: Option<String>,
        idempotency_key: Option<&str>,
        request_hash: Option<&str>,
        title: String,
        body: Option<String>,
        schedule: ScheduleSpec,
        on_click_url: Option<String>,
    ) -> DomainResult<(
        ReminderDefinition,
        Option<ReminderOccurrence>,
        NotificationPermissionStatus,
    )> {
        let idem_client = actor_client_id.as_deref().unwrap_or("host_ui");
        // P1-02: Check existing idempotency cache FIRST so replaying an already-succeeded
        // Absolute reminder after its target time passed still replays instead of failing validation.
        if let (Some(key), Some(req_hash)) = (idempotency_key, request_hash)
            && let IdempotencyLookup::Matched(cached_json) =
                self.storage.check_idempotency(idem_client, key, req_hash)?
        {
            let cached: IpcPayload = serde_json::from_str(&cached_json).map_err(|e| {
                DomainError::new(ErrorCode::StorageError, format!("bad reminder cache: {e}"))
            })?;
            if let IpcPayload::ReminderMutated {
                reminder,
                occurrence,
                permission_status,
            } = cached
            {
                return Ok((reminder, occurrence, permission_status));
            }
        }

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
            created_by_client: actor_client_id.clone(),
            created_at: now,
            updated_at: now,
        };

        let occ_status = occurrence_status_for_permission(perm);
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

        let payload_json = if idempotency_key.is_some() {
            let payload = IpcPayload::ReminderMutated {
                reminder: def.clone(),
                occurrence: Some(occ.clone()),
                permission_status: perm,
            };
            Some(serde_json::to_string(&payload).map_err(|e| {
                DomainError::new(
                    ErrorCode::Internal,
                    format!("failed serializing reminder idempotency payload: {e}"),
                )
            })?)
        } else {
            None
        };

        if let Some(cached_json) = self.storage.insert_reminder_idempotent(
            idem_client,
            idempotency_key,
            request_hash,
            &def,
            Some(&occ),
            payload_json.as_deref(),
        )? {
            let cached: IpcPayload = serde_json::from_str(&cached_json).map_err(|e| {
                DomainError::new(ErrorCode::StorageError, format!("bad reminder cache: {e}"))
            })?;
            if let IpcPayload::ReminderMutated {
                reminder,
                occurrence,
                permission_status,
            } = cached
            {
                return Ok((reminder, occurrence, permission_status));
            }
        }

        Ok((def, Some(occ), perm))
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
        let (def, occ, perm) = self
            .create_reminder_idempotent(
                actor_client_id,
                None,
                None,
                title,
                body,
                schedule,
                on_click_url,
            )
            .await?;
        Ok((
            def,
            occ.expect("fresh reminder always creates initial occurrence"),
            perm,
        ))
    }

    /// Atomically updates reminder definition + replaces pending occurrence in one DB transaction (P1-03).
    /// Preserves the existing scheduled fire time when only title/body is edited.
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
        let perm = self.notifier.permission_status().await;
        let now = Utc::now();
        let (updated, occ) = self.storage.update_reminder_cas_with_occurrence(
            reminder_id,
            expected_revision,
            title,
            body,
            schedule,
            |updated_def, preserved_fire_at| {
                let next_fire = match preserved_fire_at {
                    Some(ts) => ts,
                    None => compute_next_fire_time(&updated_def.schedule, now)?,
                };
                Ok(Some(ReminderOccurrence {
                    occurrence_id: Uuid::new_v4().to_string(),
                    reminder_id: updated_def.id.clone(),
                    definition_revision: updated_def.revision,
                    scheduled_for: next_fire,
                    status: occurrence_status_for_permission(perm),
                    permission_status: perm,
                    os_notification_id: None,
                    error_message: None,
                    updated_at: now,
                }))
            },
        )?;
        Ok((updated, occ, perm))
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

    /// Reconciles and delivers due occurrences ONE AT A TIME (P1-01):
    /// 1. Atomically claims a single due occurrence into `OutcomeUnknown` so crashes mid-loop
    ///    never poison unrelated due occurrences.
    /// 2. Atomically records final delivery receipt AND completes one-shot / inserts next Daily
    ///    occurrence in ONE `IMMEDIATE` transaction.
    pub async fn reconcile_due(&self, now: DateTime<Utc>) -> DomainResult<usize> {
        let mut processed = 0usize;
        let mut summary_items: Vec<(ReminderDefinition, ReminderOccurrence)> = Vec::new();

        while let Some((def, mut occ)) = self.storage.claim_next_due_occurrence(now)? {
            let overdue_secs = (now - occ.scheduled_for).num_seconds();
            if overdue_secs > 300 {
                match def.missed_policy {
                    MissedPolicy::MarkMissedOnly => {
                        occ.status = OccurrenceStatus::Missed;
                        occ.error_message = Some("missed during sleep or shutdown".into());
                        occ.updated_at = now;
                        let (next_occ, complete_rev) =
                            build_followup(&def, now, occ.permission_status)?;
                        self.storage.finalize_occurrence_and_schedule_next(
                            &occ,
                            next_occ.as_ref(),
                            complete_rev,
                        )?;
                        processed += 1;
                        continue;
                    }
                    MissedPolicy::SummarizeOnWake => {
                        summary_items.push((def, occ));
                        continue;
                    }
                    MissedPolicy::DeliverOnWake => {}
                }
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
            let (next_occ, complete_rev) = build_followup(&def, now, receipt.permission_status)?;
            self.storage.finalize_occurrence_and_schedule_next(
                &occ,
                next_occ.as_ref(),
                complete_rev,
            )?;
            processed += 1;
        }

        if !summary_items.is_empty() {
            let summary_title = format!("DoTools: {} missed reminders", summary_items.len());
            let summary_body = summary_items
                .iter()
                .map(|(d, _)| d.title.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let receipt = self
                .notifier
                .send_now(&summary_title, &summary_body, None)
                .await?;
            for (def, mut occ) in summary_items {
                occ.status = receipt.status;
                occ.permission_status = receipt.permission_status;
                occ.os_notification_id = receipt.os_notification_id.clone();
                occ.error_message = receipt.detail.clone();
                occ.updated_at = Utc::now();
                let (next_occ, complete_rev) =
                    build_followup(&def, now, receipt.permission_status)?;
                self.storage.finalize_occurrence_and_schedule_next(
                    &occ,
                    next_occ.as_ref(),
                    complete_rev,
                )?;
                processed += 1;
            }
        }

        Ok(processed)
    }
}

fn build_followup(
    def: &ReminderDefinition,
    now: DateTime<Utc>,
    perm: NotificationPermissionStatus,
) -> DomainResult<(Option<ReminderOccurrence>, Option<u64>)> {
    match &def.schedule {
        ScheduleSpec::Daily { .. } => {
            // P1-02: Step strictly after `now` (1s) rather than 61s so reconciling a yesterday
            // missed reminder at 09:59:30 never skips today's 10:00 occurrence.
            let next_fire = compute_next_fire_time(&def.schedule, now + Duration::seconds(1))?;
            let next_occ = ReminderOccurrence {
                occurrence_id: Uuid::new_v4().to_string(),
                reminder_id: def.id.clone(),
                definition_revision: def.revision,
                scheduled_for: next_fire,
                status: occurrence_status_for_permission(perm),
                permission_status: perm,
                os_notification_id: None,
                error_message: None,
                updated_at: Utc::now(),
            };
            Ok((Some(next_occ), None))
        }
        ScheduleSpec::RelativeSeconds { .. } | ScheduleSpec::Absolute { .. } => {
            Ok((None, Some(def.revision)))
        }
    }
}

fn occurrence_status_for_permission(perm: NotificationPermissionStatus) -> OccurrenceStatus {
    match perm {
        NotificationPermissionStatus::Denied | NotificationPermissionStatus::Unavailable => {
            OccurrenceStatus::PendingSchedule
        }
        NotificationPermissionStatus::Granted | NotificationPermissionStatus::NotDetermined => {
            OccurrenceStatus::Scheduled
        }
    }
}

/// Computes next fire timestamp with full IANA TZDB & DST resolution via `jiff` (P1-02).
pub fn compute_next_fire_time(
    schedule: &ScheduleSpec,
    now: DateTime<Utc>,
) -> DomainResult<DateTime<Utc>> {
    match schedule {
        ScheduleSpec::RelativeSeconds { delay_seconds } => {
            Ok(now + Duration::seconds(*delay_seconds as i64))
        }
        ScheduleSpec::Absolute { fire_at, .. } => Ok(*fire_at),
        ScheduleSpec::Daily {
            hour,
            minute,
            timezone,
            follow_current_timezone,
        } => {
            if *hour > 23 || *minute > 59 {
                return Err(DomainError::new(
                    ErrorCode::ValidationFailed,
                    "invalid daily hour/minute",
                ));
            }
            let tz = resolve_jiff_timezone(timezone, *follow_current_timezone)?;
            let now_ts = jiff::Timestamp::new(now.timestamp(), now.timestamp_subsec_nanos() as i32)
                .map_err(|e| {
                    DomainError::new(
                        ErrorCode::ValidationFailed,
                        format!("invalid timestamp: {e}"),
                    )
                })?;
            let zoned_now = tz.to_datetime(now_ts);
            let target_time = jiff::civil::time(*hour as i8, *minute as i8, 0, 0);

            let today_dt = zoned_now.date().to_datetime(target_time);
            let today_zoned = tz.to_zoned_datetime(today_dt).map_err(|e| {
                DomainError::new(ErrorCode::ValidationFailed, format!("tz error: {e}"))
            })?;
            let chosen = if today_zoned.timestamp() > now_ts {
                today_zoned
            } else {
                let tomorrow = zoned_now.date().tomorrow().map_err(|e| {
                    DomainError::new(ErrorCode::ValidationFailed, format!("date overflow: {e}"))
                })?;
                tz.to_zoned_datetime(tomorrow.to_datetime(target_time))
                    .map_err(|e| {
                        DomainError::new(ErrorCode::ValidationFailed, format!("tz error: {e}"))
                    })?
            };
            let ts = chosen.timestamp();
            DateTime::<Utc>::from_timestamp(ts.as_second(), ts.subsec_nanosecond() as u32)
                .ok_or_else(|| {
                    DomainError::new(ErrorCode::ValidationFailed, "timestamp conversion failed")
                })
        }
    }
}

fn resolve_jiff_timezone(
    timezone: &str,
    follow_current_timezone: bool,
) -> DomainResult<jiff::tz::TimeZone> {
    let trimmed = timezone.trim();
    if follow_current_timezone || trimmed.eq_ignore_ascii_case("local") {
        return Ok(jiff::tz::TimeZone::system());
    }
    if trimmed.eq_ignore_ascii_case("UTC")
        || trimmed.eq_ignore_ascii_case("Etc/UTC")
        || trimmed.eq_ignore_ascii_case("GMT")
    {
        return Ok(jiff::tz::TimeZone::UTC);
    }
    if trimmed.len() == 6
        && (trimmed.starts_with('+') || trimmed.starts_with('-'))
        && trimmed.as_bytes()[3] == b':'
        && let (Ok(h), Ok(m)) = (trimmed[1..3].parse::<i32>(), trimmed[4..6].parse::<i32>())
        && h <= 23
        && m <= 59
    {
        let secs = (h * 3600 + m * 60) * if trimmed.starts_with('-') { -1 } else { 1 };
        let offset = jiff::tz::Offset::from_seconds(secs).map_err(|e| {
            DomainError::new(ErrorCode::ValidationFailed, format!("invalid offset: {e}"))
        })?;
        return Ok(jiff::tz::TimeZone::fixed(offset));
    }
    jiff::tz::TimeZone::get(trimmed).map_err(|e| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            format!("unknown IANA timezone `{trimmed}`: {e}"),
        )
    })
}
