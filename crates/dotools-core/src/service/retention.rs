use super::AppService;
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior, interval_at};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

impl AppService {
    /// Expire local history daily even on hosts that never restart.
    pub async fn maintain_history(self: Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        // Opening storage already performed the first pass. After suspension
        // run a single catch-up pass without replaying every missed tick.
        let mut timer = interval_at(Instant::now() + DAY, DAY);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        while !*shutdown.borrow() {
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                _ = timer.tick() => {}
            }
            let storage = self.storage.clone();
            match tokio::task::spawn_blocking(move || storage.maintain_history()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!("daily history retention deferred: {error}"),
                Err(_) => tracing::warn!("daily history retention interrupted"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn long_running_host_prunes_after_one_day_and_stops_on_shutdown() {
        let (svc, _, _) = crate::tests::make_service(false);
        let conn = rusqlite::Connection::open(&svc.storage.paths().db_path).unwrap();
        conn.execute(
            "INSERT INTO audit_logs(actor_client_id,action,detail_json,created_at)
             VALUES ('actor','expired','{}',datetime('now','-181 days'))",
            [],
        )
        .unwrap();
        let expired = || {
            conn.query_row(
                "SELECT COUNT(*) FROM audit_logs WHERE action='expired'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        };
        let (shutdown, stop) = watch::channel(false);
        let worker = tokio::spawn(svc.clone().maintain_history(stop));
        tokio::time::sleep(DAY - Duration::from_secs(1)).await;
        assert_eq!(expired(), 1);
        tokio::time::sleep(Duration::from_secs(2)).await;
        shutdown.send(true).unwrap();
        worker.await.unwrap();
        assert_eq!(expired(), 0);
    }
}
