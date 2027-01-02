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
        // Subscribe before the first query. Changes during reconciliation or
        // between the deadline lookup and sleep remain visible to changed().
        let mut changes = self.reminders.subscribe_changes();
        let mut permission_delay = Duration::from_secs(5);
        while !*shutdown.borrow() {
            let now = chrono::Utc::now();
            let delay = match self
                .reconcile_reminders(now)
                .await
                .and_then(|_| self.storage.reminder_deadline(now))
            {
                Ok((overdue, next)) => {
                    // While waiting for permission, retry overdue notifications
                    // without spinning or delaying an earlier new deadline.
                    if !overdue {
                        permission_delay = Duration::from_secs(5);
                    }
                    let fallback = match (overdue, next) {
                        (true, _) => {
                            let delay = permission_delay;
                            permission_delay = (permission_delay * 2).min(Duration::from_secs(300));
                            delay
                        }
                        // Some monotonic clocks pause during sleep. Bound the
                        // delay after wake or a wall-clock jump only while
                        // there is a scheduled notification to deliver.
                        (false, Some(_)) => Duration::from_secs(15),
                        (false, None) => Duration::from_secs(300),
                    };
                    next.map_or(fallback, |time| {
                        (time - chrono::Utc::now())
                            .to_std()
                            .unwrap_or_default()
                            .min(fallback)
                    })
                }
                Err(e) => {
                    tracing::warn!("reminder reconcile error: {e}");
                    Duration::from_secs(5)
                }
            };
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                _ = changes.changed() => { permission_delay = Duration::from_secs(5); }
                // Periodic wall-clock reconciliation covers sleep and time-zone changes.
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::make_service;
    use dotools_protocol::{OccurrenceStatus, ScheduleSpec};

    async fn count_polls(task: impl Future<Output = ()>) -> usize {
        let mut task = std::pin::pin!(task);
        let mut polls = 0;
        std::future::poll_fn(|cx| {
            polls += 1;
            task.as_mut().poll(cx)
        })
        .await;
        polls
    }

    #[tokio::test(start_paused = true)]
    async fn idle_tasks_only_poll_at_start_and_shutdown_for_59_seconds() {
        let (svc, _, _) = make_service(false);
        let (stop, rx) = watch::channel(false);
        let clip = tokio::spawn(count_polls(svc.clone().run_clipboard(rx.clone())));
        let reminders = tokio::spawn(count_polls(svc.run_reminders(rx)));
        tokio::time::sleep(Duration::from_secs(59)).await;
        let now = Instant::now();
        stop.send(true).unwrap();
        let polls = (clip.await.unwrap(), reminders.await.unwrap());
        assert_eq!(polls, (2, 2), "clipboard, reminders");
        assert_eq!(Instant::now(), now);
    }

    #[tokio::test(start_paused = true)]
    async fn pending_reminders_recheck_wall_clock_within_fifteen_seconds() {
        let (svc, _, notifier) = make_service(false);
        let def = svc
            .create_reminder_ui(
                "meeting".into(),
                ScheduleSpec::RelativeSeconds {
                    delay_seconds: 3600,
                },
            )
            .await
            .unwrap();
        let (stop, rx) = watch::channel(false);
        let worker = tokio::spawn(svc.clone().run_reminders(rx));
        tokio::time::sleep(Duration::from_secs(2)).await;

        // Move the wall-clock deadline into the past without a mutation
        // signal, as on resume when the monotonic timer did not advance.
        let due = chrono::Utc::now() - chrono::Duration::days(3);
        rusqlite::Connection::open(&svc.storage.paths().db_path).unwrap().execute(
            "UPDATE reminder_occurrences SET scheduled_for=?1, scheduled_for_ms=?2 WHERE reminder_id=?3",
            rusqlite::params![due.to_rfc3339(), due.timestamp_millis(), def.id],
        ).unwrap();
        let start = Instant::now();
        let (signal, attempt) = tokio::sync::oneshot::channel();
        *notifier.on_permission_check.lock().unwrap() =
            Some(Box::new(move || signal.send(Instant::now()).unwrap()));
        let checked = tokio::time::timeout(Duration::from_secs(70), attempt)
            .await
            .unwrap()
            .unwrap();
        stop.send(true).unwrap();
        worker.await.unwrap();
        let delay = checked - start;
        eprintln!("wall-clock recheck after simulated wake: {delay:?}");
        assert!(delay <= Duration::from_secs(15), "delay {delay:?}");
        let events = svc.storage.list_occurrences(Some(&def.id)).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].status, OccurrenceStatus::Submitted);
    }

    #[tokio::test(start_paused = true)]
    async fn empty_reminder_queue_keeps_the_five_minute_backstop() {
        let (svc, _, _) = make_service(false);
        let (stop, rx) = watch::channel(false);
        let worker = tokio::spawn(count_polls(svc.run_reminders(rx)));
        tokio::time::sleep(Duration::from_secs(299)).await;
        stop.send(true).unwrap();
        assert_eq!(worker.await.unwrap(), 2, "only startup and shutdown");
    }

    #[tokio::test]
    async fn rescheduling_earlier_interrupts_the_idle_wait_and_delivers_on_time() {
        let (svc, _, _) = make_service(false);
        let (stop, rx) = watch::channel(false);
        let worker = tokio::spawn(svc.clone().run_reminders(rx));
        tokio::time::sleep(Duration::from_millis(30)).await;
        let def = svc
            .create_reminder_ui(
                "demo".into(),
                ScheduleSpec::RelativeSeconds { delay_seconds: 180 },
            )
            .await
            .unwrap();
        tokio::task::yield_now().await;
        let fire_at = chrono::Utc::now() + chrono::Duration::milliseconds(350);
        svc.update_reminder_ui(
            &def.id,
            def.revision,
            "demo".into(),
            Some(ScheduleSpec::Absolute {
                fire_at,
                timezone: "UTC".into(),
            }),
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let events = svc.storage.list_occurrences(Some(&def.id)).unwrap();
                if events
                    .iter()
                    .any(|event| event.status == OccurrenceStatus::Submitted)
                {
                    assert!(chrono::Utc::now() >= fire_at);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("earlier deadline ignored");
        stop.send(true).unwrap();
        worker.await.unwrap();
    }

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
