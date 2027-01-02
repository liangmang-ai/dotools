use super::*;
use dotools_plugin::MutationContext;
use dotools_protocol::ExecutionOutcome;

fn install(service: &AppService) {
    let manifest = serde_json::json!({
        "schema_version":1,"api_version":1,"id":"notice","name":"Notice",
        "version":"1","kind":"shortcut","runtime":"declarative",
        "triggers":[{"type":"keyword","keywords":["notice"]}],
        "permissions":[{"kind":"notify"}],
        "action":{"type":"notify","title":"Private title","body":"Private body"}
    });
    let payload = service
        .plugins
        .create_plugin(MutationContext::new("client"), &manifest.to_string(), false)
        .unwrap();
    if let IpcPayload::ApprovalPending { approval, .. } = payload {
        service
            .decide_approval_ui(&approval.operation_id, true)
            .unwrap();
    }
}

fn meta() -> RequestMeta {
    RequestMeta {
        request_id: Uuid::new_v4().to_string(),
        idempotency_key: None,
        timeout_ms: None,
    }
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
