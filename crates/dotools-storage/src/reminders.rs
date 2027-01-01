use crate::plugins::{decode_sql_err, parse_ts_strict, ser_err, storage_err};
use chrono::{DateTime, Utc};
use dotools_protocol::{
    DomainError, DomainResult, ErrorCode, OccurrenceStatus, ReminderDefinition,
    ReminderDefinitionStatus, ReminderOccurrence, ScheduleSpec,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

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
        upsert_occurrence_in_conn(&tx, o)?;
    }

    tx.commit().map_err(storage_err)?;
    Ok(())
}

/// Inserts or updates a reminder occurrence, forbidding regressions from terminal delivery states (ST-16).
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
        let prev: OccurrenceStatus = serde_json::from_str(&existing_status_s).map_err(ser_err)?;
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
            status, permission_status, os_notification_id, error_message, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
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
        ],
    )
    .map_err(storage_err)?;
    Ok(())
}

pub fn get_reminder(conn: &Connection, id: &str) -> DomainResult<Option<ReminderDefinition>> {
    conn.query_row(
        "SELECT id, title, body, schedule_json, status, missed_policy,
                on_click_action_json, revision, created_by_client, created_at, updated_at
         FROM reminders WHERE id = ?1",
        params![id],
        row_to_reminder,
    )
    .optional()
    .map_err(storage_err)
}

pub fn list_reminders(
    conn: &Connection,
    include_inactive: bool,
) -> DomainResult<Vec<ReminderDefinition>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, title, body, schedule_json, status, missed_policy,
                    on_click_action_json, revision, created_by_client, created_at, updated_at
             FROM reminders ORDER BY updated_at DESC",
        )
        .map_err(storage_err)?;
    let rows = stmt.query_map([], row_to_reminder).map_err(storage_err)?;
    let mut out = Vec::new();
    for r in rows {
        let def = r.map_err(storage_err)?;
        if !include_inactive && def.status != ReminderDefinitionStatus::Enabled {
            continue;
        }
        out.push(def);
    }
    Ok(out)
}

pub fn list_occurrences(
    conn: &Connection,
    reminder_id: Option<&str>,
) -> DomainResult<Vec<ReminderOccurrence>> {
    let mut out = Vec::new();
    if let Some(rid) = reminder_id {
        let mut stmt = conn
            .prepare(
                "SELECT occurrence_id, reminder_id, definition_revision, scheduled_for,
                        status, permission_status, os_notification_id, error_message, updated_at
                 FROM reminder_occurrences WHERE reminder_id = ?1 ORDER BY scheduled_for ASC",
            )
            .map_err(storage_err)?;
        for r in stmt
            .query_map(params![rid], row_to_occurrence)
            .map_err(storage_err)?
        {
            out.push(r.map_err(storage_err)?);
        }
    } else {
        let mut stmt = conn
            .prepare(
                "SELECT occurrence_id, reminder_id, definition_revision, scheduled_for,
                        status, permission_status, os_notification_id, error_message, updated_at
                 FROM reminder_occurrences ORDER BY scheduled_for ASC",
            )
            .map_err(storage_err)?;
        for r in stmt.query_map([], row_to_occurrence).map_err(storage_err)? {
            out.push(r.map_err(storage_err)?);
        }
    }
    Ok(out)
}

/// Updates a reminder with CAS and invalidates stale pending occurrences from prior revisions (ST-08).
pub fn update_reminder_cas(
    conn: &mut Connection,
    reminder_id: &str,
    expected_revision: u64,
    title: Option<String>,
    body: Option<String>,
    schedule: Option<ScheduleSpec>,
) -> DomainResult<ReminderDefinition> {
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
    if current.revision != expected_revision {
        return Err(DomainError::revision_conflict(
            expected_revision,
            current.revision,
        ));
    }
    if let Some(t) = title {
        current.title = t;
    }
    if let Some(b) = body {
        current.body = Some(b);
    }
    if let Some(s) = schedule {
        s.validate(now)?;
        current.schedule = s;
    }
    current.revision += 1;
    current.updated_at = now;

    let sched_s = serde_json::to_string(&current.schedule).map_err(ser_err)?;
    tx.execute(
        "UPDATE reminders SET title = ?1, body = ?2, schedule_json = ?3, revision = ?4, updated_at = ?5 WHERE id = ?6",
        params![
            current.title,
            current.body,
            sched_s,
            current.revision as i64,
            now_str,
            reminder_id,
        ],
    )
    .map_err(storage_err)?;

    // Invalidate pending/scheduled occurrences tied to older revisions (ST-08)
    let scheduled_s = serde_json::to_string(&OccurrenceStatus::Scheduled).map_err(ser_err)?;
    let pending_s = serde_json::to_string(&OccurrenceStatus::PendingSchedule).map_err(ser_err)?;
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

    tx.commit().map_err(storage_err)?;
    Ok(current)
}

/// Cancels a reminder with CAS and invalidates all pending/scheduled occurrences (fixes ST-08).
pub fn cancel_reminder_cas(
    conn: &mut Connection,
    reminder_id: &str,
    expected_revision: u64,
) -> DomainResult<()> {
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
        "UPDATE reminders SET status = ?1, revision = revision + 1, updated_at = ?2 WHERE id = ?3",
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

    tx.commit().map_err(storage_err)?;
    Ok(())
}

/// Queries due occurrences by JOINing `reminders` and enforcing `Enabled` + matching `revision` (fixes ST-08).
pub fn list_due_occurrences(
    conn: &Connection,
    now: DateTime<Utc>,
) -> DomainResult<Vec<ReminderOccurrence>> {
    let enabled_s = serde_json::to_string(&ReminderDefinitionStatus::Enabled).map_err(ser_err)?;
    let scheduled_s = serde_json::to_string(&OccurrenceStatus::Scheduled).map_err(ser_err)?;
    let pending_s = serde_json::to_string(&OccurrenceStatus::PendingSchedule).map_err(ser_err)?;
    let mut stmt = conn
        .prepare(
            "SELECT o.occurrence_id, o.reminder_id, o.definition_revision, o.scheduled_for,
                    o.status, o.permission_status, o.os_notification_id, o.error_message, o.updated_at
             FROM reminder_occurrences o
             INNER JOIN reminders r ON r.id = o.reminder_id
             WHERE r.status = ?1
               AND o.definition_revision = r.revision
               AND o.status IN (?2, ?3)
               AND o.scheduled_for <= ?4
             ORDER BY o.scheduled_for ASC",
        )
        .map_err(storage_err)?;
    let rows = stmt
        .query_map(
            params![enabled_s, scheduled_s, pending_s, now.to_rfc3339()],
            row_to_occurrence,
        )
        .map_err(storage_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
}

fn row_to_reminder(r: &rusqlite::Row<'_>) -> rusqlite::Result<ReminderDefinition> {
    let sched_s: String = r.get(3)?;
    let status_s: String = r.get(4)?;
    let missed_s: String = r.get(5)?;
    let click_s: Option<String> = r.get(6)?;
    let created_s: String = r.get(9)?;
    let updated_s: String = r.get(10)?;
    Ok(ReminderDefinition {
        id: r.get(0)?,
        title: r.get(1)?,
        body: r.get(2)?,
        schedule: serde_json::from_str(&sched_s).map_err(|e| decode_sql_err(3, e))?,
        status: serde_json::from_str(&status_s).map_err(|e| decode_sql_err(4, e))?,
        missed_policy: serde_json::from_str(&missed_s).map_err(|e| decode_sql_err(5, e))?,
        on_click_action: click_s
            .map(|s| serde_json::from_str(&s))
            .transpose()
            .map_err(|e| decode_sql_err(6, e))?,
        revision: r.get::<_, i64>(7)? as u64,
        created_by_client: r.get(8)?,
        created_at: parse_ts_strict(&created_s).map_err(|e| decode_sql_err(9, e))?,
        updated_at: parse_ts_strict(&updated_s).map_err(|e| decode_sql_err(10, e))?,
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
        scheduled_for: parse_ts_strict(&sched_s).map_err(|e| decode_sql_err(3, e))?,
        status: serde_json::from_str(&status_s).map_err(|e| decode_sql_err(4, e))?,
        permission_status: serde_json::from_str(&perm_s).map_err(|e| decode_sql_err(5, e))?,
        os_notification_id: r.get(6)?,
        error_message: r.get(7)?,
        updated_at: parse_ts_strict(&updated_s).map_err(|e| decode_sql_err(8, e))?,
    })
}
