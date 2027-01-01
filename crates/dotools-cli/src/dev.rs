use super::{diagnostic, io_error, read_manifest};
use dotools_protocol::{
    DomainError, DomainResult, ErrorCode, IpcCommand, IpcPayload, TestPluginResult,
    TestPluginTarget,
};
use notify::{Config, PollWatcher, RecursiveMode, Watcher};
use std::{path::Path, time::Duration};
use tokio::{sync::mpsc, time::sleep};

/// Reload the exact bytes that passed local validation into the host's
/// ephemeral candidate simulator. No persistent registration or execution.
pub async fn sync_once(
    dir: &Path,
    send: impl AsyncFn(IpcCommand) -> DomainResult<IpcPayload>,
) -> DomainResult<TestPluginResult> {
    let (_, raw) = read_manifest(&dir.join("plugin.json"))?;
    let manifest_json = String::from_utf8(raw)
        .map_err(|_| DomainError::new(ErrorCode::InvalidUtf8, "Invalid UTF-8 manifest"))?;
    match send(IpcCommand::TestPlugin {
        target: TestPluginTarget::CandidateJson { manifest_json },
        mock_input: None,
    })
    .await?
    {
        IpcPayload::TestResult { result } if result.dry_run => Ok(result),
        _ => Err(DomainError::new(
            ErrorCode::ProtocolMismatch,
            "Expected a host dry-run result",
        )),
    }
}

fn watch_error(err: notify::Error) -> DomainError {
    DomainError::new(
        ErrorCode::StorageError,
        format!("Cannot watch plugin directory: {err}"),
    )
}

/// Watch the parent directory so editors that replace plugin.json by rename
/// continue to work. Keep at most one pending rescan while the host is busy.
pub async fn dev(
    dir: &Path,
    send: impl AsyncFn(IpcCommand) -> DomainResult<IpcPayload>,
) -> DomainResult<()> {
    let dir = dir.canonicalize().map_err(io_error)?;
    let (tx, mut changes) = mpsc::channel(1);
    let on_change = move |event: notify::Result<notify::Event>| {
        match event {
            Ok(e)
                if e.need_rescan()
                    || (!e.kind.is_access()
                        && e.paths
                            .iter()
                            .any(|p| p.file_name().is_some_and(|s| s == "plugin.json"))) => {}
            Ok(_) => return,
            Err(e) => eprintln!("{}", diagnostic(&watch_error(e))),
        }
        if let Err(mpsc::error::TrySendError::Full(())) = tx.try_send(()) {
            tracing::trace!("coalesced a plugin manifest rescan");
        }
    };
    let native = notify::recommended_watcher(on_change.clone()).and_then(|mut watcher| {
        watcher.watch(&dir, RecursiveMode::NonRecursive)?;
        Ok(watcher)
    });
    // Some sandboxed macOS sessions cannot start an FSEvents stream.
    // Monitor mtimes and lengths there without hashing unrelated project files.
    let _watcher: Box<dyn Watcher + Send> = match native {
        Ok(watcher) => Box::new(watcher),
        Err(_) => {
            let config = Config::default().with_poll_interval(Duration::from_millis(350));
            let mut poll = PollWatcher::new(on_change, config).map_err(watch_error)?;
            poll.watch(&dir, RecursiveMode::NonRecursive)
                .map_err(watch_error)?;
            Box::new(poll)
        }
    };
    let watch = async {
        loop {
            match sync_once(&dir, &send).await {
                Ok(test) => println!("{}", serde_json::json!(test)),
                Err(error) => eprintln!("{}", diagnostic(&error)),
            }
            changes
                .recv()
                .await
                .ok_or_else(|| DomainError::new(ErrorCode::Internal, "File watcher stopped"))?;
            sleep(Duration::from_millis(100)).await;
            let _ = changes.try_recv();
        }
    };
    tokio::select! {
        result = watch => result,
        exit = tokio::signal::ctrl_c() => exit.map_err(io_error),
    }
}
