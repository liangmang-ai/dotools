use super::{
    AppService, NoopPlatformSearch, Storage, TestActions, TestClipboard, TestNotifier, make_service,
};
use dotools_platform::ClipboardBackend;
use std::sync::Arc;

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

fn reopen(root: &std::path::Path, clipboard: Arc<TestClipboard>) -> Arc<AppService> {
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
