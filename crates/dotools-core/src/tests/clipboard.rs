use super::{AppService, Storage, TestActions, TestClipboard, TestNotifier, make_service};
use dotools_platform::{ClipboardBackend, ForegroundWindowIdentity, PasteOutcome};
use dotools_protocol::DomainResult;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

#[test]
fn disk_pressure_retries_the_same_copy_but_oversized_items_are_skipped_once() {
    let (svc, _, _) = make_service(false);
    let mut policy = svc.clipboard_policy();
    policy.enabled = true;
    policy.min_free_disk_bytes = u64::MAX;
    svc.set_clipboard_policy(policy.clone()).unwrap();
    svc.clipboard.write_text("retry").unwrap();
    assert!(svc.poll_clipboard_once().is_err());
    policy.min_free_disk_bytes = 0;
    svc.set_clipboard_policy(policy.clone()).unwrap();
    assert_eq!(
        svc.poll_clipboard_once()
            .unwrap()
            .unwrap()
            .text_content
            .as_deref(),
        Some("retry")
    );
    assert!(svc.poll_clipboard_once().unwrap().is_none());
    policy.max_single_item_bytes = 6;
    svc.set_clipboard_policy(policy).unwrap();
    svc.clipboard.write_text("oversized").unwrap();
    assert!(svc.poll_clipboard_once().is_err());
    assert!(svc.poll_clipboard_once().unwrap().is_none());
}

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
    frontmost: std::sync::Mutex<Option<ForegroundWindowIdentity>>,
    report_reader: Option<tokio::sync::mpsc::UnboundedSender<std::thread::ThreadId>>,
    panic_once: AtomicBool,
    generation: AtomicU64,
    sensitive: AtomicBool,
    change_during_read: AtomicBool,
    switch_during_read: AtomicBool,
    reads: AtomicUsize,
    inspections: AtomicUsize,
}

impl ClipboardBackend for CountingClipboard {
    fn change_count(&self) -> DomainResult<Option<u64>> {
        Ok(Some(self.generation.load(Ordering::SeqCst)))
    }
    fn read_text(&self) -> DomainResult<Option<String>> {
        assert!(
            !self.panic_once.swap(false, Ordering::SeqCst),
            "injected clipboard failure"
        );
        if let Some(sender) = &self.report_reader {
            let _ = sender.send(std::thread::current().id());
        }
        self.reads.fetch_add(1, Ordering::SeqCst);
        let text = self.inner.read_text()?;
        if self.switch_during_read.swap(false, Ordering::SeqCst) {
            *self.frontmost.lock().unwrap() = Some(ForegroundWindowIdentity {
                pid: 2,
                app_name: "Passwords".into(),
                bundle_id: None,
            });
        }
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
        self.frontmost.lock().unwrap().clone()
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
fn foreground_switch_during_capture_discards_that_generation() {
    let root = std::env::temp_dir().join(format!("clipboard-{}", uuid::Uuid::new_v4()));
    let clipboard = Arc::new(CountingClipboard::default());
    let svc = reopen(&root, clipboard.clone());
    let mut policy = svc.clipboard_policy();
    policy.enabled = true;
    svc.set_clipboard_policy(policy).unwrap();
    clipboard.write_text("private").unwrap();
    clipboard.switch_during_read.store(true, Ordering::SeqCst);
    assert_eq!(svc.poll_clipboard_once().unwrap(), None);
    *clipboard.frontmost.lock().unwrap() = None;
    assert_eq!(svc.poll_clipboard_once().unwrap(), None);
    assert!(svc.storage.list_clipboard(None, 10).unwrap().is_empty());
    drop(svc);
    std::fs::remove_dir_all(root).unwrap();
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
async fn clipboard_monitor_recovers_after_a_blocking_backend_panic() {
    let dir = tempfile::tempdir().unwrap();
    let (sender, mut reads) = tokio::sync::mpsc::unbounded_channel();
    let clipboard = Arc::new(CountingClipboard {
        report_reader: Some(sender),
        ..Default::default()
    });
    let svc = reopen(dir.path(), clipboard.clone());
    let mut policy = svc.clipboard_policy();
    policy.enabled = true;
    svc.set_clipboard_policy(policy).unwrap();
    clipboard.write_text("example").unwrap();
    clipboard.panic_once.store(true, Ordering::SeqCst);
    let (shutdown, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(svc.clone().monitor_clipboard(rx));
    tokio::time::timeout(std::time::Duration::from_secs(5), reads.recv())
        .await
        .unwrap()
        .unwrap();
    let report = svc.diagnostics_report().await.unwrap();
    assert_eq!(report.clipboard_worker.interruptions, 1);
    assert!(report.clipboard_worker.running);
    assert_eq!(report.reminder_worker.interruptions, 0);
    shutdown.send(true).unwrap();
    task.await.unwrap();
    assert_eq!(svc.storage.list_clipboard(None, 10).unwrap().len(), 1);
    assert!(
        !svc.diagnostics_report()
            .await
            .unwrap()
            .clipboard_worker
            .running
    );
}

#[tokio::test(flavor = "current_thread")]
async fn policy_wakes_dormant_monitor_without_capturing_disabled_or_paused_copies() {
    let dir = tempfile::tempdir().unwrap();
    let clipboard = Arc::new(CountingClipboard::default());
    let svc = reopen(dir.path(), clipboard.clone());
    let (shutdown, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(svc.clone().monitor_clipboard(rx));
    tokio::task::yield_now().await;
    let mut policy = svc.clipboard_policy();
    for n in 1..=2 {
        clipboard.write_text("before consent").unwrap();
        policy.enabled = true;
        policy.paused = false;
        svc.set_clipboard_policy(policy.clone()).unwrap();
        clipboard.write_text(&format!("visible{n}")).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while svc.storage.list_clipboard(None, 10).unwrap().len() < n {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("monitor did not resume");
        policy.paused = true;
        svc.set_clipboard_policy(policy.clone()).unwrap();
        tokio::task::yield_now().await;
    }
    shutdown.send(true).unwrap();
    task.await.unwrap();
    assert_eq!(clipboard.reads.load(Ordering::SeqCst), 2);
    for entry in svc.storage.list_clipboard(None, 10).unwrap() {
        assert!(entry.text_content.unwrap().starts_with("visible"));
    }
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

#[test]
fn localized_password_manager_names_are_excluded_from_storage() {
    let (svc, _, _) = make_service(false);
    let root = svc.storage.paths().root.clone();
    let mut policy = svc.clipboard_policy();
    policy.enabled = true;
    for app in [
        "密码",
        "钥匙串访问",
        "密碼",
        "鑰匙圈存取",
        "com.apple.Passwords",
        "com.apple.keychainaccess",
        "com.1password.1password",
        "com.bitwarden.desktop",
        "org.keepassxc.keepassxc",
        "1Password.EXE",
    ] {
        let result = svc
            .storage
            .record_text_clipboard(&policy, "private", Some(app.into()))
            .unwrap();
        assert!(result.is_none(), "allowed {app}");
    }
    assert!(svc.storage.list_clipboard(None, 10).unwrap().is_empty());
    drop(svc);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn either_name_or_bundle_id_blocks_capture_even_after_switching_apps() {
    let root = std::env::temp_dir().join(format!("clipboard-{}", uuid::Uuid::new_v4()));
    let clipboard = Arc::new(CountingClipboard::default());
    let svc = reopen(&root, clipboard.clone());
    let mut policy = svc.clipboard_policy();
    policy.enabled = true;
    policy.excluded_apps = vec!["Passwords".into(), "com.local.vault".into()];
    svc.set_clipboard_policy(policy).unwrap();
    let app = |name: &str, id: &str| ForegroundWindowIdentity {
        pid: 123,
        app_name: name.to_string(),
        bundle_id: Some(id.to_string()),
    };
    for identity in [
        app("密码", "unknown"),
        app("Mots de passe", "COM.APPLE.PASSWORDS"),
        app("Custom", "com.local.vault"),
    ] {
        *clipboard.frontmost.lock().unwrap() = Some(identity);
        clipboard.write_text("private").unwrap();
        assert_eq!(svc.poll_clipboard_once().unwrap(), None);
        *clipboard.frontmost.lock().unwrap() = Some(app("Editor", "org.example.editor"));
        assert_eq!(svc.poll_clipboard_once().unwrap(), None);
    }
    clipboard.write_text("public").unwrap();
    let entry = svc.poll_clipboard_once().unwrap().unwrap();
    assert_eq!(entry.source_app.as_deref(), Some("Editor"));
    assert_eq!(svc.storage.list_clipboard(None, 10).unwrap().len(), 1);
    drop(svc);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reducing_quota_trims_unpinned_data_without_waiting_for_capture() {
    let (svc, _, _) = make_service(false);
    let root = svc.storage.paths().root.clone();
    let mut policy = svc.clipboard_policy();
    policy.enabled = true;
    policy.retention_days = None;
    svc.set_clipboard_policy(policy.clone()).unwrap();
    let pinned = svc
        .storage
        .record_text_clipboard(&policy, "pinned", None)
        .unwrap()
        .unwrap();
    svc.storage.set_clipboard_pinned(&pinned.id, true).unwrap();
    svc.storage
        .record_text_clipboard(&policy, "evict", None)
        .unwrap();
    policy.max_storage_bytes = 2;
    svc.set_clipboard_policy(policy.clone()).unwrap();
    let stats = svc.storage.clipboard_stats(&policy).unwrap();
    assert_eq!(stats.total_entries, 1);
    assert_eq!(stats.pinned_entries, 1);
    assert!(stats.quota_paused);
    svc.storage.set_clipboard_pinned(&pinned.id, false).unwrap();
    assert_eq!(svc.prune_expired_clipboard_now().unwrap(), 1);
    assert!(svc.storage.list_clipboard(None, 5).unwrap().is_empty());
    drop(svc);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn pinned_quota_stops_full_reads_until_unpinning_and_recovers_the_same_copy() {
    let root = std::env::temp_dir().join(format!("clipboard-{}", uuid::Uuid::new_v4()));
    let clipboard = Arc::new(CountingClipboard::default());
    let svc = reopen(&root, clipboard.clone());
    let mut policy = svc.clipboard_policy();
    policy.enabled = true;
    policy.min_free_disk_bytes = 0;
    policy.max_storage_bytes = 6;
    svc.set_clipboard_policy(policy).unwrap();
    clipboard.write_text("pinned").unwrap();
    let pinned = svc.poll_clipboard_once().unwrap().unwrap();
    svc.set_clipboard_pinned_ui(&pinned.id, true).unwrap();
    clipboard.write_text("retry").unwrap();
    let errors = (0..100)
        .filter(|_| svc.poll_clipboard_once().is_err())
        .count();
    assert_eq!(errors, 1);
    assert_eq!(clipboard.reads.load(Ordering::SeqCst), 2);
    svc.set_clipboard_pinned_ui(&pinned.id, false).unwrap();
    assert_eq!(
        svc.poll_clipboard_once()
            .unwrap()
            .unwrap()
            .text_content
            .as_deref(),
        Some("retry")
    );
    assert_eq!(clipboard.reads.load(Ordering::SeqCst), 3);
    drop(svc);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test(start_paused = true)]
async fn transient_write_failure_retries_with_backoff_and_resets_on_change() {
    let root = std::env::temp_dir().join(format!("clipboard-{}", uuid::Uuid::new_v4()));
    let clipboard = Arc::new(CountingClipboard::default());
    let svc = reopen(&root, clipboard.clone());
    let mut policy = svc.clipboard_policy();
    policy.enabled = true;
    policy.min_free_disk_bytes = u64::MAX;
    svc.set_clipboard_policy(policy.clone()).unwrap();
    clipboard.write_text("first").unwrap();
    assert!(svc.poll_clipboard_once().is_err());
    for (elapsed, reads) in [(0, 1), (1, 2), (1, 2), (1, 3), (3, 3), (1, 4)] {
        tokio::time::advance(std::time::Duration::from_secs(elapsed)).await;
        assert!(svc.poll_clipboard_once().unwrap().is_none());
        assert_eq!(clipboard.reads.load(Ordering::SeqCst), reads);
    }
    clipboard.write_text("second").unwrap();
    let _ = svc.poll_clipboard_once();
    assert_eq!(clipboard.reads.load(Ordering::SeqCst), 5);
    policy.min_free_disk_bytes = 0;
    svc.set_clipboard_policy(policy).unwrap();
    assert_eq!(
        svc.poll_clipboard_once()
            .unwrap()
            .unwrap()
            .text_content
            .as_deref(),
        Some("second")
    );
    drop(svc);
    std::fs::remove_dir_all(root).unwrap();
}
