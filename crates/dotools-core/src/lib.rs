pub mod builtins;
pub mod ipc;
pub mod reminders;
pub mod service;

pub use builtins::{eval_arithmetic, evaluate_instant_builtins};
pub use reminders::{ReminderService, compute_next_fire_time};
pub use service::{AppService, HOST_VERSION};

pub const CRATE_NAME: &str = "dotools-core";

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use dotools_platform::{
        ClipboardBackend, ForegroundWindowIdentity, NoopPlatformSearch, NotificationBackend,
        NotificationReceipt, PasteOutcome, PlatformActions,
    };
    use dotools_protocol::{
        DomainResult, ErrorCode, IpcCommand, IpcPayload, NotificationPermissionStatus,
        OccurrenceStatus, RequestMeta, ScheduleSpec,
    };
    use dotools_storage::Storage;
    use std::sync::{Arc, Mutex};
    use uuid::Uuid;

    #[derive(Default)]
    struct TestActions {
        opened_urls: Mutex<Vec<String>>,
    }

    impl PlatformActions for TestActions {
        fn open_url(&self, url: &str) -> DomainResult<()> {
            self.opened_urls.lock().unwrap().push(url.to_string());
            Ok(())
        }
        fn open_path(&self, _path: &str) -> DomainResult<()> {
            Ok(())
        }
        fn launch_app(&self, _app_id: &str, _args: &[String]) -> DomainResult<()> {
            Ok(())
        }
        fn is_window_running(&self, _app_or_title: &str) -> DomainResult<bool> {
            Ok(true)
        }
    }

    #[derive(Default)]
    struct TestNotifier {
        sent: Mutex<Vec<(String, String)>>,
    }

    #[async_trait]
    impl NotificationBackend for TestNotifier {
        async fn permission_status(&self) -> NotificationPermissionStatus {
            NotificationPermissionStatus::Granted
        }
        async fn send_now(
            &self,
            title: &str,
            body: &str,
            _url: Option<&str>,
        ) -> DomainResult<NotificationReceipt> {
            self.sent
                .lock()
                .unwrap()
                .push((title.to_string(), body.to_string()));
            Ok(NotificationReceipt {
                status: OccurrenceStatus::Submitted,
                permission_status: NotificationPermissionStatus::Granted,
                os_notification_id: Some("os-1".into()),
                detail: None,
            })
        }
    }

    #[derive(Default)]
    struct TestClipboard {
        value: Mutex<Option<String>>,
    }

    impl ClipboardBackend for TestClipboard {
        fn read_text(&self) -> DomainResult<Option<String>> {
            Ok(self.value.lock().unwrap().clone())
        }
        fn write_text(&self, text: &str) -> DomainResult<()> {
            *self.value.lock().unwrap() = Some(text.to_string());
            Ok(())
        }
        fn has_sensitive_exclusion_marker(&self) -> bool {
            false
        }
        fn capture_foreground_window(&self) -> Option<ForegroundWindowIdentity> {
            None
        }
        fn verify_and_paste(
            &self,
            text: &str,
            _expected: Option<&ForegroundWindowIdentity>,
        ) -> DomainResult<PasteOutcome> {
            self.write_text(text)?;
            Ok(PasteOutcome::CopiedOnlyTargetChangedOrUnavailable)
        }
    }

    fn make_service(safe_mode: bool) -> (Arc<AppService>, Arc<TestActions>, Arc<TestNotifier>) {
        let dir = std::env::temp_dir().join(format!("dotools-core-test-{}", Uuid::new_v4()));
        let storage = Storage::open(dir).unwrap();
        let actions = Arc::new(TestActions::default());
        let notifier = Arc::new(TestNotifier::default());
        let clipboard = Arc::new(TestClipboard::default());
        let svc = AppService::with_backends(
            storage,
            safe_mode,
            actions.clone(),
            Arc::new(NoopPlatformSearch),
            notifier.clone(),
            clipboard,
        )
        .unwrap();
        (svc, actions, notifier)
    }

    #[tokio::test]
    async fn end_to_end_xiaoji_creation_search_execution_and_privacy_gates() {
        let (svc, actions, _notifier) = make_service(false);

        let xiaoji_json = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "xiaoji-game",
          "name": "小鸡网页游戏",
          "version": "1.0.0",
          "kind": "shortcut",
          "runtime": "declarative",
          "triggers": [{ "type": "keyword", "keywords": ["小鸡", "xj"] }],
          "permissions": [{ "kind": "open_url", "schemes": ["https"] }],
          "action": { "type": "open_url", "url": "https://example.com/xiaoji" }
        }"#;

        let meta = RequestMeta {
            request_id: "r1".into(),
            idempotency_key: Some("create-xj-1".into()),
            timeout_ms: None,
        };
        let payload = svc
            .dispatch_ipc_command(
                "client-codex",
                &meta,
                IpcCommand::CreatePlugin {
                    manifest_json: xiaoji_json.into(),
                    as_draft: false,
                },
            )
            .await
            .unwrap();
        assert!(matches!(payload, IpcPayload::PluginMutated { .. }));

        // Local search by pinyin initial `xj` finds the shortcut immediately after hot reload
        let hits = svc.search_local("xj", 10).unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].title, "小鸡网页游戏");

        // Activating the item launches the URL and records recent history
        let res = svc.activate_ui_item(&hits[0], "", false).await.unwrap();
        assert_eq!(res.outcome, dotools_protocol::ExecutionOutcome::Succeeded);
        assert_eq!(
            actions.opened_urls.lock().unwrap().as_slice(),
            ["https://example.com/xiaoji"]
        );
        assert_eq!(svc.list_recent_history_ui(10).unwrap().len(), 1);

        // Conservative MCP privacy gate blocks reading history & clipboard by default
        let err = svc
            .dispatch_ipc_command(
                "client-codex",
                &RequestMeta {
                    request_id: "r2".into(),
                    idempotency_key: None,
                    timeout_ms: None,
                },
                IpcCommand::ListRecentHistory { limit: Some(10) },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::PermissionDenied);

        let err_empty_search = svc
            .dispatch_ipc_command(
                "client-codex",
                &RequestMeta {
                    request_id: "r3".into(),
                    idempotency_key: None,
                    timeout_ms: None,
                },
                IpcCommand::SearchItems {
                    query: "".into(),
                    limit: Some(10),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err_empty_search.code, ErrorCode::PermissionDenied);
    }

    #[tokio::test]
    async fn reminder_creation_idempotency_body_privacy_and_due_delivery() {
        let (svc, _actions, notifier) = make_service(false);
        let meta = RequestMeta {
            request_id: "rem-req-1".into(),
            idempotency_key: Some("idem-rem-1".into()),
            timeout_ms: None,
        };
        let p1 = svc
            .dispatch_ipc_command(
                "client-a",
                &meta,
                IpcCommand::CreateReminder {
                    title: "关火".into(),
                    body: Some("厨房燃气灶".into()),
                    schedule: ScheduleSpec::RelativeSeconds { delay_seconds: 1 },
                    on_click_url: None,
                },
            )
            .await
            .unwrap();
        let id1 = match p1 {
            IpcPayload::ReminderMutated { reminder, .. } => reminder.id,
            _ => panic!("expected ReminderMutated"),
        };

        // Replay with identical idempotency_key returns same reminder without duplicate
        let p2 = svc
            .dispatch_ipc_command(
                "client-a",
                &meta,
                IpcCommand::CreateReminder {
                    title: "关火".into(),
                    body: Some("厨房燃气灶".into()),
                    schedule: ScheduleSpec::RelativeSeconds { delay_seconds: 1 },
                    on_click_url: None,
                },
            )
            .await
            .unwrap();
        let id2 = match p2 {
            IpcPayload::ReminderMutated { reminder, .. } => reminder.id,
            _ => panic!("expected ReminderMutated"),
        };
        assert_eq!(id1, id2);

        // Different payload with same idempotency_key must fail with IdempotencyConflict
        let err = svc
            .dispatch_ipc_command(
                "client-a",
                &meta,
                IpcCommand::CreateReminder {
                    title: "完全不同的提醒".into(),
                    body: None,
                    schedule: ScheduleSpec::RelativeSeconds { delay_seconds: 60 },
                    on_click_url: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::IdempotencyConflict);

        // Conservative client privacy strips reminder body by default
        let list_payload = svc
            .dispatch_ipc_command(
                "client-a",
                &RequestMeta {
                    request_id: "rem-list".into(),
                    idempotency_key: None,
                    timeout_ms: None,
                },
                IpcCommand::ListReminders {
                    include_inactive: false,
                },
            )
            .await
            .unwrap();
        match list_payload {
            IpcPayload::Reminders { reminders, .. } => {
                assert_eq!(reminders.len(), 1);
                assert!(reminders[0].body.is_none());
            }
            _ => panic!("expected Reminders"),
        }

        // Reconciling due reminders delivers notification
        let delivered = svc
            .reminders
            .reconcile_due(chrono::Utc::now() + chrono::Duration::seconds(5))
            .await
            .unwrap();
        assert_eq!(delivered, 1);
        assert_eq!(notifier.sent.lock().unwrap().len(), 1);
        assert_eq!(notifier.sent.lock().unwrap()[0].0, "关火");
    }

    #[test]
    fn instant_calculator_and_timestamp_builtins_work() {
        assert_eq!(eval_arithmetic("1 + 2 * (3 + 4)"), Some(15.0));
        let hits = evaluate_instant_builtins("= 100 / 4 + 5");
        assert_eq!(hits[0].title, "30");
        let uuid_hits = evaluate_instant_builtins("uuid");
        assert_eq!(uuid_hits[0].title.len(), 36);
    }
}
