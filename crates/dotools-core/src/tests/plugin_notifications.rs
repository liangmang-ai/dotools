use super::*;
use dotools_plugin::MutationContext;
use dotools_protocol::ExecutionOutcome;

fn manifest() -> String {
    serde_json::json!({
        "schema_version":1,"api_version":1,"id":"notice","name":"Notice",
        "version":"1","kind":"shortcut","runtime":"declarative",
        "triggers":[{"type":"keyword","keywords":["notice"]}],
        "permissions":[{"kind":"notify"}],
        "action":{"type":"notify","title":"Private title","body":"Private body"}
    })
    .to_string()
}

fn install(service: &AppService) {
    let payload = service
        .plugins
        .create_plugin(MutationContext::new("client"), &manifest(), false)
        .unwrap();
    assert!(matches!(payload, IpcPayload::PluginMutated { .. }));
}

fn meta() -> RequestMeta {
    RequestMeta {
        request_id: Uuid::new_v4().to_string(),
        idempotency_key: None,
        timeout_ms: None,
    }
}

#[tokio::test]
async fn launcher_wakes_only_after_the_new_plugin_index_is_searchable() {
    // Record what an immediately scheduled launcher would see at the exact
    // instant of the wake, before the IPC call can do any further work.
    struct Launcher {
        service: Arc<AppService>,
        results: Mutex<Vec<Option<String>>>,
    }
    impl std::task::Wake for Launcher {
        fn wake(self: Arc<Self>) {
            let hit = self
                .service
                .search_index
                .try_read()
                .expect("index still locked")
                .search("notice", 1)
                .into_iter()
                .next()
                .map(|item| item.title);
            self.results.lock().unwrap().push(hit);
        }
    }

    let (service, _, _) = make_service(false);
    let launcher = Arc::new(Launcher {
        service: service.clone(),
        results: Mutex::default(),
    });
    let waker = std::task::Waker::from(launcher.clone());
    let mut changes = service.subscribe_plugin_changes_ui();
    for (command, expected) in [
        (
            IpcCommand::CreatePlugin {
                manifest_json: manifest(),
                as_draft: false,
            },
            Some("Notice"),
        ),
        (
            IpcCommand::UpdatePlugin {
                plugin_id: "notice".into(),
                manifest_json: manifest().replace("Notice", "Edited"),
                expected_revision: 1,
                draft_id: None,
            },
            Some("Edited"),
        ),
        (
            IpcCommand::TogglePlugin {
                plugin_id: "notice".into(),
                expected_revision: 2,
                enabled: false,
            },
            None,
        ),
        (
            IpcCommand::RestorePlugin {
                plugin_id: "notice".into(),
                expected_revision: 3,
                target_revision: Some(1),
            },
            Some("Notice"),
        ),
        (
            IpcCommand::DeletePlugin {
                plugin_id: "notice".into(),
                expected_revision: 4,
            },
            None,
        ),
    ] {
        let mut notified = std::pin::pin!(changes.changed());
        assert!(
            notified
                .as_mut()
                .poll(&mut std::task::Context::from_waker(&waker))
                .is_pending()
        );
        service
            .dispatch_ipc_command("client", &meta(), command)
            .await
            .unwrap();
        assert_eq!(
            *launcher.results.lock().unwrap(),
            [expected.map(str::to_owned)]
        );
        launcher.results.lock().unwrap().clear();
        notified.await.unwrap();
    }
}

#[tokio::test]
async fn drafts_stay_quiet_until_publication_and_undo_refreshes_the_launcher() {
    let (service, _, _) = make_service(false);
    let mut changes = service.subscribe_plugin_changes_ui();
    let IpcPayload::DraftCreated { draft, .. } = service
        .dispatch_ipc_command(
            "client",
            &meta(),
            IpcCommand::CreatePlugin {
                manifest_json: manifest(),
                as_draft: true,
            },
        )
        .await
        .unwrap()
    else {
        panic!("missing draft");
    };
    assert!(!changes.has_changed().unwrap());
    assert!(service.search_local("notice", 1).unwrap().is_empty());
    service
        .dispatch_ipc_command(
            "client",
            &meta(),
            IpcCommand::CommitDraft {
                draft_id: draft.draft_id,
                expected_draft_revision: draft.draft_revision,
            },
        )
        .await
        .unwrap();
    assert!(changes.has_changed().unwrap());
    changes.borrow_and_update();
    assert_eq!(
        service.search_local("notice", 1).unwrap()[0].title,
        "Notice"
    );
    let new = service.take_new_shortcut_ui().unwrap();
    service
        .undo_auto_shortcut_ui(&new.id, new.active_revision)
        .unwrap();
    assert!(changes.has_changed().unwrap());
    assert!(service.search_local("notice", 1).unwrap().is_empty());
}

async fn run(service: &AppService) -> DomainResult<IpcPayload> {
    service
        .dispatch_ipc_command(
            "client",
            &meta(),
            IpcCommand::RunPlugin {
                plugin_id: "notice".into(),
                input: None,
            },
        )
        .await
}

#[tokio::test]
async fn notification_receipt_errors_survive_storage_and_ipc_projection() {
    use NotificationPermissionStatus::{Denied, Granted};
    let (service, _, notifier) = make_service(false);
    install(&service);
    for (status, permission_status, expected, code) in [
        (
            OccurrenceStatus::Failed,
            Granted,
            ExecutionOutcome::Failed,
            ErrorCode::Internal,
        ),
        (
            OccurrenceStatus::Submitted,
            Denied,
            ExecutionOutcome::Failed,
            ErrorCode::PermissionDenied,
        ),
        (
            OccurrenceStatus::OutcomeUnknown,
            Granted,
            ExecutionOutcome::OutcomeUnknown,
            ErrorCode::OutcomeUnknown,
        ),
    ] {
        *notifier.next_receipt.lock().unwrap() = Some(Ok(NotificationReceipt {
            status,
            permission_status,
            os_notification_id: None,
            detail: Some("Private detail".into()),
        }));
        let IpcPayload::RunResult {
            operation_id,
            outcome,
            ..
        } = run(&service).await.unwrap()
        else {
            panic!("missing plugin execution result")
        };
        assert_eq!(outcome, expected);
        let mut payload = service
            .dispatch_ipc_command("client", &meta(), IpcCommand::GetOperation { operation_id })
            .await
            .unwrap();
        let grants = service
            .storage
            .get_or_create_client_grants("client")
            .unwrap();
        crate::ipc::project(&mut payload, &grants).unwrap();
        assert!(!serde_json::to_string(&payload).unwrap().contains("Private"));
        let IpcPayload::Operation { operation } = payload else {
            panic!("missing operation")
        };
        assert_eq!(operation.steps[0].outcome, Some(expected));
        assert_eq!(operation.steps[0].error_code, Some(code));
    }
}

#[tokio::test]
async fn plugin_notice_enforces_grants_and_audits_each_send_for_its_caller() {
    let (service, _, notifier) = make_service(false);
    install(&service);
    let mut grants = service
        .storage
        .get_or_create_client_grants("client")
        .unwrap();
    grants.allow_reminders_write = false;
    service.set_client_grants_ui(&grants).unwrap();
    assert_eq!(
        run(&service).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    assert!(notifier.sent.lock().unwrap().is_empty());

    grants.allow_reminders_write = true;
    service.set_client_grants_ui(&grants).unwrap();
    let IpcPayload::RunResult { outcome, .. } = run(&service).await.unwrap() else {
        panic!("missing plugin execution result")
    };
    assert_eq!(outcome, ExecutionOutcome::Succeeded);
    assert_eq!(notifier.sent.lock().unwrap().len(), 1);
    let entries = service.recent_audit_entries_ui().unwrap();
    assert!(entries[0].contains("notification_result  Submitted"));
    assert!(entries[1].contains("send_notification"));
    let actor_and_id = entries[0].lines().nth(1).unwrap();
    assert!(actor_and_id.starts_with("client  "));
    assert_eq!(entries[1].lines().nth(1), Some(actor_and_id));
    assert!(!entries.join("").contains("Private"));
}

#[tokio::test]
async fn revocation_while_checking_os_permission_prevents_submission() {
    let (service, _, notifier) = make_service(false);
    install(&service);
    let storage = service.storage.clone();
    *notifier.on_permission_check.lock().unwrap() = Some(Box::new(move || {
        let mut grants = storage.get_or_create_client_grants("client").unwrap();
        grants.allow_reminders_write = false;
        storage.save_client_grants(&grants).unwrap();
    }));
    let IpcPayload::RunResult { outcome, .. } = run(&service).await.unwrap() else {
        panic!("missing plugin execution result")
    };
    assert_eq!(outcome, ExecutionOutcome::Failed);
    assert!(notifier.sent.lock().unwrap().is_empty());
}
