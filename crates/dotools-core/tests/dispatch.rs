//! End-to-end checks through the public host and manifest APIs.
use dotools_core::{AppService, ClientGrantField};
use dotools_protocol::{
    ErrorCode, IpcCommand, IpcPayload, PluginManifest, RequestMeta, ScheduleSpec, validate_manifest,
};

#[tokio::test]
async fn write_guard_and_per_client_read_limits_survive_domain_dispatch() {
    let profile = tempfile::tempdir().unwrap();
    let service = AppService::open_default(profile.path(), false).unwrap();
    service.set_mcp_read_only_ui(true).unwrap();
    let dispatch = |client: &'static str, command: IpcCommand| {
        let service = service.clone();
        async move {
            service
                .dispatch_ipc_command(
                    client,
                    &RequestMeta {
                        request_id: uuid::Uuid::new_v4().to_string(),
                        idempotency_key: None,
                        timeout_ms: None,
                    },
                    command,
                )
                .await
        }
    };
    for write in [
        IpcCommand::CreatePlugin {
            manifest_json: "{}".into(),
            as_draft: false,
        },
        IpcCommand::CancelOperation {
            operation_id: "absent".into(),
        },
        IpcCommand::CreateReminder {
            title: "held".into(),
            body: None,
            schedule: ScheduleSpec::RelativeSeconds { delay_seconds: 600 },
            on_click_url: None,
        },
    ] {
        assert_eq!(
            dispatch("example-a", write).await.unwrap_err().code,
            ErrorCode::PermissionDenied
        );
    }
    assert!(service.list_shortcuts_ui(false).unwrap().is_empty());
    service
        .update_client_grant_field_ui("example-a", ClientGrantField::HistoryRead, true)
        .unwrap();
    assert!(matches!(
        dispatch(
            "example-a",
            IpcCommand::ListRecentHistory { limit: Some(1) }
        )
        .await
        .unwrap(),
        IpcPayload::History { .. }
    ));
    assert_eq!(
        dispatch(
            "example-b",
            IpcCommand::ListRecentHistory { limit: Some(1) }
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        dispatch("example-a", IpcCommand::ClipboardRead { limit: Some(1) })
            .await
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );
}

#[test]
fn business_validation_reports_issues_from_all_sections_in_order() {
    let manifest: PluginManifest = serde_json::from_str(
        r#"{
        "schema_version":1,"api_version":1,"id":"../unsafe","name":" ",
        "version":"1","runtime":"stdio",
        "triggers":[{"type":"keyword","keywords":[]}],
        "workflow":{"steps":[]}
    }"#,
    )
    .unwrap();
    let errors = validate_manifest(&manifest).unwrap_err().issues;
    let codes = errors
        .iter()
        .map(|issue| issue.code.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        codes,
        [
            "unsafe_plugin_id",
            "unsafe_display_name",
            "missing_entry",
            "empty_keywords",
            "empty_workflow",
            "missing_local_program_permission"
        ]
    );
}
