use super::{
    AppService, NoopPlatformSearch, Storage, TestActions, TestClipboard, TestNotifier, make_service,
};
use dotools_platform::{ClipboardBackend, ForegroundWindowIdentity, PasteOutcome};
use dotools_protocol::DomainResult;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

#[test]
fn enabling_and_resuming_skip_current_contents_but_capture_the_next_copy() {
    let (svc, _, _) = make_service(false);
    let root = svc.storage.paths().root.clone();
    let mut policy = svc.clipboard_policy();
    assert!(!policy.enabled);

    for (index, (enabled, paused)) in [(false, false), (true, true), (false, false)]
        .into_iter()
        .enumerate()
    {
        policy.enabled = enabled;
        policy.paused = paused;
        svc.set_clipboard_policy(policy.clone()).unwrap();
        svc.clipboard
            .write_text(&format!("private{index}"))
            .unwrap();
        assert_eq!(svc.poll_clipboard_once().unwrap(), None);

        policy.enabled = true;
        policy.paused = false;
        svc.set_clipboard_policy(policy.clone()).unwrap();
        assert_eq!(svc.poll_clipboard_once().unwrap(), None);
        assert_eq!(svc.poll_clipboard_once().unwrap(), None);

        let next = format!("public{index}");
        svc.clipboard.write_text(&next).unwrap();
        let captured = svc.poll_clipboard_once().unwrap().unwrap();
        assert_eq!(captured.text_content, Some(next));
        assert_eq!(svc.poll_clipboard_once().unwrap(), None);
    }
    assert_eq!(svc.storage.list_clipboard(None, 10).unwrap().len(), 3);
    drop(svc);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn empty_baseline_and_active_policy_edits_do_not_swallow_the_next_copy() {
    let (svc, _, _) = make_service(false);
    let root = svc.storage.paths().root.clone();
    let mut policy = svc.clipboard_policy();
    policy.enabled = true;
    svc.set_clipboard_policy(policy.clone()).unwrap();
    svc.clipboard.write_text("first").unwrap();
    policy.retention_days = None;
    svc.set_clipboard_policy(policy).unwrap();
    assert_eq!(
        svc.poll_clipboard_once()
            .unwrap()
            .unwrap()
            .text_content
            .as_deref(),
        Some("first")
    );
    drop(svc);
    std::fs::remove_dir_all(root).unwrap();
}

fn reopen(root: &std::path::Path, clipboard: Arc<dyn ClipboardBackend>) -> Arc<AppService> {
    AppService::with_backends(
        Storage::open(root).unwrap(),
        false,
        Arc::new(TestActions::default()),
        Arc::new(NoopPlatformSearch),
        Arc::new(TestNotifier::default()),
        clipboard,
    )
    .unwrap()
}

#[test]
fn restart_restores_policy_and_treats_offline_contents_as_the_baseline() {
    let (svc, _, _) = make_service(false);
    let root = svc.storage.paths().root.clone();
    let mut policy = svc.clipboard_policy();
    policy.enabled = true;
    policy.retention_days = None;
    policy.excluded_apps.push("Custom App".into());
    policy.max_single_item_bytes = 200;
    svc.set_clipboard_policy(policy.clone()).unwrap();
    drop(svc);

    let clipboard = Arc::new(TestClipboard::default());
    clipboard.write_text("offline").unwrap();
    let svc = reopen(&root, clipboard.clone());
    assert_eq!(svc.clipboard_policy(), policy);
    assert_eq!(svc.poll_clipboard_once().unwrap(), None);
    clipboard.write_text("online").unwrap();
    assert!(svc.poll_clipboard_once().unwrap().is_some());

    policy.paused = true;
    svc.set_clipboard_policy(policy.clone()).unwrap();
    drop(svc);
    let svc = reopen(&root, clipboard);
    assert_eq!(svc.clipboard_policy(), policy);
    svc.clipboard.write_text("paused").unwrap();
    assert_eq!(svc.poll_clipboard_once().unwrap(), None);
    drop(svc);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn startup_sweep_applies_the_saved_retention_period() {
    let (svc, _, _) = make_service(false);
    let root = svc.storage.paths().root.clone();
    let mut policy = svc.clipboard_policy();
    policy.enabled = true;
    policy.retention_days = Some(0);
    svc.set_clipboard_policy(policy.clone()).unwrap();
    svc.storage
        .record_text_clipboard(&policy, "expired", None)
        .unwrap();
    assert_eq!(svc.storage.list_clipboard(None, 5).unwrap().len(), 1);
    drop(svc);
    let svc = reopen(&root, Arc::new(TestClipboard::default()));
    assert!(svc.storage.list_clipboard(None, 5).unwrap().is_empty());
    drop(svc);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn malformed_policy_suspends_capture_and_retention() {
    let (svc, _, _) = make_service(false);
    let root = svc.storage.paths().root.clone();
    svc.storage
        .set_host_setting("clipboard_policy", r#"{"enabled":true}"#)
        .unwrap();
    drop(svc);
    let svc = reopen(&root, Arc::new(TestClipboard::default()));
    let policy = svc.clipboard_policy();
    assert!(!policy.enabled);
    assert_eq!(policy.retention_days, None);
    drop(svc);
    std::fs::remove_dir_all(root).unwrap();
}

#[derive(Default)]
struct CountingClipboard {
    inner: TestClipboard,
    report_reader: Option<tokio::sync::mpsc::UnboundedSender<std::thread::ThreadId>>,
    generation: AtomicU64,
    sensitive: AtomicBool,
    change_during_read: AtomicBool,
    reads: AtomicUsize,
    inspections: AtomicUsize,
}

impl ClipboardBackend for CountingClipboard {
    fn change_count(&self) -> DomainResult<Option<u64>> {
        Ok(Some(self.generation.load(Ordering::SeqCst)))
    }
    fn read_text(&self) -> DomainResult<Option<String>> {
        if let Some(sender) = &self.report_reader {
            let _ = sender.send(std::thread::current().id());
        }
        self.reads.fetch_add(1, Ordering::SeqCst);
        let text = self.inner.read_text()?;
        if self.change_during_read.swap(false, Ordering::SeqCst) {
            self.write_text("changed")?;
        }
        Ok(text)
    }
    fn write_text(&self, text: &str) -> DomainResult<()> {
        self.inner.write_text(text)?;
        self.generation.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn has_sensitive_exclusion_marker(&self) -> bool {
        self.inspections.fetch_add(1, Ordering::SeqCst);
        self.sensitive.load(Ordering::SeqCst)
    }
    fn capture_foreground_window(&self) -> Option<ForegroundWindowIdentity> {
        None
    }
    fn verify_and_paste(
        &self,
        text: &str,
        expected: Option<&ForegroundWindowIdentity>,
    ) -> DomainResult<PasteOutcome> {
        self.inner.verify_and_paste(text, expected)
    }
}

#[test]
fn unchanged_generations_are_not_read_and_unstable_snapshots_are_discarded() {
    let root = std::env::temp_dir().join(format!("clipboard-{}", uuid::Uuid::new_v4()));
    let clipboard = Arc::new(CountingClipboard::default());
    let svc = reopen(&root, clipboard.clone());
    let mut policy = svc.clipboard_policy();
    policy.enabled = true;
    svc.set_clipboard_policy(policy).unwrap();
    for _ in 0..5 {
        assert_eq!(svc.poll_clipboard_once().unwrap(), None);
    }
    assert_eq!(clipboard.inspections.load(Ordering::SeqCst), 0);
    assert_eq!(clipboard.reads.load(Ordering::SeqCst), 0);

    clipboard.write_text("concealed").unwrap();
    clipboard.sensitive.store(true, Ordering::SeqCst);
    assert_eq!(svc.poll_clipboard_once().unwrap(), None);
    assert_eq!(svc.poll_clipboard_once().unwrap(), None);
    assert_eq!(clipboard.inspections.load(Ordering::SeqCst), 1);
    assert_eq!(clipboard.reads.load(Ordering::SeqCst), 0);

    clipboard.sensitive.store(false, Ordering::SeqCst);
    clipboard.write_text("unstable").unwrap();
    clipboard.change_during_read.store(true, Ordering::SeqCst);
    assert_eq!(svc.poll_clipboard_once().unwrap(), None);
    let entry = svc.poll_clipboard_once().unwrap().unwrap();
    assert_eq!(entry.text_content.as_deref(), Some("changed"));
    assert_eq!(svc.poll_clipboard_once().unwrap(), None);
    assert_eq!(clipboard.reads.load(Ordering::SeqCst), 2);
    assert_eq!(svc.storage.list_clipboard(None, 10).unwrap().len(), 1);
    drop(svc);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn clipboard_monitor_runs_blocking_reads_off_the_async_worker_and_stops() {
    let root = std::env::temp_dir().join(format!("clipboard-{}", uuid::Uuid::new_v4()));
    let (sender, mut reader) = tokio::sync::mpsc::unbounded_channel();
    let clipboard = Arc::new(CountingClipboard {
        report_reader: Some(sender),
        ..Default::default()
    });
    let svc = reopen(&root, clipboard.clone());
    let mut policy = svc.clipboard_policy();
    policy.enabled = true;
    svc.set_clipboard_policy(policy).unwrap();
    clipboard.write_text("copied").unwrap();

    let (shutdown, rx) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(svc.clone().monitor_clipboard(rx));
    let timeout = std::time::Duration::from_secs(5);
    let thread = tokio::time::timeout(timeout, reader.recv())
        .await
        .unwrap()
        .unwrap();
    assert_ne!(thread, std::thread::current().id());
    shutdown.send(true).unwrap();
    tokio::time::timeout(timeout, worker)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(svc.storage.list_clipboard(None, 10).unwrap().len(), 1);
    drop(svc);
    std::fs::remove_dir_all(root).unwrap();
}
