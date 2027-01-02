use std::time::Duration;
use tokio::runtime::Runtime;

pub(crate) async fn wait_for_request(supervised: bool) -> std::io::Result<()> {
    let input_closed = async {
        tokio::task::spawn_blocking(|| {
            std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink()).map(|_| ())
        })
        .await?
    };
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            _ = terminate.recv() => Ok(()),
            result = tokio::signal::ctrl_c() => result,
            result = input_closed, if supervised => result,
        }
    }
    #[cfg(not(unix))]
    if supervised {
        input_closed.await
    } else {
        tokio::signal::ctrl_c().await
    }
}

pub(crate) fn drain(rt: Runtime, budget: Duration, tasks: impl Future<Output = ()>) {
    let start = std::time::Instant::now();
    rt.block_on(async {
        if tokio::time::timeout(budget, tasks).await.is_err() {
            tracing::warn!("host task shutdown exceeded {budget:?}");
        }
    });
    // Runtime::drop waits indefinitely for non-cancellable spawn_blocking work.
    rt.shutdown_timeout(budget.saturating_sub(start.elapsed()));
}

#[test]
fn shutdown_does_not_wait_forever_for_a_blocking_worker() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (started, ready) = std::sync::mpsc::channel();
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let job = runtime.spawn_blocking(move || {
        started.send(()).unwrap();
        let _ = hold.recv_timeout(Duration::from_secs(2));
    });
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    drain(runtime, Duration::from_millis(30), async {
        let _ = job.await;
    });
    assert!(
        release.send(()).is_ok(),
        "shutdown waited for the blocked thread"
    );
}
