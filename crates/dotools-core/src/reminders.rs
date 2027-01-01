use chrono::{DateTime, Duration, FixedOffset, NaiveTime, TimeZone, Utc};
use dotools_platform::NotificationBackend;
use dotools_protocol::{
    ActionSpec, DomainError, DomainResult, ErrorCode, IpcPayload, MissedPolicy,
    NotificationPermissionStatus, OccurrenceStatus, ReminderDefinition, ReminderDefinitionStatus,
    ReminderOccurrence, ScheduleSpec,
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

        let idem_client = actor_client_id.as_deref().unwrap_or("host_ui");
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

    /// Reconciles and delivers all due occurrences atomically (P1-02, P1-05):
    /// 1. Atomically claims due occurrences into `OutcomeUnknown` inside an IMMEDIATE transaction
    ///    so concurrent reconcilers can never deliver twice.
    /// 2. Handles `MarkMissedOnly` and `SummarizeOnWake` missed policies.
    /// 3. Marks one-shot reminders `Completed` and schedules the next future `Daily` occurrence
    ///    even when an overdue occurrence is marked `Missed`.
    pub async fn reconcile_due(&self, now: DateTime<Utc>) -> DomainResult<usize> {
        let claimed = self.storage.claim_due_occurrences(now)?;
        let mut processed = 0usize;
        let mut summary_items: Vec<(ReminderDefinition, ReminderOccurrence)> = Vec::new();

        for (def, mut occ) in claimed {
            let overdue_secs = (now - occ.scheduled_for).num_seconds();
            if overdue_secs > 300 {
                match def.missed_policy {
                    MissedPolicy::MarkMissedOnly => {
                        occ.status = OccurrenceStatus::Missed;
                        occ.error_message = Some("missed during sleep or shutdown".into());
                        occ.updated_at = now;
                        self.storage.upsert_occurrence(&occ)?;
                        self.finalize_definition_or_reschedule(&def, now, occ.permission_status)?;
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
            self.storage.upsert_occurrence(&occ)?;
            self.finalize_definition_or_reschedule(&def, now, receipt.permission_status)?;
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
                self.storage.upsert_occurrence(&occ)?;
                self.finalize_definition_or_reschedule(&def, now, receipt.permission_status)?;
                processed += 1;
            }
        }

        Ok(processed)
    }

    fn finalize_definition_or_reschedule(
        &self,
        def: &ReminderDefinition,
        now: DateTime<Utc>,
        perm: NotificationPermissionStatus,
    ) -> DomainResult<()> {
        match &def.schedule {
            ScheduleSpec::Daily { .. } => {
                let next_fire = compute_next_fire_time(&def.schedule, now + Duration::seconds(61))?;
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
                self.storage.upsert_occurrence(&next_occ)?;
            }
            ScheduleSpec::RelativeSeconds { .. } | ScheduleSpec::Absolute { .. } => {
                self.storage
                    .complete_reminder_if_revision(&def.id, def.revision)?;
            }
        }
        Ok(())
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

/// Computes next fire timestamp respecting `now`, explicit fixed-offset/UTC/IANA-mapped
/// timezones, `follow_current_timezone`, and calendar-day stepping across DST transitions (P1-04).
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
            let target_time =
                NaiveTime::from_hms_opt(*hour as u32, *minute as u32, 0).ok_or_else(|| {
                    DomainError::new(ErrorCode::ValidationFailed, "invalid daily hour/minute")
                })?;

            if *follow_current_timezone || timezone.eq_ignore_ascii_case("local") {
                let local_now = now.with_timezone(&chrono::Local);
                let today_date = local_now.date_naive();
                let resolve_local = |date: chrono::NaiveDate| -> Option<DateTime<Utc>> {
                    let naive = date.and_time(target_time);
                    chrono::Local
                        .from_local_datetime(&naive)
                        .earliest()
                        .or_else(|| chrono::Local.from_local_datetime(&naive).latest())
                        .map(|dt| dt.with_timezone(&Utc))
                };
                if let Some(today_utc) = resolve_local(today_date)
                    && today_utc > now
                {
                    return Ok(today_utc);
                }
                let tomorrow_date = today_date.succ_opt().ok_or_else(|| {
                    DomainError::new(ErrorCode::ValidationFailed, "date overflow computing daily")
                })?;
                if let Some(tomorrow_utc) = resolve_local(tomorrow_date) {
                    return Ok(tomorrow_utc);
                }
                // DST gap fallback: advance 1 hour from naive time on tomorrow
                let fallback_naive = tomorrow_date.and_time(target_time) + Duration::hours(1);
                let resolved = chrono::Local
                    .from_local_datetime(&fallback_naive)
                    .earliest()
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|| now + Duration::days(1));
                Ok(resolved)
            } else {
                let offset = parse_timezone_offset(timezone)?;
                let zoned_now = now.with_timezone(&offset);
                let today_date = zoned_now.date_naive();
                let today_candidate = offset
                    .from_local_datetime(&today_date.and_time(target_time))
                    .single()
                    .ok_or_else(|| {
                        DomainError::new(ErrorCode::ValidationFailed, "ambiguous zoned time")
                    })?
                    .with_timezone(&Utc);
                if today_candidate > now {
                    return Ok(today_candidate);
                }
                let tomorrow_date = today_date.succ_opt().ok_or_else(|| {
                    DomainError::new(ErrorCode::ValidationFailed, "date overflow computing daily")
                })?;
                let tomorrow_candidate = offset
                    .from_local_datetime(&tomorrow_date.and_time(target_time))
                    .single()
                    .ok_or_else(|| {
                        DomainError::new(ErrorCode::ValidationFailed, "ambiguous zoned time")
                    })?
                    .with_timezone(&Utc);
                Ok(tomorrow_candidate)
            }
        }
    }
}

fn parse_timezone_offset(tz: &str) -> DomainResult<FixedOffset> {
    let trimmed = tz.trim();
    if trimmed.eq_ignore_ascii_case("UTC")
        || trimmed.eq_ignore_ascii_case("Etc/UTC")
        || trimmed.eq_ignore_ascii_case("GMT")
    {
        return Ok(FixedOffset::east_opt(0).expect("UTC offset"));
    }
    // Common non-DST IANA zones (Asia/Shanghai, Asia/Tokyo, Asia/Singapore, Asia/Hong_Kong, Asia/Seoul)
    match trimmed {
        "Asia/Shanghai" | "Asia/Hong_Kong" | "Asia/Singapore" | "Asia/Taipei" => {
            return Ok(FixedOffset::east_opt(8 * 3600).expect("+08:00"));
        }
        "Asia/Tokyo" | "Asia/Seoul" => {
            return Ok(FixedOffset::east_opt(9 * 3600).expect("+09:00"));
        }
        _ => {}
    }
    // Parse explicit ISO fixed offsets like "+08:00" or "-05:00"
    if trimmed.len() == 6
        && (trimmed.starts_with('+') || trimmed.starts_with('-'))
        && trimmed.as_bytes()[3] == b':'
        && let (Ok(h), Ok(m)) = (trimmed[1..3].parse::<i32>(), trimmed[4..6].parse::<i32>())
        && h <= 23
        && m <= 59
    {
        let secs = h * 3600 + m * 60;
        let signed = if trimmed.starts_with('-') {
            -secs
        } else {
            secs
        };
        if let Some(off) = FixedOffset::east_opt(signed) {
            return Ok(off);
        }
    }
    // Fallback to local current offset for other IANA strings when tzdb isn't bundled
    Ok(*chrono::Local::now().offset())
}
