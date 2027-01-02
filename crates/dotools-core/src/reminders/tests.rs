use super::*;
use async_trait::async_trait;
use dotools_platform::NotificationReceipt;
use tokio::sync::Notify;

#[derive(Default)]
struct Notifier {
    started: Notify,
    sent: Mutex<Vec<(String, String)>>,
    stall: bool,
    replies: Mutex<std::collections::VecDeque<OccurrenceStatus>>,
    authorization: Option<Mutex<NotificationPermissionStatus>>,
    prompts: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl NotificationBackend for Notifier {
    async fn permission_status(&self) -> NotificationPermissionStatus {
        self.authorization
            .as_ref()
            .map_or(NotificationPermissionStatus::NotDetermined, |status| {
                *status.lock().unwrap()
            })
    }

    fn prepare_reminder(&self, status: NotificationPermissionStatus) -> bool {
        if self.authorization.is_none() {
            return true;
        }
        if status == NotificationPermissionStatus::NotDetermined {
            self.prompts
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        status == NotificationPermissionStatus::Granted
    }

    async fn send_now(
        &self,
        title: &str,
        body: &str,
        _: Option<&str>,
    ) -> DomainResult<NotificationReceipt> {
        self.sent.lock().unwrap().push((title.into(), body.into()));
        self.started.notify_one();
        if self.stall {
            std::future::pending::<()>().await;
        }
        let status = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(OccurrenceStatus::Submitted);
        Ok(NotificationReceipt {
            status,
            permission_status: self.permission_status().await,
            os_notification_id: None,
            detail: (status == OccurrenceStatus::Failed).then(|| "delivery unavailable".into()),
        })
    }
}

fn database() -> Storage {
    Storage::open(std::env::temp_dir().join(format!("dotools-reminders-{}", Uuid::new_v4())))
        .unwrap()
}

async fn once(
    replies: impl IntoIterator<Item = OccurrenceStatus>,
) -> (ReminderService, String, DateTime<Utc>) {
    let notifier = Notifier {
        replies: Mutex::new(replies.into_iter().collect()),
        ..Default::default()
    };
    let service = ReminderService::new(database(), Arc::new(notifier));
    let (def, occ, _) = service
        .create_reminder(
            None,
            "once".into(),
            None,
            ScheduleSpec::RelativeSeconds { delay_seconds: 1 },
            None,
        )
        .await
        .unwrap();
    (service, def.id, occ.scheduled_for)
}

#[tokio::test]
async fn pending_permission_does_not_hide_future_deadlines_and_cancellation_wakes_the_scheduler() {
    let (service, id, first) = once([]).await;
    let mut changes = service.subscribe_changes();
    let (later, event, _) = service
        .create_reminder(
            None,
            "later".into(),
            None,
            ScheduleSpec::RelativeSeconds { delay_seconds: 30 },
            None,
        )
        .await
        .unwrap();
    assert!(changes.has_changed().unwrap());
    changes.borrow_and_update();
    let at = first + Duration::seconds(1);
    assert_eq!(
        service.storage.reminder_deadline(at).unwrap(),
        (true, Some(event.scheduled_for))
    );
    assert!(service.delete_reminder(&id, 42).is_err());
    assert!(!changes.has_changed().unwrap());
    service.delete_reminder(&id, 1).unwrap();
    assert!(changes.has_changed().unwrap());
    changes.borrow_and_update();
    assert_eq!(
        service.storage.reminder_deadline(at).unwrap(),
        (false, Some(event.scheduled_for))
    );
    service
        .delete_reminder_as(dotools_storage::reminders::ReminderMutation {
            actor: "client",
            id: &later.id,
            expected_revision: later.revision,
        })
        .unwrap();
    assert!(changes.has_changed().unwrap());
    assert_eq!(
        service.storage.reminder_deadline(at).unwrap(),
        (false, None)
    );
}

#[tokio::test]
async fn permission_prompt_precedes_due_time_and_never_consumes_a_delivery_attempt() {
    use NotificationPermissionStatus::{Granted, NotDetermined};
    let notifier = Arc::new(Notifier {
        authorization: Some(Mutex::new(NotDetermined)),
        ..Default::default()
    });
    let service = ReminderService::new(database(), notifier.clone());
    let (daily_id, fire) = daily(&service).await;
    assert_eq!(
        notifier.prompts.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    let (once, once_event, _) = service
        .create_reminder(
            None,
            "once".into(),
            None,
            ScheduleSpec::RelativeSeconds { delay_seconds: 1 },
            None,
        )
        .await
        .unwrap();
    let due = fire.max(once_event.scheduled_for);
    let path = service.storage.paths().root.clone();
    assert_eq!(service.reconcile_due(due).await.unwrap(), 0);
    drop(service);
    let service = ReminderService::new(Storage::open(path).unwrap(), notifier.clone());
    for (delay, status) in [
        (10, NotDetermined),
        (75, NotDetermined),
        (90, NotDetermined),
    ] {
        *notifier.authorization.as_ref().unwrap().lock().unwrap() = status;
        assert_eq!(
            service
                .reconcile_due(due + Duration::seconds(delay))
                .await
                .unwrap(),
            0
        );
        assert!(notifier.sent.lock().unwrap().is_empty());
        for id in [&once.id, &daily_id] {
            let events = service.storage.list_occurrences(Some(id)).unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].status, OccurrenceStatus::Scheduled);
        }
    }
    *notifier.authorization.as_ref().unwrap().lock().unwrap() = Granted;
    let granted = due + Duration::minutes(2);
    assert_eq!(service.reconcile_due(granted).await.unwrap(), 2);
    assert_eq!(service.reconcile_due(granted).await.unwrap(), 0);
    assert_eq!(notifier.sent.lock().unwrap().len(), 2);
    assert_eq!(
        service
            .storage
            .list_occurrences(Some(&once.id))
            .unwrap()
            .len(),
        1
    );
    let daily_events = service.storage.list_occurrences(Some(&daily_id)).unwrap();
    assert_eq!(daily_events.len(), 2);
    assert_eq!(daily_events[0].status, OccurrenceStatus::Submitted);
    assert_eq!(daily_events[1].scheduled_for, fire + Duration::days(1));
}

#[tokio::test]
async fn persisted_pause_and_missed_policies_survive_restart() {
    let (source, id, scheduled) = once([]).await;
    let mut def = source.storage.get_reminder(&id).unwrap().unwrap();
    let mut occ = source
        .storage
        .list_occurrences(Some(&id))
        .unwrap()
        .remove(0);
    let storage = database();
    for (name, policy) in [
        ("first", MissedPolicy::SummarizeOnWake),
        ("second", MissedPolicy::SummarizeOnWake),
        ("silent", MissedPolicy::MarkMissedOnly),
        ("paused", MissedPolicy::DeliverOnWake),
    ] {
        def.id = name.into();
        def.title = name.into();
        def.missed_policy = policy;
        if name == "paused" {
            def.status = ReminderDefinitionStatus::Paused;
        }
        occ.occurrence_id = Uuid::new_v4().to_string();
        occ.reminder_id = name.into();
        storage
            .insert_reminder_with_occurrence(&def, Some(&occ))
            .unwrap();
    }
    let root = storage.paths().root.clone();
    drop(storage);
    let sender = Arc::new(Notifier::default());
    let service = ReminderService::new(Storage::open(root).unwrap(), sender.clone());
    let now = scheduled + Duration::minutes(6);
    assert_eq!(service.reconcile_due(now).await.unwrap(), 3);
    assert_eq!(service.reconcile_due(now).await.unwrap(), 0);
    let sent = sender.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].1.contains("first") && sent[0].1.contains("second"));
    assert!(!sent[0].1.contains("silent") && !sent[0].1.contains("paused"));
    for (id, status) in [
        ("first", OccurrenceStatus::Submitted),
        ("second", OccurrenceStatus::Submitted),
        ("silent", OccurrenceStatus::Missed),
        ("paused", occ.status),
    ] {
        assert_eq!(
            service.storage.list_occurrences(Some(id)).unwrap()[0].status,
            status
        );
    }
    assert_eq!(
        service
            .storage
            .get_reminder("paused")
            .unwrap()
            .unwrap()
            .status,
        ReminderDefinitionStatus::Paused
    );
}

#[tokio::test]
async fn deleting_private_data_scrubs_active_database_wal_and_replays() {
    let service = ReminderService::new(database(), Arc::new(Notifier::default()));
    let secret = format!("private-{}", Uuid::new_v4());
    let text = format!("clipboard-{}", Uuid::new_v4());
    let policy = dotools_protocol::ClipboardPolicy {
        enabled: true,
        ..Default::default()
    };
    let create = || {
        service.create_reminder_idempotent(
            Some("client".into()),
            Some("retry"),
            Some("hash"),
            secret.clone(),
            Some(secret.clone()),
            ScheduleSpec::RelativeSeconds { delay_seconds: 60 },
            None,
        )
    };
    let (def, _, _) = create().await.unwrap();
    service
        .storage
        .record_text_clipboard(&policy, &text, None)
        .unwrap();
    let path = service.storage.paths().db_path.clone();
    service.storage.clear_clipboard(true).unwrap();
    service.delete_reminder(&def.id, 1).unwrap();
    let (replayed, _, _) = create().await.unwrap();
    assert_eq!(replayed.status, ReminderDefinitionStatus::Cancelled);
    assert_eq!(replayed.body, None);
    assert_eq!(service.storage.list_reminders(true).unwrap().len(), 1);
    let wal = path.with_extension("db-wal");
    for file in [path, wal] {
        if file.exists() {
            let bytes = std::fs::read(file).unwrap();
            for value in [&secret, &text] {
                assert!(
                    !bytes
                        .windows(value.len())
                        .any(|window| window == value.as_bytes())
                );
            }
        }
    }
}

#[tokio::test]
async fn reminder_text_limits_apply_on_create_and_update() {
    let (service, id, _) = once([]).await;
    let create = |title, body| {
        service.create_reminder(
            None,
            title,
            body,
            ScheduleSpec::RelativeSeconds { delay_seconds: 60 },
            None,
        )
    };
    assert!(
        create("提".repeat(200), Some("x".repeat(4096)))
            .await
            .is_ok()
    );
    assert!(create("提".repeat(201), None).await.is_err());
    assert!(create("ok".into(), Some("提".repeat(1366))).await.is_err());
    for (title, body) in [
        (Some("x".repeat(201)), None),
        (None, Some("x".repeat(4097))),
    ] {
        assert!(
            service
                .update_reminder(&id, 1, title, body, None)
                .await
                .is_err()
        );
    }
    assert_eq!(
        service.storage.get_reminder(&id).unwrap().unwrap().revision,
        1
    );
}

#[tokio::test]
async fn startup_ends_interrupted_one_shot_without_replaying_it() {
    let (service, id, due) = once([]).await;
    service
        .storage
        .claim_and_reschedule(due, |_, _| Ok(None))
        .unwrap()
        .unwrap();
    let path = service.storage.paths().root.clone();
    drop(service);
    let notifier = Arc::new(Notifier::default());
    for _ in 0..2 {
        let restarted = ReminderService::new(Storage::open(&path).unwrap(), notifier.clone());
        assert_eq!(
            restarted
                .reconcile_due(due + Duration::days(10))
                .await
                .unwrap(),
            0
        );
        let storage = &restarted.storage;
        assert_eq!(
            storage.get_reminder(&id).unwrap().unwrap().status,
            ReminderDefinitionStatus::Completed
        );
        assert!(storage.list_reminders(false).unwrap().is_empty());
        let events = storage.list_occurrences(Some(&id)).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].status, OccurrenceStatus::OutcomeUnknown);
        assert!(notifier.sent.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn metadata_edits_never_rearm_a_claimed_one_shot() {
    let (service, id, due) = once([]).await;
    let (edited, pending, _) = service
        .update_reminder(&id, 1, Some("edit".into()), None, None)
        .await
        .unwrap();
    assert_eq!(pending.unwrap().scheduled_for, due);
    assert!(
        service
            .storage
            .claim_and_reschedule(due, |_, _| Ok(None))
            .unwrap()
            .is_some()
    );
    let path = service.storage.paths().root.clone();
    for active in [
        service,
        ReminderService::new(Storage::open(path).unwrap(), Arc::new(Notifier::default())),
    ] {
        let error = active
            .update_reminder(&id, edited.revision, None, Some("body".into()), None)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::RevisionConflict);
        assert_eq!(
            active.storage.get_reminder(&id).unwrap().unwrap().revision,
            edited.revision
        );
        assert_eq!(
            active
                .reconcile_due(due + Duration::minutes(20))
                .await
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn one_shot_retries_failures_with_backoff_across_restart() {
    let (service, id, now) = once([OccurrenceStatus::Failed]).await;
    assert_eq!(service.reconcile_due(now).await.unwrap(), 1);
    let def = service.storage.get_reminder(&id).unwrap().unwrap();
    assert_eq!(def.status, ReminderDefinitionStatus::Enabled);
    let events = service.storage.list_occurrences(Some(&id)).unwrap();
    assert_eq!(events[0].status, OccurrenceStatus::Failed);
    assert_eq!(
        events[0].error_message.as_deref(),
        Some("delivery unavailable")
    );
    assert_eq!(events[1].scheduled_for, now + Duration::seconds(10));
    assert_eq!(
        service
            .reconcile_due(now + Duration::seconds(9))
            .await
            .unwrap(),
        0
    );
    let path = service.storage.paths().root.clone();
    drop(service);
    let service = ReminderService::new(Storage::open(path).unwrap(), Arc::new(Notifier::default()));
    let time = now + Duration::seconds(60);
    assert_eq!(service.reconcile_due(time).await.unwrap(), 1);
    assert_eq!(service.reconcile_due(time).await.unwrap(), 0);
    assert_eq!(
        service.storage.get_reminder(&id).unwrap().unwrap().status,
        ReminderDefinitionStatus::Completed
    );
}

#[tokio::test]
async fn one_shot_exhaustion_is_visible_and_final() {
    let (service, id, now) = once([OccurrenceStatus::Failed; 4]).await;
    for seconds in [0, 10, 70] {
        let time = now + Duration::seconds(seconds);
        assert_eq!(service.reconcile_due(time).await.unwrap(), 1);
        assert_eq!(service.reconcile_due(time).await.unwrap(), 0);
    }
    assert_eq!(
        service
            .reconcile_due(now + Duration::days(1))
            .await
            .unwrap(),
        0
    );
    let (defs, occurrences, _) = service.list_reminders(true).await.unwrap();
    assert_eq!(defs[0].id, id);
    assert_eq!(defs[0].status, ReminderDefinitionStatus::Failed);
    assert_eq!(occurrences.len(), 3);
    assert!(
        occurrences
            .iter()
            .all(|o| o.status == OccurrenceStatus::Failed)
    );
}

#[tokio::test]
async fn one_shot_never_retries_ambiguous_delivery() {
    let (service, id, now) = once([OccurrenceStatus::OutcomeUnknown]).await;
    assert_eq!(service.reconcile_due(now).await.unwrap(), 1);
    assert_eq!(
        service
            .reconcile_due(now + Duration::days(1))
            .await
            .unwrap(),
        0
    );
    let events = service.storage.list_occurrences(Some(&id)).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].status, OccurrenceStatus::OutcomeUnknown);
}

#[test]
fn upgrade_fixes_old_daily_timezone_and_first_occurrence_without_following_new_york() {
    use chrono::Timelike;
    let root = tempfile::tempdir().unwrap();
    let db = rusqlite::Connection::open(root.path().join("data.db")).unwrap();
    db.execute_batch(include_str!(
        "../../../dotools-storage/src/migrations/001_initial.sql"
    ))
    .unwrap();
    db.execute_batch(include_str!(
        "../../../dotools-storage/tests/fixtures/v1.sql"
    ))
    .unwrap();
    drop(db);
    let storage = Storage::open(root.path()).unwrap();
    let def = storage.get_reminder("shanghai").unwrap().unwrap();
    assert!(matches!(
        def.schedule,
        ScheduleSpec::Daily {
            follow_current_timezone: false,
            ..
        }
    ));
    let service = ReminderService::new(storage, Arc::new(Notifier::default()));
    let initial = service
        .storage
        .list_occurrences(Some("shanghai"))
        .unwrap()
        .remove(0);
    assert_eq!(initial.occurrence_id, "shanghai-next");
    assert_eq!(initial.scheduled_for.hour(), 10);
    assert!(initial.scheduled_for <= Utc::now() + Duration::days(1));
    service
        .refresh_local_schedules(Utc::now(), TimeZone::get("America/New_York").unwrap())
        .unwrap();
    let after = service.storage.list_occurrences(Some("shanghai")).unwrap();
    assert_eq!(after, vec![initial]);
}

#[test]
fn daily_defaults_to_the_named_timezone() {
    let schedule: ScheduleSpec =
        serde_json::from_str(r#"{"kind":"daily","hour":18,"minute":0,"timezone":"Asia/Shanghai"}"#)
            .unwrap();
    assert!(matches!(
        schedule,
        ScheduleSpec::Daily {
            follow_current_timezone: false,
            ..
        }
    ));
    let now = "2027-01-02T09:00:00Z".parse().unwrap();
    assert_eq!(
        compute_next_fire_time(&schedule, now).unwrap(),
        now + Duration::hours(1)
    );
}

#[test]
fn weekdays_follow_local_calendar_and_keep_wall_time_across_dst() {
    for (zone, now, next) in [
        (
            "Asia/Shanghai",
            "2027-01-01T01:00:00Z",
            "2027-01-04T01:00:00Z",
        ),
        (
            "Asia/Shanghai",
            "2027-01-03T23:00:00Z",
            "2027-01-04T01:00:00Z",
        ),
        (
            "America/New_York",
            "2026-03-06T14:00:00Z",
            "2026-03-09T13:00:00Z",
        ),
    ] {
        let schedule = ScheduleSpec::Weekdays {
            hour: 9,
            minute: 0,
            timezone: zone.into(),
            follow_current_timezone: false,
        };
        assert_eq!(
            compute_next_fire_time(&schedule, now.parse().unwrap()).unwrap(),
            next.parse::<DateTime<Utc>>().unwrap()
        );
    }
}

#[tokio::test]
async fn weekdays_schedule_successors_and_skip_late_weekend_delivery() {
    use chrono::Datelike;
    let storage = database();
    let notifier = Arc::new(Notifier::default());
    let service = ReminderService::new(storage.clone(), notifier.clone());
    let schedule = ScheduleSpec::Weekdays {
        hour: 9,
        minute: 0,
        timezone: "Asia/Shanghai".into(),
        follow_current_timezone: false,
    };
    let (def, occ, _) = service
        .create_reminder(None, "weekday".into(), None, schedule.clone(), None)
        .await
        .unwrap();
    service.reconcile_due(occ.scheduled_for).await.unwrap();
    let next = compute_next_fire_time(&schedule, occ.scheduled_for).unwrap();
    assert!(
        storage
            .list_occurrences(Some(&def.id))
            .unwrap()
            .iter()
            .any(|o| o.scheduled_for == next)
    );
    let saturday = next + Duration::days((6 - next.weekday().number_from_monday()) as i64);
    service.reconcile_due(saturday).await.unwrap();
    assert_eq!(notifier.sent.lock().unwrap().len(), 1);
    assert!(
        storage
            .list_occurrences(Some(&def.id))
            .unwrap()
            .iter()
            .any(|o| o.scheduled_for == saturday + Duration::days(2))
    );
}

async fn daily(service: &ReminderService) -> (String, DateTime<Utc>) {
    let (def, occ, _) = service
        .create_reminder(
            None,
            "daily".into(),
            None,
            ScheduleSpec::Daily {
                hour: 8,
                minute: 15,
                timezone: "UTC".into(),
                follow_current_timezone: false,
            },
            None,
        )
        .await
        .unwrap();
    (def.id, occ.scheduled_for)
}

#[tokio::test]
async fn timezone_changes_retime_followers_only_and_preserve_overdue_on_restart() {
    let service = ReminderService::new(database(), Arc::new(Notifier::default()));
    let (fixed, first) = daily(&service).await;
    let mut def = service.storage.get_reminder(&fixed).unwrap().unwrap();
    let mut occ = service
        .storage
        .list_occurrences(Some(&fixed))
        .unwrap()
        .remove(0);
    for (id, tz, follow) in [("follow", "Asia/Shanghai", true), ("local", "Local", false)] {
        def.id = id.into();
        def.schedule = ScheduleSpec::Daily {
            hour: 8,
            minute: 15,
            timezone: tz.into(),
            follow_current_timezone: follow,
        };
        occ.occurrence_id = id.into();
        occ.reminder_id = id.into();
        service
            .storage
            .insert_reminder_with_occurrence(&def, Some(&occ))
            .unwrap();
    }
    let path = service.storage.paths().root.clone();
    service
        .refresh_local_schedules(first - Duration::hours(1), TimeZone::UTC)
        .unwrap();
    let ny = TimeZone::get("America/New_York").unwrap();
    let expected = next_recurring_fire_time(8, 15, &ny, first, false).unwrap();
    // The move happens while these occurrences are still in the future.
    service
        .refresh_local_schedules(first - Duration::minutes(1), ny.clone())
        .unwrap();
    let due = service.storage.list_due_occurrences(first).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].reminder_id, fixed);
    for id in ["follow", "local"] {
        assert_eq!(
            service.storage.list_occurrences(Some(id)).unwrap()[0].scheduled_for,
            expected
        );
    }
    drop(service);
    let service = ReminderService::new(Storage::open(path).unwrap(), Arc::new(Notifier::default()));
    let later = expected + Duration::hours(1);
    service.refresh_local_schedules(later, ny).unwrap();
    assert_eq!(
        service.storage.list_due_occurrences(later).unwrap().len(),
        3
    );
}

#[tokio::test]
async fn daily_clock_recovery_repairs_matching_wall_times_years_ahead() {
    for restart in [false, true] {
        let notifier = Arc::new(Notifier::default());
        let mut service = ReminderService::new(database(), notifier.clone());
        let (id, first) = daily(&service).await;
        let path = service.storage.paths().root.clone();
        let jumped = first + Duration::days(1095);
        assert_eq!(service.reconcile_due(jumped).await.unwrap(), 1);
        if restart {
            drop(service);
            service = ReminderService::new(Storage::open(path).unwrap(), notifier.clone());
        }
        let corrected = first - Duration::minutes(5);
        assert_eq!(service.reconcile_due(corrected).await.unwrap(), 0);
        let pending = service.storage.list_due_occurrences(first).unwrap();
        assert_eq!(pending.len(), 1, "restart={restart}");
        assert_eq!(pending[0].reminder_id, id);
        assert_eq!(pending[0].scheduled_for, first);
        for day in 0..30 {
            let next = first + Duration::days(day);
            assert_eq!(service.reconcile_due(next).await.unwrap(), 1);
            assert_eq!(service.reconcile_due(next).await.unwrap(), 0);
        }
        assert_eq!(notifier.sent.lock().unwrap().len(), 31);
    }
}

#[tokio::test]
async fn daily_clock_recovery_delivers_original_occurrence_after_eastbound_sleep() {
    for delay in [0, 1800] {
        let notifier = Arc::new(Notifier::default());
        let service = ReminderService::new(database(), notifier.clone());
        let (def, first, _) = service
            .create_reminder(
                None,
                "meeting".into(),
                None,
                ScheduleSpec::Daily {
                    hour: 8,
                    minute: 15,
                    timezone: "UTC".into(),
                    follow_current_timezone: true,
                },
                None,
            )
            .await
            .unwrap();
        // The saved wall time in the previous zone was three hours later in
        // UTC than today's wall time here. Avoid changing the process TZ.
        let old = first.scheduled_for + Duration::hours(3);
        service
            .storage
            .retime_pending_reminders(|_, _| Ok(Some(old)))
            .unwrap();
        let wake = old + Duration::seconds(delay);
        assert_eq!(service.reconcile_due(wake).await.unwrap(), 1);
        assert_eq!(service.reconcile_due(wake).await.unwrap(), 0);
        let events = service.storage.list_occurrences(Some(&def.id)).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].scheduled_for, old);
        assert_eq!(events[0].status, OccurrenceStatus::Submitted);
        assert_eq!(
            events[1].scheduled_for,
            compute_next_fire_time(&def.schedule, wake).unwrap()
        );
        assert_eq!(events[1].status, OccurrenceStatus::Scheduled);
        assert_eq!(notifier.sent.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn daily_failures_retry_twice_across_restart_without_duplicate_successors() {
    let notifier = Arc::new(Notifier {
        replies: Mutex::new([OccurrenceStatus::Failed; 3].into()),
        ..Default::default()
    });
    let service = ReminderService::new(database(), notifier.clone());
    let (id, first) = daily(&service).await;
    assert_eq!(service.reconcile_due(first).await.unwrap(), 1);
    let path = service.storage.paths().root.clone();
    drop(service);
    let service = ReminderService::new(Storage::open(path).unwrap(), notifier.clone());
    for (seconds, attempts) in [(9, 0), (10, 1), (69, 0), (70, 1), (130, 0)] {
        assert_eq!(
            service
                .reconcile_due(first + Duration::seconds(seconds))
                .await
                .unwrap(),
            attempts
        );
    }
    let events = service.storage.list_occurrences(Some(&id)).unwrap();
    assert_eq!(events.len(), 4);
    assert!(
        events[..3]
            .iter()
            .all(|e| e.status == OccurrenceStatus::Failed)
    );
    let second = first + Duration::days(1);
    assert_eq!(events[3].scheduled_for, second);
    assert_eq!(service.reconcile_due(second).await.unwrap(), 1);
    assert_eq!(service.reconcile_due(second).await.unwrap(), 0);
    assert_eq!(notifier.sent.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn daily_retry_recovers_without_overlapping_the_next_regular_occurrence() {
    for delay in [10, 86_400] {
        let notifier = Arc::new(Notifier {
            replies: Mutex::new([OccurrenceStatus::Failed].into()),
            ..Default::default()
        });
        let service = ReminderService::new(database(), notifier.clone());
        let (id, first) = daily(&service).await;
        assert_eq!(service.reconcile_due(first).await.unwrap(), 1);
        let wake = first + Duration::seconds(delay);
        assert_eq!(service.reconcile_due(wake).await.unwrap(), 1);
        assert_eq!(service.reconcile_due(wake).await.unwrap(), 0);
        assert_eq!(notifier.sent.lock().unwrap().len(), 2);
        let events = service.storage.list_occurrences(Some(&id)).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.status == OccurrenceStatus::Scheduled)
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| e.status == OccurrenceStatus::Submitted)
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn daily_retry_must_be_strictly_before_the_next_delivery() {
    let notifier = Arc::new(Notifier {
        replies: Mutex::new([OccurrenceStatus::Failed].into()),
        ..Default::default()
    });
    let service = ReminderService::new(database(), notifier);
    let (id, first) = daily(&service).await;
    let next = first + Duration::days(1);
    assert_eq!(
        service
            .reconcile_due(next - Duration::seconds(10))
            .await
            .unwrap(),
        1
    );
    let events = service.storage.list_occurrences(Some(&id)).unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].daily_retry, 0);
    assert_eq!(events[1].scheduled_for, next);
}

#[tokio::test]
async fn daily_successor_is_durable_before_the_notification_returns() {
    let sender = Arc::new(Notifier {
        stall: true,
        ..Default::default()
    });
    let service = ReminderService::new(database(), sender.clone());
    let (id, first) = daily(&service).await;
    let path = service.storage.paths().root.clone();
    // Drop the delivery future at the OS boundary to model an interrupted host.
    tokio::select! {
        _ = sender.started.notified() => {},
        result = service.reconcile_due(first) => panic!("did not reach notification: {result:?}"),
    }
    drop(service);
    let db = Storage::open(path).unwrap();
    let occs = db.list_occurrences(Some(&id)).unwrap();
    assert_eq!(occs.len(), 2);
    assert_eq!(occs[0].status, OccurrenceStatus::OutcomeUnknown);
    assert_eq!(occs[1].scheduled_for, first + Duration::days(1));
    let service = ReminderService::new(db, Arc::new(Notifier::default()));
    assert_eq!(service.reconcile_due(first).await.unwrap(), 0);
    for day in 1..=5 {
        let now = first + Duration::days(day);
        assert_eq!(service.reconcile_due(now).await.unwrap(), 1);
        assert_eq!(service.reconcile_due(now).await.unwrap(), 0);
    }
    assert_eq!(
        service.storage.list_occurrences(Some(&id)).unwrap().len(),
        7
    );
}

#[tokio::test]
async fn legacy_claim_without_a_daily_successor_recovers_once() {
    let service = ReminderService::new(database(), Arc::new(Notifier::default()));
    let (id, first) = daily(&service).await;
    let path = service.storage.paths().root.clone();
    service
        .storage
        .claim_next_due_occurrence(first)
        .unwrap()
        .unwrap();
    drop(service);
    for _ in 0..2 {
        let service =
            ReminderService::new(Storage::open(&path).unwrap(), Arc::new(Notifier::default()));
        let occs = service.storage.list_occurrences(Some(&id)).unwrap();
        assert_eq!(occs.len(), 2);
        assert_eq!(occs[0].status, OccurrenceStatus::OutcomeUnknown);
        assert_eq!(occs[1].scheduled_for, first + Duration::days(1));
    }
}

#[tokio::test]
async fn receipt_write_failure_recovers_in_process_without_duplicate_delivery() {
    for outcome in [OccurrenceStatus::Submitted, OccurrenceStatus::Failed] {
        let notifier = Arc::new(Notifier {
            replies: Mutex::new([outcome].into()),
            ..Default::default()
        });
        let service = ReminderService::new(database(), notifier.clone());
        let (def, event, _) = service
            .create_reminder(
                None,
                "once".into(),
                None,
                ScheduleSpec::RelativeSeconds { delay_seconds: 1 },
                None,
            )
            .await
            .unwrap();
        let now = event.scheduled_for;
        let db = rusqlite::Connection::open(&service.storage.paths().db_path).unwrap();
        db.execute_batch("CREATE TRIGGER fail_result BEFORE INSERT ON reminder_occurrences BEGIN SELECT RAISE(ABORT, 'receipt unavailable'); END;").unwrap();
        assert!(service.reconcile_due(now).await.is_err());
        assert_eq!(notifier.sent.lock().unwrap().len(), 1);
        db.execute_batch("DROP TRIGGER fail_result").unwrap();
        service.reconcile_due(now).await.unwrap();
        assert_eq!(
            service.storage.list_occurrences(Some(&def.id)).unwrap()[0].status,
            outcome
        );
        service
            .reconcile_due(now + Duration::seconds(12))
            .await
            .unwrap();
        assert_eq!(
            notifier.sent.lock().unwrap().len(),
            if outcome == OccurrenceStatus::Failed {
                2
            } else {
                1
            }
        );
        assert_eq!(
            service
                .storage
                .get_reminder(&def.id)
                .unwrap()
                .unwrap()
                .status,
            ReminderDefinitionStatus::Completed
        );
    }
}

#[tokio::test]
async fn rejected_notifications_do_not_burst_after_permission_changes() {
    use NotificationPermissionStatus::{Denied, Granted, NotDetermined};
    for status in [Denied, NotDetermined] {
        let notifier = Arc::new(Notifier {
            authorization: Some(Mutex::new(status)),
            ..Default::default()
        });
        let service = ReminderService::new(database(), notifier.clone());
        let (id, first) = daily(&service).await;
        let mut once_ids = Vec::new();
        for i in 0..3 {
            let (def, _, _) = service
                .create_reminder(
                    None,
                    format!("once-{i}"),
                    None,
                    ScheduleSpec::RelativeSeconds { delay_seconds: 1 },
                    None,
                )
                .await
                .unwrap();
            once_ids.push(def.id);
        }
        let due = first + Duration::minutes(1);
        service.reconcile_due(due).await.unwrap();
        assert!(notifier.sent.lock().unwrap().is_empty());
        if status == Denied {
            for key in once_ids.iter().chain([&id]) {
                let items = service.storage.list_occurrences(Some(key)).unwrap();
                assert_eq!(items[0].status, OccurrenceStatus::Missed);
                assert_eq!(items[0].permission_status, Denied);
            }
            assert!(!service.storage.reminder_deadline(due).unwrap().0);
            service
                .reconcile_due(due + Duration::days(14))
                .await
                .unwrap();
        }
        *notifier.authorization.as_ref().unwrap().lock().unwrap() = Granted;
        let resumed = due + Duration::days(14) + Duration::seconds(1);
        service.reconcile_due(resumed).await.unwrap();
        service.reconcile_due(resumed).await.unwrap();
        let sent = notifier.sent.lock().unwrap();
        if status == Denied {
            assert!(sent.is_empty());
        } else {
            assert_eq!(sent.len(), 1);
            assert!(sent[0].0.contains("4 missed reminders"));
        }
        assert!(
            service
                .storage
                .reminder_deadline(resumed)
                .unwrap()
                .1
                .is_some()
        );
    }
}

#[tokio::test]
async fn delayed_receipt_cannot_resurrect_a_cancelled_reminder() {
    let (service, id, due) = once([OccurrenceStatus::Failed]).await;
    let db = rusqlite::Connection::open(&service.storage.paths().db_path).unwrap();
    db.execute_batch("CREATE TRIGGER fail_result BEFORE INSERT ON reminder_occurrences BEGIN SELECT RAISE(ABORT, 'receipt unavailable'); END;").unwrap();
    assert!(service.reconcile_due(due).await.is_err());
    db.execute_batch("DROP TRIGGER fail_result").unwrap();
    service.delete_reminder(&id, 1).unwrap();
    let after_delete = service.storage.list_occurrences(Some(&id)).unwrap();
    assert_eq!(
        service
            .reconcile_due(due + Duration::minutes(2))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        service.storage.list_occurrences(Some(&id)).unwrap(),
        after_delete
    );
    assert_eq!(
        service.storage.get_reminder(&id).unwrap().unwrap().status,
        ReminderDefinitionStatus::Cancelled
    );
}

#[test]
fn unknown_iana_timezone_never_echoes_user_input() {
    let error = super::resolve_jiff_timezone("Example/Private", false).unwrap_err();
    assert_eq!(error.issues[0].path, "/schedule/timezone");
    assert!(error.message.contains("Asia/Shanghai"));
    assert!(!serde_json::to_string(&error).unwrap().contains("Private"));
}
