use crate::plugins::{
    IdempotencyLookup, check_idempotency_tx, decode_sql_err, parse_ts_strict, ser_err, storage_err,
};
use chrono::{DateTime, Utc};
use dotools_protocol::{
    DomainError, DomainResult, ErrorCode, OccurrenceStatus, ReminderDefinition,
    ReminderDefinitionStatus, ReminderOccurrence, ScheduleSpec,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::sync::atomic::{AtomicBool, Ordering};

/// Preserve invalid legacy data for inspection without repeatedly claiming it.
pub(crate) fn quarantine_invalid_times(conn: &mut Connection) -> DomainResult<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    let paused = tx
        .execute(
            r#"UPDATE reminders SET status = '"paused"'
           WHERE status = '"enabled"' AND EXISTS (
             SELECT 1 FROM reminder_occurrences o WHERE o.reminder_id = reminders.id
             AND o.definition_revision = reminders.revision AND o.scheduled_for_ms IS NULL
             AND o.status IN ('"scheduled"', '"pending_schedule"')
           ) AND NOT EXISTS (
             SELECT 1 FROM reminder_occurrences o WHERE o.reminder_id = reminders.id
             AND o.definition_revision = reminders.revision AND o.scheduled_for_ms IS NOT NULL
             AND o.status IN ('"scheduled"', '"pending_schedule"')
           )"#,
            [],
        )
        .map_err(storage_err)?;
    let failed = tx.execute(
        r#"UPDATE reminder_occurrences SET status = '"failed"', error_message = 'invalid stored timestamp'
           WHERE scheduled_for_ms IS NULL AND status IN ('"scheduled"', '"pending_schedule"')"#, []
    ).map_err(storage_err)?;
    tx.commit().map_err(storage_err)?;
    if failed > 0 {
        tracing::warn!(paused, failed, "quarantined malformed reminder timestamps");
    }
    Ok(())
}

// Isolate malformed field values, but never mask SQL, I/O or transaction failures.
fn readable<T>(row: rusqlite::Result<T>) -> DomainResult<Option<T>> {
    crate::storage_error::readable(row, "reminders")
}

fn tracked<T>(row: rusqlite::Result<T>, skipped: &AtomicBool) -> DomainResult<Option<T>> {
    let record = readable(row)?;
    if record.is_none() {
        skipped.store(true, Ordering::Relaxed);
    }
    Ok(record)
}

/// Atomically checks idempotency, inserts reminder + initial occurrence, and records the idempotency cache.
#[allow(clippy::too_many_arguments)]
pub fn insert_reminder_idempotent(
    conn: &mut Connection,
    client_id: &str,
    idempotency_key: Option<&str>,
    request_hash: Option<&str>,
    def: &ReminderDefinition,
    occ: Option<&ReminderOccurrence>,
    response_json: Option<&str>,
) -> DomainResult<Option<String>> {
    if let Some(o) = occ
        && (o.reminder_id != def.id || o.definition_revision != def.revision)
    {
        return Err(DomainError::new(
            ErrorCode::ValidationFailed,
            "initial occurrence must match reminder definition id and revision",
        ));
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;

    if let (Some(key), Some(req_hash)) = (idempotency_key, request_hash)
        && let IdempotencyLookup::Matched(cached) =
            check_idempotency_tx(&tx, client_id, key, req_hash)?
    {
        return Ok(Some(cached));
    }

    insert_reminder_in_tx(&tx, def, occ)?;

    if let (Some(key), Some(req_hash), Some(resp)) = (idempotency_key, request_hash, response_json)
    {
        tx.execute(
            "INSERT INTO idempotency_records (client_id, idempotency_key, request_hash, response_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![client_id, key, req_hash, resp, Utc::now().to_rfc3339()],
        )
        .map_err(storage_err)?;
    }

    tx.commit().map_err(storage_err)?;
    Ok(None)
}

fn insert_reminder_in_tx(
    tx: &rusqlite::Transaction<'_>,
    def: &ReminderDefinition,
    occ: Option<&ReminderOccurrence>,
) -> DomainResult<()> {
    let sched_s = serde_json::to_string(&def.schedule).map_err(ser_err)?;
    let status_s = serde_json::to_string(&def.status).map_err(ser_err)?;
    let missed_s = serde_json::to_string(&def.missed_policy).map_err(ser_err)?;
    let click_s = def
        .on_click_action
        .as_ref()
        .map(|a| serde_json::to_string(a).map_err(ser_err))
        .transpose()?;

    tx.execute(
        "INSERT INTO reminders (
            id, title, body, schedule_json, status, missed_policy,
            on_click_action_json, revision, created_by_client, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            def.id,
            def.title,
            def.body,
            sched_s,
            status_s,
            missed_s,
            click_s,
            def.revision as i64,
            def.created_by_client,
            def.created_at.to_rfc3339(),
            def.updated_at.to_rfc3339(),
        ],
    )
    .map_err(storage_err)?;

    if let Some(o) = occ {
        upsert_occurrence_in_conn(tx, o)?;
    }
    crate::operations::append_audit_log(
        tx,
        def.created_by_client.as_deref().unwrap_or("host_ui"),
        "create_reminder",
        Some(&def.id),
        &serde_json::json!({"revision":def.revision}),
    )
}

/// Inserts the definition and optional initial delivery attempt in one transaction.
pub fn insert_reminder_with_occurrence(
    conn: &mut Connection,
    def: &ReminderDefinition,
    occ: Option<&ReminderOccurrence>,
) -> DomainResult<()> {
    if let Some(o) = occ
        && (o.reminder_id != def.id || o.definition_revision != def.revision)
    {
        return Err(DomainError::new(
            ErrorCode::ValidationFailed,
            "initial occurrence must match reminder definition id and revision",
        ));
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    insert_reminder_in_tx(&tx, def, occ)?;
    tx.commit().map_err(storage_err)?;
    Ok(())
}

/// Inserts or updates a reminder occurrence, forbidding regressions from terminal delivery states.
pub fn upsert_occurrence_in_conn(conn: &Connection, occ: &ReminderOccurrence) -> DomainResult<()> {
    let existing: Option<(String, String)> = conn
        .query_row(
            "SELECT reminder_id, status FROM reminder_occurrences WHERE occurrence_id = ?1",
            params![occ.occurrence_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(storage_err)?;

    if let Some((existing_rid, existing_status_s)) = existing {
        if existing_rid != occ.reminder_id {
            return Err(DomainError::new(
                ErrorCode::ValidationFailed,
                "occurrence_id belongs to a different reminder_id",
            ));
        }
        let prev: OccurrenceStatus =
            serde_json::from_str(&existing_status_s).map_err(crate::storage_decode_error)?;
        let is_terminal = matches!(
            prev,
            OccurrenceStatus::Delivered | OccurrenceStatus::Missed | OccurrenceStatus::Failed
        );
        if is_terminal && occ.status != prev {
            return Err(DomainError::new(
                ErrorCode::RevisionConflict,
                format!(
                    "cannot transition terminal occurrence status `{prev:?}` to `{:?}`",
                    occ.status
                ),
            ));
        }
    }

    let status_s = serde_json::to_string(&occ.status).map_err(ser_err)?;
    let perm_s = serde_json::to_string(&occ.permission_status).map_err(ser_err)?;
    conn.execute(
        "INSERT INTO reminder_occurrences (
            occurrence_id, reminder_id, definition_revision, scheduled_for,
            status, permission_status, os_notification_id, error_message, updated_at, scheduled_for_ms, daily_retry
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(occurrence_id) DO UPDATE SET
            status = excluded.status,
            permission_status = excluded.permission_status,
            os_notification_id = excluded.os_notification_id,
            error_message = excluded.error_message,
            updated_at = excluded.updated_at",
        params![
            occ.occurrence_id,
            occ.reminder_id,
            occ.definition_revision as i64,
            occ.scheduled_for.to_rfc3339(),
            status_s,
            perm_s,
            occ.os_notification_id,
            occ.error_message,
            occ.updated_at.to_rfc3339(),
            occ.scheduled_for.timestamp_millis(),
            occ.daily_retry,
        ],
    )
    .map_err(storage_err)?;
    Ok(())
}

/// Loads a reminder definition by ID, including inactive definitions.
pub fn get_reminder(conn: &Connection, id: &str) -> DomainResult<Option<ReminderDefinition>> {
    query_reminder(conn, id).map_err(storage_err)
}

fn query_reminder(conn: &Connection, id: &str) -> rusqlite::Result<Option<ReminderDefinition>> {
    conn.query_row(
        "SELECT id, title, body, schedule_json, status, missed_policy,
                on_click_action_json, revision, created_by_client, created_at, updated_at
         FROM reminders WHERE id = ?1",
        params![id],
        row_to_reminder,
    )
    .optional()
}

/// Lists enabled definitions, optionally including inactive reminders.
pub fn list_reminders(
    conn: &Connection,
    include_inactive: bool,
) -> DomainResult<Vec<ReminderDefinition>> {
    list_reminders_checked(conn, include_inactive, &AtomicBool::new(false))
}

pub(crate) fn list_reminders_checked(
    conn: &Connection,
    include_inactive: bool,
    skipped: &AtomicBool,
) -> DomainResult<Vec<ReminderDefinition>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, title, body, schedule_json, status, missed_policy,
                    on_click_action_json, revision, created_by_client, created_at, updated_at
             FROM reminders ORDER BY updated_at DESC, id ASC",
        )
        .map_err(storage_err)?;
    let rows = stmt.query_map([], row_to_reminder).map_err(storage_err)?;
    let mut out = Vec::new();
    for r in rows {
        let Some(def) = tracked(r, skipped)? else {
            continue;
        };
        if !include_inactive && def.status != ReminderDefinitionStatus::Enabled {
            continue;
        }
        out.push(def);
    }
    Ok(out)
}

/// Lists delivery attempts in scheduled order for one reminder or all reminders.
pub fn list_occurrences(
    conn: &Connection,
    reminder_id: Option<&str>,
) -> DomainResult<Vec<ReminderOccurrence>> {
    list_occurrences_checked(conn, reminder_id, &AtomicBool::new(false))
}

pub(crate) fn list_occurrences_checked(
    conn: &Connection,
    reminder_id: Option<&str>,
    skipped: &AtomicBool,
) -> DomainResult<Vec<ReminderOccurrence>> {
    let mut out = Vec::new();
    if let Some(rid) = reminder_id {
        let mut stmt = conn
            .prepare(
                "SELECT occurrence_id, reminder_id, definition_revision, scheduled_for,
                        status, permission_status, os_notification_id, error_message, updated_at, daily_retry
                 FROM reminder_occurrences WHERE reminder_id = ?1 ORDER BY scheduled_for_ms ASC",
            )
            .map_err(storage_err)?;
        for r in stmt
            .query_map(params![rid], row_to_occurrence)
            .map_err(storage_err)?
        {
            out.extend(tracked(r, skipped)?);
        }
    } else {
        let mut stmt = conn
            .prepare(
                "SELECT occurrence_id, reminder_id, definition_revision, scheduled_for,
                        status, permission_status, os_notification_id, error_message, updated_at, daily_retry
                 FROM reminder_occurrences ORDER BY scheduled_for_ms ASC",
            )
            .map_err(storage_err)?;
        for r in stmt.query_map([], row_to_occurrence).map_err(storage_err)? {
            out.extend(tracked(r, skipped)?);
        }
    }
    Ok(out)
}

/// Identifies a reminder revision and the actor requesting a change.
pub struct ReminderMutation<'a> {
    /// ID of the reminder being edited or cancelled.
    pub id: &'a str,
    /// Revision observed when the reminder was displayed for editing.
    pub expected_revision: u64,
    /// Client or local user identity to record in the audit log.
    pub actor: &'a str,
}

/// Changes the current definition and replaces its pending occurrence atomically.
/// The builder runs inside the write transaction and receives the previous fire
/// time for text-only edits when available. A stale revision fails with `RevisionConflict`.
pub(crate) fn update_reminder_cas_with_occurrence(
    conn: &mut Connection,
    change: ReminderMutation<'_>,
    title: Option<String>,
    body: Option<String>,
    schedule: Option<ScheduleSpec>,
    new_occurrence_builder: impl FnOnce(
        &ReminderDefinition,
        Option<DateTime<Utc>>,
    ) -> DomainResult<Option<ReminderOccurrence>>,
) -> DomainResult<(ReminderDefinition, Option<ReminderOccurrence>)> {
    let ReminderMutation {
        id: reminder_id,
        expected_revision,
        actor,
    } = change;
    let now = Utc::now();
    let now_str = now.to_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    let mut current = get_reminder(&tx, reminder_id)?.ok_or_else(|| {
        DomainError::new(
            ErrorCode::NotFound,
            format!("reminder `{reminder_id}` not found"),
        )
    })?;
    if matches!(
        current.status,
        ReminderDefinitionStatus::Cancelled
            | ReminderDefinitionStatus::Completed
            | ReminderDefinitionStatus::Failed
    ) {
        return Err(DomainError::new(
            ErrorCode::RevisionConflict,
            format!(
                "reminder `{reminder_id}` is `{:?}` and cannot be updated",
                current.status
            ),
        ));
    }
    if current.revision != expected_revision {
        return Err(DomainError::revision_conflict(
            expected_revision,
            current.revision,
        ));
    }
    if let Some(t) = title {
        if t.trim().is_empty() {
            return Err(DomainError::new(
                ErrorCode::ValidationFailed,
                "reminder title cannot be empty",
            ));
        }
        current.title = t;
    }
    if let Some(b) = body {
        current.body = Some(b);
    }
    let schedule_changed = schedule.is_some();
    if let Some(s) = schedule {
        s.validate(now)?;
        current.schedule = s;
    }

    let scheduled_s = serde_json::to_string(&OccurrenceStatus::Scheduled).map_err(ser_err)?;
    let pending_s = serde_json::to_string(&OccurrenceStatus::PendingSchedule).map_err(ser_err)?;
    let preserved_fire_at: Option<DateTime<Utc>> = if !schedule_changed {
        tx.query_row(
            "SELECT scheduled_for FROM reminder_occurrences
             WHERE reminder_id = ?1 AND definition_revision = ?2 AND status IN (?3, ?4)
               AND daily_retry = 0
             ORDER BY scheduled_for_ms ASC LIMIT 1",
            params![reminder_id, current.revision as i64, scheduled_s, pending_s],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(storage_err)?
        .and_then(|s| parse_ts_strict(&s).ok())
    } else {
        None
    };

    current.revision += 1;
    current.updated_at = now;

    let new_occ = new_occurrence_builder(&current, preserved_fire_at)?;
    // A quarantined time must be replaced explicitly. Never re-enable on a
    // title-only edit, or before a new occurrence can be committed atomically.
    if current.status == ReminderDefinitionStatus::Paused && schedule_changed && new_occ.is_some() {
        current.status = ReminderDefinitionStatus::Enabled;
    }

    let sched_s = serde_json::to_string(&current.schedule).map_err(ser_err)?;
    tx.execute(
        "UPDATE reminders SET title = ?1, body = ?2, schedule_json = ?3, revision = ?4, updated_at = ?5, status = ?7 WHERE id = ?6",
        params![
            current.title,
            current.body,
            sched_s,
            current.revision as i64,
            now_str,
            reminder_id,
            serde_json::to_string(&current.status).map_err(ser_err)?,
        ],
    )
    .map_err(storage_err)?;

    let missed_s = serde_json::to_string(&OccurrenceStatus::Missed).map_err(ser_err)?;
    tx.execute(
        "UPDATE reminder_occurrences
         SET status = ?1, error_message = 'superseded by reminder update', updated_at = ?2
         WHERE reminder_id = ?3 AND definition_revision < ?4 AND status IN (?5, ?6)",
        params![
            missed_s,
            now_str,
            reminder_id,
            current.revision as i64,
            scheduled_s,
            pending_s,
        ],
    )
    .map_err(storage_err)?;

    if let Some(ref occ) = new_occ {
        upsert_occurrence_in_conn(&tx, occ)?;
    }

    crate::operations::append_audit_log(
        &tx,
        actor,
        "update_reminder",
        Some(reminder_id),
        &serde_json::json!({"revision": current.revision}),
    )?;
    tx.commit().map_err(storage_err)?;
    Ok((current, new_occ))
}

/// Marks a one-shot reminder definition as Completed after its occurrence finishes.
fn complete_reminder_if_revision(
    conn: &Connection,
    reminder_id: &str,
    expected_revision: u64,
) -> DomainResult<()> {
    let completed_s =
        serde_json::to_string(&ReminderDefinitionStatus::Completed).map_err(ser_err)?;
    let enabled_s = serde_json::to_string(&ReminderDefinitionStatus::Enabled).map_err(ser_err)?;
    conn.execute(
        "UPDATE reminders SET status = ?1, updated_at = ?2
         WHERE id = ?3 AND revision = ?4 AND status = ?5",
        params![
            completed_s,
            Utc::now().to_rfc3339(),
            reminder_id,
            expected_revision as i64,
            enabled_s,
        ],
    )
    .map_err(storage_err)?;
    Ok(())
}

/// Cancels a reminder with CAS and invalidates all pending/scheduled occurrences.
pub fn cancel_reminder_cas(
    conn: &mut Connection,
    change: ReminderMutation<'_>,
) -> DomainResult<()> {
    let ReminderMutation {
        id: reminder_id,
        expected_revision,
        actor,
    } = change;
    let now_str = Utc::now().to_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    let current = get_reminder(&tx, reminder_id)?.ok_or_else(|| {
        DomainError::new(
            ErrorCode::NotFound,
            format!("reminder `{reminder_id}` not found"),
        )
    })?;
    if current.revision != expected_revision {
        return Err(DomainError::revision_conflict(
            expected_revision,
            current.revision,
        ));
    }
    let cancelled_s =
        serde_json::to_string(&ReminderDefinitionStatus::Cancelled).map_err(ser_err)?;
    tx.execute(
        "UPDATE reminders SET status = ?1, revision = revision + 1, updated_at = ?2,
         title = '', body = NULL, on_click_action_json = NULL WHERE id = ?3",
        params![cancelled_s, now_str, reminder_id],
    )
    .map_err(storage_err)?;

    let scheduled_s = serde_json::to_string(&OccurrenceStatus::Scheduled).map_err(ser_err)?;
    let pending_s = serde_json::to_string(&OccurrenceStatus::PendingSchedule).map_err(ser_err)?;
    let missed_s = serde_json::to_string(&OccurrenceStatus::Missed).map_err(ser_err)?;
    tx.execute(
        "UPDATE reminder_occurrences
         SET status = ?1, error_message = 'reminder cancelled', updated_at = ?2
         WHERE reminder_id = ?3 AND status IN (?4, ?5)",
        params![missed_s, now_str, reminder_id, scheduled_s, pending_s],
    )
    .map_err(storage_err)?;

    // Keep a content-free acknowledgement for idempotent retries. Deleting
    // the key outright would let a delayed retry create the reminder again.
    let tombstone = get_reminder(&tx, reminder_id)?.ok_or_else(|| {
        DomainError::new(ErrorCode::StorageError, "cancelled reminder disappeared")
    })?;
    tx.execute(
        "UPDATE idempotency_records SET response_json =
            json_set(json_remove(response_json, '$.occurrence'), '$.reminder', json(?1))
         WHERE CASE WHEN json_valid(response_json) THEN
             json_extract(response_json, '$.kind') = 'reminder_mutated'
             AND json_extract(response_json, '$.reminder.id') = ?2 END",
        params![
            serde_json::to_string(&tombstone).map_err(ser_err)?,
            reminder_id
        ],
    )
    .map_err(storage_err)?;
    crate::operations::append_audit_log(
        &tx,
        actor,
        "delete_reminder",
        Some(reminder_id),
        &serde_json::json!({"revision": tombstone.revision}),
    )?;
    tx.commit().map_err(storage_err)?;
    crate::checkpoint_after_delete(conn);
    Ok(())
}

/// Atomically claims at most ONE due occurrence into `OutcomeUnknown` inside an IMMEDIATE
/// transaction so a crash during delivery can never poison unrelated due occurrences.
pub fn claim_next_due_occurrence(
    conn: &mut Connection,
    now: DateTime<Utc>,
) -> DomainResult<Option<(ReminderDefinition, ReminderOccurrence)>> {
    claim_and_reschedule(conn, now, |_, _| Ok(None))
}

pub(crate) fn claim_and_reschedule(
    conn: &mut Connection,
    now: DateTime<Utc>,
    next: impl Fn(&ReminderDefinition, &ReminderOccurrence) -> DomainResult<Option<ReminderOccurrence>>,
) -> DomainResult<Option<(ReminderDefinition, ReminderOccurrence)>> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    // After sleep or a time-zone change, the next normal delivery supersedes
    // any retry from the previous day. Expire it before either row is claimed.
    tx.execute(
        r#"UPDATE reminder_occurrences AS retry SET status = '"missed"', updated_at = ?1
           WHERE daily_retry > 0 AND status IN ('"scheduled"', '"pending_schedule"')
           AND EXISTS (
               SELECT 1 FROM reminder_occurrences regular
               WHERE regular.reminder_id = retry.reminder_id
               AND regular.definition_revision = retry.definition_revision
               AND regular.daily_retry = 0
               AND regular.status IN ('"scheduled"', '"pending_schedule"')
               AND regular.scheduled_for_ms <= ?2
           )"#,
        params![now.to_rfc3339(), now.timestamp_millis()],
    )
    .map_err(storage_err)?;
    let due = list_due_occurrences(&tx, now)?;
    let unknown_s = serde_json::to_string(&OccurrenceStatus::OutcomeUnknown).map_err(ser_err)?;
    let scheduled_s = serde_json::to_string(&OccurrenceStatus::Scheduled).map_err(ser_err)?;
    let pending_s = serde_json::to_string(&OccurrenceStatus::PendingSchedule).map_err(ser_err)?;
    let now_s = now.to_rfc3339();

    for mut occ in due {
        let Some(def) = readable(query_reminder(&tx, &occ.reminder_id))?.flatten() else {
            continue;
        };
        let successor = match next(&def, &occ) {
            Err(e) if e.code == ErrorCode::ValidationFailed => {
                tracing::warn!("skipping invalid daily reminder schedule");
                continue;
            }
            result => result?,
        };
        let affected = tx
            .execute(
                "UPDATE reminder_occurrences
                 SET status = ?1, error_message = 'claimed for delivery', updated_at = ?2
                 WHERE occurrence_id = ?3 AND status IN (?4, ?5)",
                params![unknown_s, now_s, occ.occurrence_id, scheduled_s, pending_s],
            )
            .map_err(storage_err)?;
        if affected == 1
            && def.status == ReminderDefinitionStatus::Enabled
            && def.revision == occ.definition_revision
        {
            occ.status = OccurrenceStatus::OutcomeUnknown;
            occ.updated_at = now;
            if let Some(successor) = successor {
                upsert_occurrence_in_conn(&tx, &successor)?;
            }
            tx.commit().map_err(storage_err)?;
            return Ok(Some((def, occ)));
        }
    }
    tx.commit().map_err(storage_err)?;
    Ok(None)
}

pub(crate) fn recover_schedules(
    conn: &mut Connection,
    next: impl Fn(&ReminderDefinition, DateTime<Utc>) -> DomainResult<ReminderOccurrence>,
) -> DomainResult<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    let missing = {
        let mut statement = tx.prepare(
            r#"SELECT r.id, r.title, r.body, r.schedule_json, r.status, r.missed_policy,
                      r.on_click_action_json, r.revision, r.created_by_client, r.created_at,
                      r.updated_at, MAX(o.scheduled_for_ms),
                      COUNT(*) FILTER (WHERE o.status = '"outcome_unknown"') > 0
               FROM reminders r LEFT JOIN reminder_occurrences o
                 ON o.reminder_id = r.id AND o.definition_revision = r.revision
               WHERE r.status = '"enabled"' GROUP BY r.id
               HAVING COUNT(*) FILTER (WHERE o.daily_retry = 0 AND o.status IN ('"scheduled"', '"pending_schedule"')) = 0"#,
        ).map_err(storage_err)?;
        let mut missing = Vec::new();
        for row in statement
            .query_map([], |row| {
                Ok((
                    row_to_reminder(row)?,
                    row.get::<_, Option<i64>>(11)?,
                    row.get::<_, bool>(12)?,
                ))
            })
            .map_err(storage_err)?
        {
            missing.extend(readable(row)?);
        }
        missing
    };
    for (def, last, interrupted) in missing {
        if !matches!(def.schedule, ScheduleSpec::Daily { .. }) {
            // A previous host could have exited after sending but before
            // recording a receipt. Retain the ambiguous claim, never resend.
            if interrupted {
                complete_reminder_if_revision(&tx, &def.id, def.revision)?;
            }
            continue;
        }
        // Never re-send an ambiguous claim. An overdue successor is still
        // eligible for the definition's normal missed-delivery policy.
        let anchor = last
            .and_then(DateTime::from_timestamp_millis)
            .unwrap_or(def.updated_at);
        match next(&def, anchor) {
            Ok(occ) => upsert_occurrence_in_conn(&tx, &occ)?,
            Err(e) if e.code == ErrorCode::ValidationFailed => {
                tracing::warn!("skipping invalid daily reminder during recovery");
            }
            Err(e) => return Err(e),
        }
    }
    tx.commit().map_err(storage_err)
}

pub(crate) fn retime_pending_reminders(
    conn: &mut Connection,
    next: impl Fn(&ScheduleSpec, DateTime<Utc>) -> DomainResult<Option<DateTime<Utc>>>,
) -> DomainResult<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    let mut changes = Vec::new();
    {
        let mut statement = tx
            .prepare(
                r#"SELECT o.occurrence_id, o.scheduled_for, r.schedule_json
               FROM reminder_occurrences o JOIN reminders r
                 ON o.reminder_id = r.id AND o.definition_revision = r.revision
               WHERE r.status = '"enabled"' AND o.daily_retry = 0
                 AND o.status IN ('"scheduled"', '"pending_schedule"')"#,
            )
            .map_err(storage_err)?;
        let rows = statement
            .query_map([], |row| {
                let time: String = row.get(1)?;
                let schedule: String = row.get(2)?;
                Ok((
                    row.get::<_, String>(0)?,
                    parse_ts_strict(&time).map_err(|e| decode_sql_err(1, e))?,
                    serde_json::from_str(&schedule).map_err(|e| decode_sql_err(2, e))?,
                ))
            })
            .map_err(storage_err)?;
        for row in rows {
            let Some((id, old, schedule)) = readable(row)? else {
                continue;
            };
            match next(&schedule, old) {
                Ok(Some(time)) => changes.push((id, time)),
                Ok(None) => {}
                Err(e) if e.code == ErrorCode::ValidationFailed => {
                    tracing::warn!("skipping invalid daily reminder during time zone update");
                }
                Err(e) => return Err(e),
            }
        }
    }
    for (id, time) in changes {
        tx.execute(
            "UPDATE reminder_occurrences SET scheduled_for = ?1, scheduled_for_ms = ?2,
                    updated_at = ?3 WHERE occurrence_id = ?4",
            params![
                time.to_rfc3339(),
                time.timestamp_millis(),
                Utc::now().to_rfc3339(),
                id
            ],
        )
        .map_err(storage_err)?;
    }
    tx.commit().map_err(storage_err)
}

/// Commit the receipt together with a retry or the terminal one-shot status.
pub(crate) fn finalize_occurrence_and_schedule_next(
    conn: &mut Connection,
    occ: &ReminderOccurrence,
    next_occ: Option<&ReminderOccurrence>,
    complete_def_revision: Option<u64>,
) -> DomainResult<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    // A delayed receipt must not recreate a deleted occurrence, overwrite a
    // cancellation or enqueue the same retry after an ambiguous commit.
    if !tx
        .query_row(
            r#"SELECT EXISTS(SELECT 1 FROM reminder_occurrences
           WHERE occurrence_id=?1 AND reminder_id=?2 AND definition_revision=?3
           AND status='"outcome_unknown"' AND error_message='claimed for delivery'
           AND EXISTS (SELECT 1 FROM reminders WHERE id=?2 AND status <> '"cancelled"'))"#,
            params![
                occ.occurrence_id,
                occ.reminder_id,
                occ.definition_revision as i64
            ],
            |row| row.get::<_, bool>(0),
        )
        .map_err(storage_err)?
    {
        return Ok(());
    }
    upsert_occurrence_in_conn(&tx, occ)?;
    crate::operations::append_audit_log(
        &tx,
        "scheduler",
        "reminder_occurrence",
        Some(&occ.reminder_id),
        &serde_json::json!({"status":occ.status}),
    )?;
    if let Some(next) = next_occ
        && let Some(def) = get_reminder(&tx, &occ.reminder_id)?
        && def.revision == occ.definition_revision
        && def.status == ReminderDefinitionStatus::Enabled
        && (next.daily_retry == 0
            || tx
                .query_row(
                    r#"SELECT COALESCE(MIN(scheduled_for_ms) > ?3, 0)
               FROM reminder_occurrences
               WHERE reminder_id = ?1 AND definition_revision = ?2 AND daily_retry = 0
                 AND status IN ('"scheduled"', '"pending_schedule"')"#,
                    params![
                        occ.reminder_id,
                        occ.definition_revision as i64,
                        next.scheduled_for.timestamp_millis()
                    ],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(storage_err)?)
    {
        upsert_occurrence_in_conn(&tx, next)?;
    }
    if let Some(rev) = complete_def_revision {
        let terminal = if occ.status == OccurrenceStatus::Failed {
            ReminderDefinitionStatus::Failed
        } else {
            ReminderDefinitionStatus::Completed
        };
        let terminal_s = serde_json::to_string(&terminal).map_err(ser_err)?;
        let enabled_s =
            serde_json::to_string(&ReminderDefinitionStatus::Enabled).map_err(ser_err)?;
        tx.execute(
            "UPDATE reminders SET status = ?1, updated_at = ?2
             WHERE id = ?3 AND revision = ?4 AND status = ?5",
            params![
                terminal_s,
                Utc::now().to_rfc3339(),
                occ.reminder_id,
                rev as i64,
                enabled_s,
            ],
        )
        .map_err(storage_err)?;
    }
    tx.commit().map_err(storage_err)?;
    Ok(())
}

pub(crate) fn reminder_deadline(
    conn: &Connection,
    after: DateTime<Utc>,
    skipped: &AtomicBool,
) -> DomainResult<(bool, Option<DateTime<Utc>>)> {
    // Use the indexed millisecond column for ordering, then the original
    // timestamp to avoid a tight retry in the final fraction of a millisecond.
    let mut stmt = conn
        .prepare(
            r#"SELECT o.occurrence_id, o.reminder_id, o.definition_revision, o.scheduled_for,
                    o.status, o.permission_status, o.os_notification_id, o.error_message, o.updated_at, o.daily_retry,
                    r.id, r.title, r.body, r.schedule_json, r.status, r.missed_policy,
                    r.on_click_action_json, r.revision, r.created_by_client, r.created_at, r.updated_at
        FROM reminder_occurrences o JOIN reminders r
          ON r.id = o.reminder_id AND r.revision = o.definition_revision
        WHERE r.status = '"enabled"' AND o.status IN ('"pending_schedule"', '"scheduled"')
          AND o.scheduled_for_ms IS NOT NULL ORDER BY o.scheduled_for_ms ASC"#,
        )
        .map_err(storage_err)?;
    let times = stmt.query_map([], scheduled_row).map_err(storage_err)?;
    let mut overdue = false;
    for row in times {
        let Some(occ) = tracked(row, skipped)? else {
            continue;
        };
        let time = occ.scheduled_for;
        if time > after {
            return Ok((overdue, Some(time)));
        }
        overdue = true;
    }
    Ok((overdue, None))
}

/// Queries due occurrences by JOINing `reminders` and enforcing `Enabled` + matching `revision`.
pub fn list_due_occurrences(
    conn: &Connection,
    now: DateTime<Utc>,
) -> DomainResult<Vec<ReminderOccurrence>> {
    list_due_occurrences_checked(conn, now, &AtomicBool::new(false))
}

pub(crate) fn list_due_occurrences_checked(
    conn: &Connection,
    now: DateTime<Utc>,
    skipped: &AtomicBool,
) -> DomainResult<Vec<ReminderOccurrence>> {
    let enabled_s = serde_json::to_string(&ReminderDefinitionStatus::Enabled).map_err(ser_err)?;
    let scheduled_s = serde_json::to_string(&OccurrenceStatus::Scheduled).map_err(ser_err)?;
    let pending_s = serde_json::to_string(&OccurrenceStatus::PendingSchedule).map_err(ser_err)?;
    let mut stmt = conn
        .prepare(
            "SELECT o.occurrence_id, o.reminder_id, o.definition_revision, o.scheduled_for,
                    o.status, o.permission_status, o.os_notification_id, o.error_message, o.updated_at, o.daily_retry,
                    r.id, r.title, r.body, r.schedule_json, r.status, r.missed_policy,
                    r.on_click_action_json, r.revision, r.created_by_client, r.created_at, r.updated_at
             FROM reminder_occurrences o
             INNER JOIN reminders r ON r.id = o.reminder_id
             WHERE r.status = ?1
               AND o.definition_revision = r.revision
               AND o.status IN (?2, ?3)
               AND o.scheduled_for_ms <= ?4
             ORDER BY o.scheduled_for_ms ASC",
        )
        .map_err(storage_err)?;
    let rows = stmt
        .query_map(
            params![enabled_s, scheduled_s, pending_s, now.timestamp_millis()],
            scheduled_row,
        )
        .map_err(storage_err)?;
    let mut out = Vec::new();
    for row in rows {
        if let Some(occ) = tracked(row, skipped)?
            && occ.scheduled_for <= now
        {
            out.push(occ);
        }
    }
    Ok(out)
}

fn row_to_reminder(r: &rusqlite::Row<'_>) -> rusqlite::Result<ReminderDefinition> {
    reminder_at(r, 0)
}

// The deadline and claim queries must agree on which rows are usable. Decode
// both sides of the join before deciding to wake or request notification access.
fn scheduled_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ReminderOccurrence> {
    let occ = row_to_occurrence(row)?;
    reminder_at(row, 10)?;
    Ok(occ)
}

fn reminder_at(r: &rusqlite::Row<'_>, base: usize) -> rusqlite::Result<ReminderDefinition> {
    let sched_s: String = r.get(base + 3)?;
    let status_s: String = r.get(base + 4)?;
    let missed_s: String = r.get(base + 5)?;
    let click_s: Option<String> = r.get(base + 6)?;
    let created_s: String = r.get(base + 9)?;
    let updated_s: String = r.get(base + 10)?;
    Ok(ReminderDefinition {
        id: r.get(base)?,
        title: r.get(base + 1)?,
        body: r.get(base + 2)?,
        schedule: serde_json::from_str(&sched_s).map_err(|e| decode_sql_err(base + 3, e))?,
        status: serde_json::from_str(&status_s).map_err(|e| decode_sql_err(base + 4, e))?,
        missed_policy: serde_json::from_str(&missed_s).map_err(|e| decode_sql_err(base + 5, e))?,
        on_click_action: click_s
            .map(|s| serde_json::from_str(&s))
            .transpose()
            .map_err(|e| decode_sql_err(base + 6, e))?,
        revision: r.get::<_, i64>(base + 7)? as u64,
        created_by_client: r.get(base + 8)?,
        created_at: parse_ts_strict(&created_s).map_err(|e| decode_sql_err(base + 9, e))?,
        updated_at: parse_ts_strict(&updated_s).map_err(|e| decode_sql_err(base + 10, e))?,
    })
}

fn row_to_occurrence(r: &rusqlite::Row<'_>) -> rusqlite::Result<ReminderOccurrence> {
    let sched_s: String = r.get(3)?;
    let status_s: String = r.get(4)?;
    let perm_s: String = r.get(5)?;
    let updated_s: String = r.get(8)?;
    Ok(ReminderOccurrence {
        occurrence_id: r.get(0)?,
        reminder_id: r.get(1)?,
        definition_revision: r.get::<_, i64>(2)? as u64,
        daily_retry: r.get(9)?,
        scheduled_for: parse_ts_strict(&sched_s).map_err(|e| decode_sql_err(3, e))?,
        status: serde_json::from_str(&status_s).map_err(|e| decode_sql_err(4, e))?,
        permission_status: serde_json::from_str(&perm_s).map_err(|e| decode_sql_err(5, e))?,
        os_notification_id: r.get(6)?,
        error_message: r.get(7)?,
        updated_at: parse_ts_strict(&updated_s).map_err(|e| decode_sql_err(8, e))?,
    })
}
