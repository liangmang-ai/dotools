use chrono::{DateTime, Duration, Utc};
use dotools_platform::NotificationBackend;
use dotools_protocol::{
    ActionSpec, DomainError, DomainResult, ErrorCode, IpcPayload, MissedPolicy,
    NotificationPermissionStatus, OccurrenceStatus, ReminderDefinition, ReminderDefinitionStatus,
    ReminderOccurrence, ScheduleSpec,
};
use dotools_storage::{IdempotencyLookup, PluginStore, Storage};
use jiff::tz::TimeZone;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

fn validate_text(title: Option<&str>, body: Option<&str>) -> DomainResult<()> {
    if title.is_some_and(|s| s.trim().is_empty() || s.chars().count() > 200) {
        return Err(DomainError::new(
            ErrorCode::ValidationFailed,
            "reminder title must contain 1–200 characters",
        ));
    }
    if body.is_some_and(|s| s.len() > 4096) {
        return Err(DomainError::new(
            ErrorCode::ValidationFailed,
            "reminder body exceeds 4096 UTF-8 bytes",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;

// No title, body or click action is needed to retry a receipt write.
struct PendingReceipt {
    daily: bool,
    occurrence: ReminderOccurrence,
    attempted_at: DateTime<Utc>,
}

impl PendingReceipt {
    fn new(
        def: &ReminderDefinition,
        occurrence: ReminderOccurrence,
        attempted_at: DateTime<Utc>,
    ) -> Self {
        Self {
            daily: def.schedule.is_recurring(),
            occurrence,
            attempted_at,
        }
    }
}

/// Maintains definitions, scheduled occurrences and OS delivery outcomes
/// across sleep and host restarts (PRD §8). SQLite calls are synchronous.
/// The host is responsible for checking the caller's access before mutations.
pub struct ReminderService {
    storage: Storage,
    notifier: Arc<dyn NotificationBackend>,
    last_clock: Mutex<Option<(DateTime<Utc>, TimeZone)>>,
    changes: tokio::sync::watch::Sender<()>,
    receipts: Mutex<std::collections::VecDeque<PendingReceipt>>,
}

impl ReminderService {
    /// Attaches a notification backend and recovers interrupted reminders.
    /// Recovery performs synchronous storage operations.
    pub fn new(storage: Storage, notifier: Arc<dyn NotificationBackend>) -> Self {
        let service = Self {
            storage,
            notifier,
            last_clock: Mutex::new(None),
            changes: tokio::sync::watch::channel(()).0,
            receipts: Mutex::default(),
        };
        service.recover_schedules();
        if let Err(error) = service.retime_daily_schedules(Utc::now(), None) {
            tracing::warn!("initial daily schedule reconciliation failed: {error}");
        }
        service
    }

    pub(crate) fn recover_schedules(&self) {
        if let Err(error) = self.storage.recover_schedules(|def, anchor| {
            daily_successor(def, anchor, NotificationPermissionStatus::NotDetermined)
        }) {
            tracing::warn!("reminder recovery failed: {error}");
        }
    }

    pub(crate) fn subscribe_changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.changes.subscribe()
    }

    /// Reads the operating system's current notification permission.
    pub async fn permission_status(&self) -> NotificationPermissionStatus {
        self.notifier.permission_status().await
    }

    /// Creates a definition and first attempt, returning both and the permission state.
    /// Supply the request key and hash together. An exact retry replays the original
    /// response even after its scheduled time. A different hash for that client's
    /// key yields `IdempotencyConflict`. Pass `None` as the actor for a local user.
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
        // Check existing idempotency cache FIRST so replaying an already-succeeded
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
        validate_text(Some(&title), body.as_deref())?;
        schedule.validate(now)?;
        let next_fire = compute_next_fire_time(&schedule, now)?;
        let perm = self.notifier.permission_status().await;

        if on_click_url.is_some() {
            return Err(DomainError::new(
                ErrorCode::PlatformUnsupported,
                "reminder on_click_url is unavailable",
            ));
        }

        let def = ReminderDefinition {
            id: Uuid::new_v4().to_string(),
            title,
            body,
            schedule,
            status: ReminderDefinitionStatus::Enabled,
            missed_policy: MissedPolicy::DeliverOnWake,
            on_click_action: None,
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
            daily_retry: 0,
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

        // Only prompt after a validated, new reminder is durably stored.
        // The permission dialog must not keep a creation request open.
        self.changes.send_replace(());
        self.notifier.prepare_reminder(perm);
        Ok((def, Some(occ), perm))
    }

    /// Creates a reminder and its first occurrence without a replay key.
    /// A successful insert records the permission state separately from delivery.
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

    /// Atomically updates reminder definition + replaces pending occurrence in one DB transaction.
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
        self.update_reminder_as(
            dotools_storage::reminders::ReminderMutation {
                actor: "host_ui",
                id: reminder_id,
                expected_revision,
            },
            title,
            body,
            schedule,
        )
        .await
    }

    pub(crate) async fn update_reminder_as(
        &self,
        change: dotools_storage::reminders::ReminderMutation<'_>,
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
        validate_text(title.as_deref(), body.as_deref())?;
        let reschedule = schedule.is_some();
        let (updated, occ) = self.storage.update_reminder_cas_with_occurrence(
            change,
            title,
            body,
            schedule,
            |updated_def, preserved_fire_at| {
                let next_fire = match preserved_fire_at {
                    Some(ts) => ts,
                    None if reschedule => compute_next_fire_time(&updated_def.schedule, now)?,
                    // A claimed delivery may be in flight or have an unknown
                    // outcome after restart. A text edit cannot replay it.
                    None => return Err(DomainError::new(
                        ErrorCode::RevisionConflict,
                        "no pending occurrence to edit; refresh the reminder or explicitly reschedule",
                    )),
                };
                Ok(Some(ReminderOccurrence {
                    occurrence_id: Uuid::new_v4().to_string(),
                    reminder_id: updated_def.id.clone(),
                    definition_revision: updated_def.revision,
                    daily_retry: 0,
                    scheduled_for: next_fire,
                    status: occurrence_status_for_permission(perm),
                    permission_status: perm,
                    os_notification_id: None,
                    error_message: None,
                    updated_at: now,
                }))
            },
        )?;
        self.changes.send_replace(());
        self.notifier.prepare_reminder(perm);
        Ok((updated, occ, perm))
    }

    /// Cancels the displayed revision and its pending deliveries. A stale edit fails.
    pub fn delete_reminder(&self, reminder_id: &str, expected_revision: u64) -> DomainResult<()> {
        self.storage
            .cancel_reminder_cas(reminder_id, expected_revision)?;
        self.changes.send_replace(());
        Ok(())
    }

    pub(crate) fn delete_reminder_as(
        &self,
        change: dotools_storage::reminders::ReminderMutation<'_>,
    ) -> DomainResult<()> {
        self.storage.cancel_reminder_as(change)?;
        self.changes.send_replace(());
        Ok(())
    }

    /// Returns definitions, all recorded attempts and the current notification permission.
    /// The inactive filter applies only to definitions. Callers enforce client visibility.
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

    fn refresh_local_schedules(&self, now: DateTime<Utc>, zone: TimeZone) -> DomainResult<()> {
        let mut previous = self.last_clock.lock().map_err(|_| {
            DomainError::new(ErrorCode::Internal, "reminder time zone lock poisoned")
        })?;
        let went_back = previous.as_ref().is_some_and(|(last, _)| now < *last);
        if went_back {
            // A forward jump may already have produced a successor years away,
            // even for a fixed-zone reminder whose wall time still matches.
            self.retime_daily_schedules(now, None)?;
        }
        if went_back || previous.as_ref().is_none_or(|(_, last)| *last != zone) {
            self.retime_daily_schedules(now, Some(&zone))?;
        }
        *previous = Some((now, zone));
        Ok(())
    }

    // At startup, reconcile fixed-zone schedules migrated from v1. Local
    // schedules use the zone observed by the scheduler on its first tick.
    fn retime_daily_schedules(
        &self,
        now: DateTime<Utc>,
        local: Option<&TimeZone>,
    ) -> DomainResult<()> {
        self.storage.retime_pending_reminders(|schedule, old| {
            let (ScheduleSpec::Daily {
                hour,
                minute,
                timezone,
                follow_current_timezone,
            }
            | ScheduleSpec::Weekdays {
                hour,
                minute,
                timezone,
                follow_current_timezone,
            }) = schedule
            else {
                return Ok(None);
            };
            // An already due occurrence belongs to the previous schedule.
            // Claim it with its original missed policy, then compute its
            // successor from the current zone in claim_and_reschedule.
            if old <= now {
                return Ok(None);
            }
            let follows = *follow_current_timezone || timezone.trim().eq_ignore_ascii_case("local");
            let target = match (follows, local) {
                (true, Some(zone)) => zone,
                (false, None) => &resolve_jiff_timezone(timezone, false)?,
                _ => return Ok(None),
            };
            // Leave room for daylight-saving transitions. A matching wall
            // time alone cannot validate a daily date in the distant future.
            let weekdays = matches!(schedule, ScheduleSpec::Weekdays { .. });
            if old - now <= Duration::hours(if weekdays { 96 } else { 48 })
                && next_recurring_fire_time(
                    *hour,
                    *minute,
                    target,
                    old - Duration::nanoseconds(1),
                    weekdays,
                )? == old
            {
                return Ok(None);
            }
            next_recurring_fire_time(
                *hour,
                *minute,
                target,
                now - Duration::nanoseconds(1),
                weekdays,
            )
            .map(Some)
        })
    }

    /// Processes due occurrences one claim at a time. Persists any daily successor
    /// before dispatch. An interrupted send stays unknown and is never replayed.
    /// The result counts processed attempts, including missed deliveries.
    pub async fn reconcile_due(&self, now: DateTime<Utc>) -> DomainResult<usize> {
        // Flush before looking for new claims: a one-shot may be the only row
        // and is deliberately absent from the due query after its claim.
        self.store_receipts([])?;
        self.refresh_local_schedules(now, system_timezone())?;
        // Do not mark a send in-flight or advance a daily recurrence while
        // waiting for the first authorization. Skip OS calls on idle ticks.
        if self.storage.list_due_occurrences(now)?.is_empty() {
            return Ok(0);
        }
        let permission = self.notifier.permission_status().await;
        let denied = permission == NotificationPermissionStatus::Denied;
        if !denied && !self.notifier.prepare_reminder(permission) {
            return Ok(0);
        }
        let mut processed = 0usize;
        let mut summary_items: Vec<(ReminderDefinition, ReminderOccurrence)> = Vec::new();

        while let Some((def, mut occ)) = self.storage.claim_and_reschedule(now, |def, occ| {
            (occ.daily_retry == 0 && def.schedule.is_recurring())
                .then(|| daily_successor(def, now, permission))
                .transpose()
        })? {
            if denied {
                occ.status = OccurrenceStatus::Missed;
                occ.permission_status = permission;
                occ.error_message = Some("notification permission denied".into());
                occ.updated_at = now;
                self.store_receipts([PendingReceipt::new(&def, occ, now)])?;
                processed += 1;
                continue;
            }
            // Friday's overdue attempt or retry must never ring over the weekend.
            // Its regular successor is already scheduled for the next weekday.
            if let ScheduleSpec::Weekdays {
                timezone,
                follow_current_timezone,
                ..
            } = &def.schedule
                && let Ok(ts) = jiff::Timestamp::new(now.timestamp(), 0)
                && weekend(
                    resolve_jiff_timezone(timezone, *follow_current_timezone)?
                        .to_datetime(ts)
                        .date(),
                )
            {
                occ.status = OccurrenceStatus::Missed;
                occ.updated_at = now;
                self.store_receipts([PendingReceipt::new(&def, occ, now)])?;
                processed += 1;
                continue;
            }
            let overdue_secs = (now - occ.scheduled_for).num_seconds();
            if overdue_secs > 300 {
                match def.missed_policy {
                    MissedPolicy::MarkMissedOnly => {
                        occ.status = OccurrenceStatus::Missed;
                        occ.error_message = Some("missed during sleep or shutdown".into());
                        occ.updated_at = now;
                        self.store_receipts([PendingReceipt::new(&def, occ, now)])?;
                        processed += 1;
                        continue;
                    }
                    MissedPolicy::DeliverOnWake
                        if overdue_secs >= 86_400
                            && permission == NotificationPermissionStatus::Granted
                            && occ.permission_status != NotificationPermissionStatus::Granted =>
                    {
                        // Preserve ordinary wake-up delivery. Batch day-old items
                        // first scheduled without permission after authorization.
                        summary_items.push((def, occ));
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
            self.store_receipts([PendingReceipt::new(&def, occ, now)])?;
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
            // Queue the whole batch before the first database write.
            processed += summary_items.len();
            self.store_receipts(summary_items.into_iter().map(|(def, mut occ)| {
                occ.status = receipt.status;
                occ.permission_status = receipt.permission_status;
                occ.os_notification_id = receipt.os_notification_id.clone();
                occ.error_message = receipt.detail.clone();
                occ.updated_at = Utc::now();
                PendingReceipt::new(&def, occ, now)
            }))?;
        }

        Ok(processed)
    }

    fn store_receipts(
        &self,
        receipts: impl IntoIterator<Item = PendingReceipt>,
    ) -> DomainResult<()> {
        let mut queue = self.receipts.lock().unwrap_or_else(|err| err.into_inner());
        queue.extend(receipts);
        while let Some(pending) = queue.front() {
            self.finalize(pending)?;
            queue.pop_front();
        }
        Ok(())
    }

    fn finalize(&self, pending: &PendingReceipt) -> DomainResult<()> {
        let occ = &pending.occurrence;
        let daily = pending.daily;
        let now = pending.attempted_at;
        // Only a definite failure is safe to retry. Count persisted attempts
        // for this revision so a restart cannot reset the backoff budget.
        if occ.status == OccurrenceStatus::Failed {
            const RETRY_DELAYS_SECONDS: [i64; 2] = [10, 60];
            let prior = if daily {
                usize::from(occ.daily_retry)
            } else {
                self.storage
                    .list_occurrences(Some(&occ.reminder_id))?
                    .into_iter()
                    .filter(|old| {
                        old.definition_revision == occ.definition_revision
                            && old.status == OccurrenceStatus::Failed
                    })
                    .count()
            };
            if let Some(delay) = RETRY_DELAYS_SECONDS.get(prior) {
                let retry = ReminderOccurrence {
                    occurrence_id: Uuid::new_v4().to_string(),
                    reminder_id: occ.reminder_id.clone(),
                    definition_revision: occ.definition_revision,
                    daily_retry: if daily { occ.daily_retry + 1 } else { 0 },
                    scheduled_for: now + Duration::seconds(*delay),
                    status: occurrence_status_for_permission(occ.permission_status),
                    permission_status: occ.permission_status,
                    os_notification_id: None,
                    error_message: None,
                    updated_at: now,
                };
                return self
                    .storage
                    .finalize_occurrence_and_schedule_next(occ, Some(&retry), None);
            }
        }
        self.storage.finalize_occurrence_and_schedule_next(
            occ,
            None,
            (!daily).then_some(occ.definition_revision),
        )
    }
}

fn daily_successor(
    def: &ReminderDefinition,
    now: DateTime<Utc>,
    perm: NotificationPermissionStatus,
) -> DomainResult<ReminderOccurrence> {
    Ok(ReminderOccurrence {
        occurrence_id: Uuid::new_v4().to_string(),
        reminder_id: def.id.clone(),
        definition_revision: def.revision,
        daily_retry: 0,
        scheduled_for: compute_next_fire_time(&def.schedule, now)?,
        status: occurrence_status_for_permission(perm),
        permission_status: perm,
        os_notification_id: None,
        error_message: None,
        updated_at: now,
    })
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

/// Computes next fire timestamp with full IANA TZDB & DST resolution via `jiff`.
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
        }
        | ScheduleSpec::Weekdays {
            hour,
            minute,
            timezone,
            follow_current_timezone,
        } => {
            let tz = resolve_jiff_timezone(timezone, *follow_current_timezone)?;
            next_recurring_fire_time(
                *hour,
                *minute,
                &tz,
                now,
                matches!(schedule, ScheduleSpec::Weekdays { .. }),
            )
        }
    }
}

fn weekend(date: jiff::civil::Date) -> bool {
    matches!(
        date.weekday(),
        jiff::civil::Weekday::Saturday | jiff::civil::Weekday::Sunday
    )
}

fn next_recurring_fire_time(
    hour: u8,
    minute: u8,
    tz: &TimeZone,
    now: DateTime<Utc>,
    weekdays: bool,
) -> DomainResult<DateTime<Utc>> {
    if hour > 23 || minute > 59 {
        return Err(DomainError::new(
            ErrorCode::ValidationFailed,
            "invalid daily hour/minute",
        ));
    }
    let now_ts = jiff::Timestamp::new(now.timestamp(), now.timestamp_subsec_nanos() as i32)
        .map_err(|e| {
            DomainError::new(
                ErrorCode::ValidationFailed,
                format!("invalid timestamp: {e}"),
            )
        })?;
    let zoned_now = tz.to_datetime(now_ts);
    let target_time = jiff::civil::time(hour as i8, minute as i8, 0, 0);

    // Advance wall dates rather than 24-hour intervals across DST transitions.
    let mut date = zoned_now.date();
    let ts = loop {
        if !weekdays || !weekend(date) {
            let candidate = tz
                .to_zoned_datetime(date.to_datetime(target_time))
                .map_err(|e| {
                    DomainError::new(ErrorCode::ValidationFailed, format!("tz error: {e}"))
                })?;
            if candidate.timestamp() > now_ts && (!weekdays || !weekend(candidate.date())) {
                break candidate.timestamp();
            }
        }
        date = date.tomorrow().map_err(|e| {
            DomainError::new(ErrorCode::ValidationFailed, format!("date overflow: {e}"))
        })?;
    };
    DateTime::<Utc>::from_timestamp(ts.as_second(), ts.subsec_nanosecond() as u32)
        .ok_or_else(|| DomainError::new(ErrorCode::ValidationFailed, "timestamp conversion failed"))
}

fn system_timezone() -> TimeZone {
    // Jiff's standard system zone cache can retain a stale zone for five minutes.
    let tz = std::env::var_os("TZ");
    TimeZone::try_system_with_tz_env(tz.as_ref().map(|v| v.as_encoded_bytes()))
        .unwrap_or_else(|_| TimeZone::system())
}

fn resolve_jiff_timezone(
    timezone: &str,
    follow_current_timezone: bool,
) -> DomainResult<jiff::tz::TimeZone> {
    let trimmed = timezone.trim();
    if follow_current_timezone || trimmed.eq_ignore_ascii_case("local") {
        return Ok(system_timezone());
    }
    if trimmed.eq_ignore_ascii_case("UTC")
        || trimmed.eq_ignore_ascii_case("Etc/UTC")
        || trimmed.eq_ignore_ascii_case("GMT")
    {
        return Ok(jiff::tz::TimeZone::UTC);
    }
    if trimmed.len() == 6
        && trimmed.is_ascii()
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
    jiff::tz::TimeZone::get(trimmed).map_err(|_| {
        DomainError::validation(
            "schedule.timezone · Unknown IANA timezone. Use Asia/Shanghai or UTC.",
            vec![dotools_protocol::ValidationIssue::new(
                "/schedule/timezone",
                "invalid_timezone",
                "Unknown IANA timezone",
                Some("Use an IANA timezone, e.g. Asia/Shanghai or UTC.".into()),
            )],
        )
    })
}
