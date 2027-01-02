use super::*;
use async_trait::async_trait;
use dotools_platform::{
    ClipboardBackend, ForegroundWindowIdentity, NotificationBackend, NotificationReceipt,
    PasteOutcome, PlatformActions,
};
use std::{
    collections::VecDeque,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::{Notify, watch};

#[derive(Default)]
struct Scripted {
    calls: Mutex<Vec<ActionSpec>>,
    replies: Mutex<VecDeque<ExecutionOutcome>>,
    started: Notify,
    stall: bool,
}

#[async_trait]
impl ActionSink for Scripted {
    async fn perform(&self, action: &ActionSpec, _: &[Permission]) -> DomainResult<StepResult> {
        self.calls.lock().unwrap().push(action.clone());
        self.started.notify_one();
        if self.stall {
            std::future::pending::<()>().await;
        }
        Ok(StepResult::Finished(
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(ExecutionOutcome::Succeeded),
        ))
    }
}

fn step(id: &str, action: ActionSpec) -> WorkflowStep {
    WorkflowStep {
        id: id.into(),
        name: None,
        action,
        timeout_ms: None,
        on_error: StepErrorPolicy::Stop,
        irreversible: false,
        when: None,
    }
}
fn wait() -> ActionSpec {
    ActionSpec::WaitWindow {
        app_or_title: "Editor".into(),
        timeout_ms: 1000,
    }
}
fn launch(app: &str, if_running: IfRunningPolicy) -> ActionSpec {
    ActionSpec::LaunchApp {
        app_id: app.into(),
        args: Vec::new(),
        if_running,
    }
}
fn notify() -> ActionSpec {
    ActionSpec::Notify {
        title: "Ready".into(),
        body: "Ready".into(),
    }
}
fn workflow(steps: Vec<WorkflowStep>) -> PluginManifest {
    let mut m = parse_strict_plugin_str(&low()).unwrap();
    m.permissions = steps
        .iter()
        .flat_map(|s| derive_action_permissions(&s.action))
        .collect();
    m.kind = PluginKind::Workflow;
    m.action = None;
    m.workflow = Some(WorkflowSpec {
        steps,
        max_duration_ms: None,
        concurrency: ConcurrencyPolicy::Reject,
    });
    m
}
fn executor(sink: Arc<dyn ActionSink>) -> WorkflowExecutor {
    WorkflowExecutor::new(sink, PlatformTarget::Macos)
}
fn signal() -> watch::Receiver<bool> {
    watch::channel(false).1
}
async fn run(sink: Arc<dyn ActionSink>, m: &PluginManifest) -> ExecutionReport {
    executor(sink)
        .execute(m, &m.permissions, "", signal())
        .await
        .unwrap()
}

#[tokio::test]
async fn single_action_and_encoded_urls_require_exact_grants_and_second_validation() {
    let sink = Arc::new(Scripted::default());
    let e = executor(sink.clone());
    let mut m = parse_strict_plugin_str(&low()).unwrap();
    assert_eq!(
        e.execute(&m, &[], "", signal()).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    e.execute(&m, &m.permissions, "", signal()).await.unwrap();
    m.action = Some(ActionSpec::SearchTemplate {
        url_template: "https://example.org/?q={query}".into(),
        encode_query: None,
    });
    e.execute(&m, &m.permissions, "a &中文", signal())
        .await
        .unwrap();
    let expanded = sink.calls.lock().unwrap()[1].clone();
    assert!(
        matches!(expanded,ActionSpec::OpenUrl{url} if url == "https://example.org/?q=a%20%26%E4%B8%AD%E6%96%87")
    );
    m.action = Some(ActionSpec::SearchTemplate {
        url_template: "https://{query}/search".into(),
        encode_query: Some(false),
    });
    validate_manifest(&m).unwrap();
    for input in ["[broken", "invalid host", "example.org:99999"] {
        assert!(
            e.execute(&m, &m.permissions, input, signal())
                .await
                .is_err()
        );
    }
    m.platforms = vec![PlatformTarget::Windows];
    assert_eq!(
        e.execute(&m, &m.permissions, "", signal())
            .await
            .unwrap_err()
            .code,
        ErrorCode::PlatformUnsupported
    );
    assert_eq!(sink.calls.lock().unwrap().len(), 2);
}

#[test]
fn search_paths_and_custom_urls_distinguish_spaces_from_literal_plus_signs() {
    for (scheme, template) in [
        ("https", "https://zh.wikipedia.org/wiki/{query}"),
        ("notes", "notes://search/{query}"),
    ] {
        let grants = [Permission::OpenUrl {
            schemes: vec![scheme.into()],
        }];
        let action = ActionSpec::SearchTemplate {
            url_template: template.into(),
            encode_query: Some(true),
        };
        let expanded = crate::workflow::expand(&action, "New York+C++/A", &grants).unwrap();
        assert_eq!(
            expanded,
            ActionSpec::OpenUrl {
                url: template.replace("{query}", "New%20York%2BC%2B%2B%2FA")
            }
        );
    }
}

#[tokio::test]
async fn w01_finite_conditions_and_bounded_retry() {
    let sink = Arc::new(Scripted::default());
    let mut first = step("probe", wait());
    first.on_error = StepErrorPolicy::Retry { max_attempts: 2 };
    let mut next = step("next", notify());
    next.when = Some(StepCondition::StepSucceeded {
        step_id: "probe".into(),
    });
    next.on_error = StepErrorPolicy::Skip;
    let mut fallback = step("fallback", notify());
    fallback.when = Some(StepCondition::StepFailed {
        step_id: "next".into(),
    });
    let mut windows = step("windows", wait());
    windows.when = Some(StepCondition::Platform {
        platform: PlatformTarget::Windows,
    });
    let mut other = step("other", notify());
    other.when = Some(StepCondition::StepSkipped {
        step_id: "windows".into(),
    });
    let m = workflow(vec![first, next, fallback, windows, other]);
    sink.replies.lock().unwrap().extend([
        ExecutionOutcome::Failed,
        ExecutionOutcome::Succeeded,
        ExecutionOutcome::Failed,
    ]);
    let report = run(sink.clone(), &m).await;
    assert_eq!(report.outcome, ExecutionOutcome::Succeeded);
    assert_eq!(report.steps[0].attempts, 2);
    assert_eq!(report.steps[2].attempts, 1);
    assert_eq!(report.steps[3].result, StepResult::Skipped);
    assert_eq!(report.steps[4].attempts, 1);
    assert_eq!(sink.calls.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn w02_irreversible_and_unknown_effects_never_repeat_or_continue() {
    let sink = Arc::new(Scripted::default());
    let mut irreversible = step("open", launch("Editor", IfRunningPolicy::Focus));
    irreversible.on_error = StepErrorPolicy::Retry { max_attempts: 2 };
    let m = workflow(vec![irreversible.clone()]);
    let error = executor(sink.clone())
        .execute(&m, &m.permissions, "", signal())
        .await
        .unwrap_err();
    assert!(
        error
            .issues
            .iter()
            .any(|i| i.code == "irreversible_retry_forbidden")
    );
    assert!(sink.calls.lock().unwrap().is_empty());
    irreversible.on_error = StepErrorPolicy::Skip;
    sink.replies
        .lock()
        .unwrap()
        .push_back(ExecutionOutcome::OutcomeUnknown);
    let m = workflow(vec![irreversible, step("never", notify())]);
    let report = run(sink.clone(), &m).await;
    assert_eq!(report.outcome, ExecutionOutcome::OutcomeUnknown);
    assert_eq!(report.steps.len(), 1);
    assert_eq!(sink.calls.lock().unwrap().len(), 1);
    let mut probe = step("probe", wait());
    probe.on_error = StepErrorPolicy::Retry { max_attempts: 3 };
    sink.replies
        .lock()
        .unwrap()
        .push_back(ExecutionOutcome::OutcomeUnknown);
    assert_eq!(
        run(sink.clone(), &workflow(vec![probe])).await.steps[0].attempts,
        1
    );
}

#[tokio::test]
async fn w02_timeout_total_budget_explicit_handover_and_cancellation() {
    let stall = Arc::new(Scripted {
        stall: true,
        ..Default::default()
    });
    let mut probe = step("probe", wait());
    probe.timeout_ms = Some(10);
    let mut m = workflow(vec![probe, step("never", notify())]);
    let result = run(stall.clone(), &m).await;
    assert_eq!(result.outcome, ExecutionOutcome::HandoverRequired);
    assert_eq!(result.steps[0].error_code, Some(ErrorCode::Timeout));
    assert_eq!(result.steps.len(), 1);
    let wf = m.workflow.as_mut().unwrap();
    wf.steps[0].timeout_ms = None;
    wf.max_duration_ms = Some(10);
    assert_eq!(
        run(stall.clone(), &m).await.outcome,
        ExecutionOutcome::HandoverRequired
    );
    let mut dispatch = step("notify", notify());
    dispatch.timeout_ms = Some(10);
    assert_eq!(
        run(stall, &workflow(vec![dispatch])).await.outcome,
        ExecutionOutcome::OutcomeUnknown
    );
    let mut probe = step("probe", wait());
    probe.on_error = StepErrorPolicy::Handover;
    let sink = Arc::new(Scripted::default());
    sink.replies
        .lock()
        .unwrap()
        .push_back(ExecutionOutcome::Failed);
    assert_eq!(
        run(sink, &workflow(vec![probe])).await.outcome,
        ExecutionOutcome::HandoverRequired
    );
    for (action, expected) in [
        (wait(), ExecutionOutcome::Cancelled),
        (notify(), ExecutionOutcome::OutcomeUnknown),
    ] {
        let stalled = Arc::new(Scripted {
            stall: true,
            ..Default::default()
        });
        let e = executor(stalled.clone());
        let m = workflow(vec![step("cancel", action)]);
        let (tx, rx) = watch::channel(false);
        let (report, ()) = tokio::join!(e.execute(&m, &m.permissions, "", rx), async {
            stalled.started.notified().await;
            tx.send(true).unwrap();
        });
        assert_eq!(report.unwrap().outcome, expected);
        let before = e
            .execute(&m, &m.permissions, "", tx.subscribe())
            .await
            .unwrap();
        assert_eq!(before.outcome, ExecutionOutcome::Cancelled);
        assert!(before.steps.is_empty());
    }
}

#[tokio::test]
async fn concurrent_invocation_reject_or_queue_respects_cancellation() {
    let stalled = Arc::new(Scripted {
        stall: true,
        ..Default::default()
    });
    let e = executor(stalled.clone());
    let m = workflow(vec![step("w", wait())]);
    let (tx, rx) = watch::channel(false);
    let (first, ()) = tokio::join!(e.execute(&m, &m.permissions, "", rx), async {
        stalled.started.notified().await;
        assert_eq!(
            e.execute(&m, &m.permissions, "", signal())
                .await
                .unwrap_err()
                .code,
            ErrorCode::OperationCancelled
        );
        let mut queued = m.clone();
        queued.workflow.as_mut().unwrap().concurrency = ConcurrencyPolicy::Queue;
        let (cancel, rx) = watch::channel(false);
        let (result, ()) = tokio::join!(e.execute(&queued, &queued.permissions, "", rx), async {
            tokio::task::yield_now().await;
            cancel.send(true).unwrap();
        });
        assert!(result.unwrap().steps.is_empty());
        tx.send(true).unwrap();
    });
    assert_eq!(first.unwrap().outcome, ExecutionOutcome::Cancelled);
    assert_eq!(stalled.calls.lock().unwrap().len(), 1);
}

#[derive(Default)]
struct Desktop {
    actions: Mutex<Vec<String>>,
    probes: AtomicUsize,
    notification_permission: Option<NotificationPermissionStatus>,
    notification_status: Option<OccurrenceStatus>,
    receipt_permission: Option<NotificationPermissionStatus>,
}
impl Desktop {
    fn log(&self, s: &str) -> DomainResult<()> {
        self.actions.lock().unwrap().push(s.into());
        Ok(())
    }
}
impl PlatformActions for Desktop {
    fn open_url(&self, _: &str) -> DomainResult<()> {
        self.log("url")
    }
    fn open_path(&self, _: &str) -> DomainResult<()> {
        self.log("path")
    }
    fn launch_app(&self, id: &str, _: &[String]) -> DomainResult<()> {
        self.log(id)
    }
    fn is_window_running(&self, key: &str) -> DomainResult<bool> {
        Ok(
            key == "Running"
                || (key == "Editor" && self.probes.fetch_add(1, Ordering::Relaxed) > 1),
        )
    }
}
impl RunningAppControl for Desktop {
    fn focus(&self, _: &str) -> DomainResult<()> {
        self.log("focus")
    }
    fn launch_new(&self, _: &str, _: &[String]) -> DomainResult<()> {
        self.log("new")
    }
}
#[async_trait]
impl NotificationBackend for Desktop {
    async fn permission_status(&self) -> NotificationPermissionStatus {
        self.notification_permission
            .unwrap_or(NotificationPermissionStatus::NotDetermined)
    }
    async fn send_now(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> DomainResult<NotificationReceipt> {
        self.log("notify")?;
        Ok(NotificationReceipt {
            status: self
                .notification_status
                .unwrap_or(OccurrenceStatus::Submitted),
            permission_status: self
                .receipt_permission
                .unwrap_or(self.permission_status().await),
            os_notification_id: None,
            detail: None,
        })
    }
}
impl ClipboardBackend for Desktop {
    fn read_text(&self) -> DomainResult<Option<String>> {
        panic!("unexpected clipboard read")
    }
    fn write_text(&self, _: &str) -> DomainResult<()> {
        self.log("copy")
    }
    fn has_sensitive_exclusion_marker(&self) -> bool {
        panic!()
    }
    fn capture_foreground_window(&self) -> Option<ForegroundWindowIdentity> {
        panic!()
    }
    fn verify_and_paste(
        &self,
        _: &str,
        _: Option<&ForegroundWindowIdentity>,
    ) -> DomainResult<PasteOutcome> {
        panic!()
    }
}

#[tokio::test]
async fn notify_respects_os_permissions_and_reports_submission_outcomes() {
    use NotificationPermissionStatus::{Denied, Granted, NotDetermined, Unavailable};
    use OccurrenceStatus::{Delivered, Failed, OutcomeUnknown, Submitted};
    let manifest = workflow(vec![step("notice", notify())]);
    for (permission, status, receipt, expected) in [
        (
            NotDetermined,
            Submitted,
            NotDetermined,
            ExecutionOutcome::Succeeded,
        ),
        (Granted, Delivered, Granted, ExecutionOutcome::Succeeded),
        (
            NotDetermined,
            Failed,
            NotDetermined,
            ExecutionOutcome::Failed,
        ),
        (
            NotDetermined,
            OutcomeUnknown,
            NotDetermined,
            ExecutionOutcome::OutcomeUnknown,
        ),
        (Granted, Submitted, Denied, ExecutionOutcome::Failed),
        (Denied, Submitted, Granted, ExecutionOutcome::Failed),
        (Unavailable, Submitted, Granted, ExecutionOutcome::Failed),
    ] {
        let desktop = Arc::new(Desktop {
            notification_permission: Some(permission),
            notification_status: Some(status),
            receipt_permission: Some(receipt),
            ..Default::default()
        });
        let sink = Arc::new(PlatformActionSink::new(
            desktop.clone(),
            desktop.clone(),
            desktop.clone(),
        ));
        let report = run(sink, &manifest).await;
        assert_eq!(
            report.outcome, expected,
            "{permission:?} {status:?} {receipt:?}"
        );
        if matches!(permission, Denied | Unavailable) {
            assert_eq!(
                report.steps[0].error_code,
                Some(ErrorCode::PermissionDenied)
            );
            assert!(desktop.actions.lock().unwrap().is_empty());
        } else {
            assert_eq!(*desktop.actions.lock().unwrap(), ["notify"]);
        }
    }
}

#[tokio::test]
async fn notify_dry_run_warns_that_os_permission_and_delivery_are_unchecked() {
    let h = host();
    let candidate = workflow(vec![step("notice", notify())]);
    let result = h
        .manager
        .test_plugin(
            A.client_id,
            TestPluginTarget::CandidateJson {
                manifest_json: serde_json::to_string(&candidate).unwrap(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(result.valid && result.dry_run);
    assert_eq!(result.step_traces[0].action_type, "notify");
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.contains("notification permission"))
    );
}

#[tokio::test]
async fn catalog_and_dispatch_apply_argument_checks_to_the_current_target() {
    let desktop = Arc::new(Desktop::default());
    let apps = crate::AppCatalog::default();
    let install = |name: &str| {
        apps.replace(&[dotools_platform::DiscoveredApp {
            app_id: "app:desktop".into(),
            name: name.into(),
            path: format!("{name}.app"),
            localized_name: None,
            icon: None,
        }])
        .unwrap();
    };
    let sink = PlatformActionSink::new(desktop.clone(), desktop.clone(), desktop.clone())
        .with_app_catalog(apps.clone());
    let request = |args| {
        workflow(vec![step(
            "launch",
            ActionSpec::LaunchApp {
                app_id: "app:desktop".into(),
                args,
                if_running: IfRunningPolicy::LaunchNew,
            },
        )])
    };
    let granted = request(vec!["two words".into()]);
    let plain = request(vec![]);
    let launch =
        |manifest: &PluginManifest| manifest.workflow.as_ref().unwrap().steps[0].action.clone();
    for name in ["Notes", "Emacs", "Chrome", "Ghostty"] {
        install(name);
        assert_eq!(
            apps.validate(&granted).unwrap_err().code,
            ErrorCode::PermissionDenied
        );
        assert_eq!(
            sink.perform(&launch(&granted), &granted.permissions)
                .await
                .unwrap_err()
                .code,
            ErrorCode::PermissionDenied
        );
    }
    assert!(desktop.actions.lock().unwrap().is_empty());
    install("Terminal");
    apps.validate(&plain).unwrap();
    sink.perform(&launch(&plain), &plain.permissions)
        .await
        .unwrap();
    assert_eq!(*desktop.actions.lock().unwrap(), ["Terminal.app"]);
}

#[tokio::test]
async fn launch_policy_rechecks_documents_and_protocols_at_dispatch() {
    let desktop = Arc::new(Desktop::default());
    let sink = PlatformActionSink::new(desktop.clone(), desktop.clone(), desktop.clone());
    let h = host();
    let grant = Permission::OpenPath {
        allowed_roots: vec![h.root.0.to_string_lossy().into_owned()],
    };
    for name in ["sample.docm", "sample.unknown", "folder.pdf"] {
        let path = h.root.0.join(name);
        if name == "folder.pdf" {
            fs::create_dir(&path).unwrap();
        } else {
            fs::write(&path, b"test").unwrap();
        }
        let action = ActionSpec::OpenPath {
            path: path.to_string_lossy().into_owned(),
        };
        assert_eq!(
            sink.perform(&action, std::slice::from_ref(&grant))
                .await
                .unwrap_err()
                .code,
            ErrorCode::PermissionDenied
        );
    }
    for scheme in [
        "shortcuts",
        "ms-msdt",
        "search-ms",
        "ms-appinstaller",
        "vscode",
        "applescript",
        "unknown",
        "notes",
    ] {
        let url = format!("{scheme}://example");
        let action = ActionSpec::OpenUrl { url: url.clone() };
        let grants = derive_action_permissions(&action);
        assert!(sink.perform(&action, &grants).await.is_err(), "{scheme}");
        let template = ActionSpec::SearchTemplate {
            url_template: format!("{url}/{{query}}"),
            encode_query: Some(true),
        };
        assert!(
            crate::workflow::expand(&template, "test", &grants).is_err(),
            "{scheme}"
        );
    }
    assert!(desktop.actions.lock().unwrap().is_empty());
    let path = h.root.0.join("report.pdf");
    fs::write(&path, b"test").unwrap();
    sink.perform(
        &ActionSpec::OpenPath {
            path: path.to_string_lossy().into_owned(),
        },
        &[grant],
    )
    .await
    .unwrap();
    assert_eq!(*desktop.actions.lock().unwrap(), ["path"]);
}

#[tokio::test]
async fn w01_platform_adapter_orders_two_launches_waits_for_readiness_then_hands_over() {
    let h = host();
    let desktop = Arc::new(Desktop::default());
    let apps = crate::AppCatalog::default();
    apps.replace(
        &["Running", "Editor", "Browser"].map(|name| dotools_platform::DiscoveredApp {
            app_id: name.into(),
            name: name.into(),
            path: name.into(),
            localized_name: None,
            icon: None,
        }),
    )
    .unwrap();
    let sink = Arc::new(
        PlatformActionSink::new(desktop.clone(), desktop.clone(), desktop.clone())
            .with_app_catalog(apps)
            .with_running_app_control(desktop.clone()),
    );
    let path = h.root.0.join("fixture.txt");
    fs::write(&path, b"document").unwrap();
    let m = workflow(vec![
        step("skip", launch("Running", IfRunningPolicy::Skip)),
        step("focus", launch("Running", IfRunningPolicy::Focus)),
        step("new", launch("Running", IfRunningPolicy::LaunchNew)),
        step("a", launch("Editor", IfRunningPolicy::Focus)),
        step("b", launch("Browser", IfRunningPolicy::LaunchNew)),
        step("wait", wait()),
        step("delay", ActionSpec::Delay { duration_ms: 1 }),
        step(
            "url",
            ActionSpec::OpenUrl {
                url: "https://example.org".into(),
            },
        ),
        step(
            "path",
            ActionSpec::OpenPath {
                path: path.to_string_lossy().into_owned(),
            },
        ),
        step("notification", notify()),
        step(
            "clipboard",
            ActionSpec::ClipboardSet {
                text: "message".into(),
            },
        ),
        step(
            "handover",
            ActionSpec::PromptHandover {
                message: "请接管".into(),
            },
        ),
        step("never", notify()),
    ]);
    let report = run(sink, &m).await;
    assert_eq!(report.outcome, ExecutionOutcome::HandoverRequired);
    assert_eq!(report.handover_message.as_deref(), Some("请接管"));
    assert_eq!(report.steps[0].result, StepResult::Skipped);
    assert_eq!(desktop.probes.load(Ordering::Relaxed), 3);
    assert_eq!(
        *desktop.actions.lock().unwrap(),
        [
            "focus", "new", "Editor", "Browser", "url", "path", "notify", "copy"
        ]
    );
}
