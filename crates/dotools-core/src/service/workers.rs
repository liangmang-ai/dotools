use super::AppService;
use crate::ipc::{RETRY_DELAY, back_off};
use dotools_protocol::BackgroundTaskStatus;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::Instant;

#[derive(Default)]
pub(super) struct Health {
    running: AtomicBool,
    interruptions: AtomicU32,
}

struct Running<'a>(&'a AtomicBool);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

impl Health {
    pub(super) fn status(&self) -> BackgroundTaskStatus {
        BackgroundTaskStatus {
            running: self.running.load(Ordering::Relaxed),
            interruptions: self.interruptions.load(Ordering::Relaxed),
        }
    }

    async fn supervise<F: Future<Output = ()> + Send + 'static>(
        &self,
        name: &'static str,
        mut stop: watch::Receiver<bool>,
        run: impl Fn(watch::Receiver<bool>) -> F,
    ) {
        // A JoinSet owns its task, including when the supervisor is dropped.
        let mut task = JoinSet::new();
        let mut delay = RETRY_DELAY;
        while !*stop.borrow() && stop.has_changed().is_ok() {
            let started = Instant::now();
            task.spawn(run(stop.clone()));
            self.running.store(true, Ordering::Relaxed);
            let running = Running(&self.running);
            // The worker observes shutdown itself so in-flight database and
            // clipboard calls can drain before the host releases its lock.
            let result = task.join_next().await;
            drop(running);
            if *stop.borrow() || stop.has_changed().is_err() {
                break;
            }
            self.interruptions.fetch_add(1, Ordering::Relaxed);
            if started.elapsed() >= Duration::from_secs(60) {
                delay = RETRY_DELAY;
            }
            // Don't include a panic payload. It may contain clipboard contents.
            let panicked = matches!(result, Some(Err(err)) if err.is_panic());
            tracing::error!(
                name,
                panicked,
                ?delay,
                "background task stopped, restarting"
            );
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                _ = back_off(&mut delay) => {}
            }
        }
    }
}

impl AppService {
    /// Supervise clipboard polling independently of reminder delivery.
    pub async fn monitor_clipboard(self: Arc<Self>, shutdown: watch::Receiver<bool>) {
        self.clipboard_worker
            .supervise("clipboard", shutdown, |stop| {
                self.clone().run_clipboard(stop)
            })
            .await;
    }

    /// Supervise reminder scheduling and restart after unexpected exits.
    pub async fn monitor_reminders(self: Arc<Self>, shutdown: watch::Receiver<bool>) {
        self.reminder_worker
            .supervise("reminders", shutdown, |stop| {
                self.clone().run_reminders(stop)
            })
            .await;
    }

    async fn run_reminders(self: Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        if self.reminder_worker.status().interruptions > 0 {
            // A crash after claiming a notification has the same ambiguous
            // outcome as a host exit. Never replay that claim.
            self.reminders.recover_schedules();
        }
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while !*shutdown.borrow() {
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                _ = tick.tick() => {
                    if let Err(e) = self.reconcile_reminders(chrono::Utc::now()).await {
                        tracing::warn!("reminder reconcile error: {e}");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::make_service;
    use dotools_protocol::{OccurrenceStatus, ScheduleSpec};

    #[tokio::test(start_paused = true)]
    async fn permission_backend_panic_does_not_stop_reminders() {
        let (svc, _, notifier) = make_service(false);
        let def = svc
            .create_reminder_ui(
                "reminder".into(),
                ScheduleSpec::RelativeSeconds { delay_seconds: 30 },
            )
            .await
            .unwrap();
        let due = chrono::Utc::now() - chrono::Duration::seconds(1);
        rusqlite::Connection::open(&svc.storage.paths().db_path).unwrap().execute(
            "UPDATE reminder_occurrences SET scheduled_for=?1, scheduled_for_ms=?2 WHERE reminder_id=?3",
            rusqlite::params![due.to_rfc3339(), due.timestamp_millis(), def.id],
        ).unwrap();
        *notifier.on_permission_check.lock().unwrap() =
            Some(Box::new(|| panic!("injected permission failure")));
        let (stop, rx) = watch::channel(false);
        let task = tokio::spawn(svc.clone().monitor_reminders(rx));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            !task.is_finished(),
            "scheduler stopped after notifier panic"
        );
        let health = svc.diagnostics_report().await.unwrap().reminder_worker;
        assert!(!health.running);
        assert_eq!(health.interruptions, 1);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let events = svc.storage.list_occurrences(Some(&def.id)).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].status, OccurrenceStatus::Submitted);
        assert!(
            svc.diagnostics_report()
                .await
                .unwrap()
                .reminder_worker
                .running
        );
        stop.send(true).unwrap();
        task.await.unwrap();
        assert!(
            !svc.diagnostics_report()
                .await
                .unwrap()
                .reminder_worker
                .running
        );
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_supervision_stops_the_worker_and_clears_health() {
        let (svc, _, _) = make_service(false);
        let (stop, rx) = watch::channel(false);
        let task = tokio::spawn(svc.clone().monitor_reminders(rx));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(svc.reminder_worker.status().running);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        stop.closed().await;
        assert!(!svc.reminder_worker.status().running);
    }

    #[tokio::test(start_paused = true)]
    async fn repeated_exits_back_off_and_stop_immediately_during_retry() {
        let health = Arc::new(Health::default());
        let worker = health.clone();
        let (stop, rx) = watch::channel(false);
        let task = tokio::spawn(async move {
            worker.supervise("test", rx, |_| async {}).await;
        });
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(health.status().interruptions, 2);
        let before = Instant::now();
        stop.send(true).unwrap();
        task.await.unwrap();
        assert_eq!(Instant::now(), before);
        assert_eq!(health.status().interruptions, 2);
    }
}
