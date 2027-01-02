use super::make_service;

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
