use super::*;
use async_trait::async_trait;
use dotools_platform::NotificationReceipt;
use tokio::sync::Notify;

#[derive(Default)]
struct Notifier {
    started: Notify,
    stall: bool,
}

#[async_trait]
impl NotificationBackend for Notifier {
    async fn permission_status(&self) -> NotificationPermissionStatus {
        NotificationPermissionStatus::NotDetermined
    }

    async fn send_now(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> DomainResult<NotificationReceipt> {
        self.started.notify_one();
        if self.stall {
            std::future::pending::<()>().await;
        }
        Ok(NotificationReceipt {
            status: OccurrenceStatus::Submitted,
            permission_status: self.permission_status().await,
            os_notification_id: None,
            detail: None,
        })
    }
}

fn database() -> Storage {
    Storage::open(std::env::temp_dir().join(format!("dotools-reminders-{}", Uuid::new_v4())))
        .unwrap()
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
