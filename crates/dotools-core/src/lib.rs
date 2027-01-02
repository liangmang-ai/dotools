//! The DoTools host coordinates local user actions and authenticated IPC requests.
#![warn(missing_docs)]

/// Instant launcher results, arithmetic evaluation and developer utilities.
pub mod builtins;
pub mod ipc;
/// Schedule validation, reminder edits and recovery of due notifications.
pub mod reminders;
/// Host operations shared by the launcher and local IPC server.
pub mod service;

pub use builtins::{eval_arithmetic, evaluate_instant_builtins};
pub use dotools_platform::{
    McpClientInstallState, McpClientStatus, McpClientTarget, McpConfigPreflight, McpInstallOutcome,
    McpRemovalOptions,
    mcp_setup::{MCP_MOVE_TO_APPLICATIONS, identity::check as check_mcp_identity_ui},
};
pub use dotools_plugin::ShortcutChange;
pub use dotools_storage::{ClipboardPreview, ClipboardWindow, McpClientAccess};
pub use reminders::{ReminderService, compute_next_fire_time};
pub use service::{AppService, ClientGrantField, FileAction, HOST_VERSION, McpWriteGuardStatus};

/// Stable package identifier used by consumers of the core library.
pub const CRATE_NAME: &str = "dotools-core";

#[cfg(test)]
mod tests {
    mod app_launch;
    mod clipboard;
    mod direct_input;
    mod plugin_notifications;
    mod storage_recovery;
    mod url_safety;

    use super::*;
    use async_trait::async_trait;
    use dotools_platform::{
        ClipboardBackend, ForegroundWindowIdentity, NotificationBackend, NotificationReceipt,
        PasteOutcome, PlatformActions,
    };
    use dotools_protocol::{
        DomainResult, ErrorCode, IpcCommand, IpcPayload, NotificationPermissionStatus,
        OccurrenceStatus, RequestMeta, ScheduleSpec,
    };
    use dotools_storage::Storage;
    use std::sync::{Arc, Mutex};
    use uuid::Uuid;

    #[derive(Default)]
    pub(super) struct TestActions {
        missing_file: std::sync::atomic::AtomicBool,
        opened_urls: Mutex<Vec<String>>,
        launched: Mutex<Vec<String>>,
        running: std::sync::atomic::AtomicBool,
        controls: Mutex<Vec<(String, String)>>,
    }

    impl PlatformActions for TestActions {
        fn open_url(&self, url: &str) -> DomainResult<()> {
            self.opened_urls.lock().unwrap().push(url.to_string());
            Ok(())
        }
        fn open_path(&self, _path: &str) -> DomainResult<()> {
            if self.missing_file.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(dotools_protocol::DomainError::new(
                    ErrorCode::NotFound,
                    "missing file",
                ));
            }
            Ok(())
        }
        fn launch_app(&self, app_id: &str, _args: &[String]) -> DomainResult<()> {
            self.launched.lock().unwrap().push(app_id.into());
            Ok(())
        }
        fn is_window_running(&self, _app_or_title: &str) -> DomainResult<bool> {
            Ok(self.running.load(std::sync::atomic::Ordering::Relaxed))
        }
        fn running_app_control(
            self: Arc<Self>,
        ) -> Option<Arc<dyn dotools_platform::RunningAppControl>> {
            Some(self)
        }
    }

    impl dotools_platform::RunningAppControl for TestActions {
        fn focus(&self, path: &str) -> DomainResult<()> {
            self.controls
                .lock()
                .unwrap()
                .push(("focus".into(), path.into()));
            Ok(())
        }
        fn launch_new(&self, path: &str, _: &[String]) -> DomainResult<()> {
            self.controls
                .lock()
                .unwrap()
                .push(("new".into(), path.into()));
            Ok(())
        }
    }

    #[derive(Default)]
    pub(super) struct TestNotifier {
        permission: Mutex<Option<NotificationPermissionStatus>>,
        pub(super) on_permission_check: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        next_receipt: Mutex<Option<DomainResult<NotificationReceipt>>>,
        sent: Mutex<Vec<(String, String)>>,
    }

    #[async_trait]
    impl NotificationBackend for TestNotifier {
        async fn permission_status(&self) -> NotificationPermissionStatus {
            let check = self.on_permission_check.lock().unwrap().take();
            if let Some(check) = check {
                check();
            }
            self.permission
                .lock()
                .unwrap()
                .unwrap_or(NotificationPermissionStatus::NotDetermined)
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
            if let Some(result) = self.next_receipt.lock().unwrap().take() {
                return result;
            }
            Ok(NotificationReceipt {
                status: OccurrenceStatus::Submitted,
                permission_status: self.permission_status().await,
                os_notification_id: None,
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

    pub(super) fn make_service(
        safe_mode: bool,
    ) -> (Arc<AppService>, Arc<TestActions>, Arc<TestNotifier>) {
        let dir = std::env::temp_dir().join(format!("dotools-core-test-{}", Uuid::new_v4()));
        let storage = Storage::open(dir).unwrap();
        let actions = Arc::new(TestActions::default());
        let notifier = Arc::new(TestNotifier::default());
        let clipboard = Arc::new(TestClipboard::default());
        let svc = AppService::with_backends(
            storage,
            safe_mode,
            actions.clone(),
            notifier.clone(),
            clipboard,
        )
        .unwrap();
        (svc, actions, notifier)
    }

    #[tokio::test]
    async fn notification_test_double_preserves_unknown_permission_and_submission_failure() {
        let (service, _, notifier) = make_service(false);
        let command = || IpcCommand::SendNotification {
            title: "Example".into(),
            body: "Test only".into(),
            on_click_url: None,
        };
        let meta = RequestMeta {
            request_id: "notice".into(),
            idempotency_key: None,
            timeout_ms: None,
        };
        assert_eq!(
            notifier.permission_status().await,
            NotificationPermissionStatus::NotDetermined
        );
        let result = service
            .dispatch_ipc_command("client", &meta, command())
            .await
            .unwrap();
        assert_eq!(
            result,
            IpcPayload::NotificationSent {
                status: OccurrenceStatus::Submitted,
                permission_status: NotificationPermissionStatus::NotDetermined,
            }
        );
        *notifier.permission.lock().unwrap() = Some(NotificationPermissionStatus::Denied);
        let mut grants = service
            .storage
            .get_or_create_client_grants("client")
            .unwrap();
        grants.allow_clipboard_write = true;
        service.set_client_grants_ui(&grants).unwrap();
        service
            .dispatch_ipc_command(
                "client",
                &meta,
                IpcCommand::ClipboardWrite {
                    text: "private copy".into(),
                },
            )
            .await
            .unwrap();
        let entries = service.recent_audit_entries_ui().unwrap().join("\n");
        for event in [
            "notification_result  Submitted",
            "clipboard_write_result  ok",
            "set_client_grants",
            "client",
        ] {
            assert!(entries.contains(event), "{entries}");
        }
        for private in ["Example", "Test only", "private copy"] {
            assert!(!entries.contains(private));
        }
        let IpcPayload::Diagnostics { report } = service
            .dispatch_ipc_command("client", &meta, IpcCommand::GetDiagnostics)
            .await
            .unwrap()
        else {
            panic!("expected diagnostics")
        };
        assert_eq!(
            report.notification_permission,
            NotificationPermissionStatus::Denied
        );
        *notifier.next_receipt.lock().unwrap() = Some(Ok(NotificationReceipt {
            status: OccurrenceStatus::Failed,
            permission_status: NotificationPermissionStatus::Denied,
            os_notification_id: None,
            detail: Some("access denied".into()),
        }));
        let result = service
            .dispatch_ipc_command("client", &meta, command())
            .await
            .unwrap();
        assert_eq!(
            result,
            IpcPayload::NotificationSent {
                status: OccurrenceStatus::Failed,
                permission_status: NotificationPermissionStatus::Denied,
            }
        );
        *notifier.next_receipt.lock().unwrap() = Some(Err(dotools_protocol::DomainError::new(
            ErrorCode::Internal,
            "notification backend unavailable",
        )));
        assert_eq!(
            service
                .dispatch_ipc_command("client", &meta, command())
                .await
                .unwrap_err()
                .code,
            ErrorCode::Internal
        );
    }

    #[test]
    fn concurrent_ui_shortcuts_and_direct_edit_claim_keyword_once() {
        use dotools_plugin::MutationContext;
        use std::sync::Barrier;

        let (svc, _, _) = make_service(false);
        let root = svc.storage.paths().root.clone();
        let shortcut = |id: &str, keyword: &str| {
            serde_json::json!({
                "schema_version": 1, "api_version": 1, "version": "1.0.0",
                "id": id, "name": id, "kind": "shortcut", "runtime": "declarative",
                "triggers": [{"type":"keyword", "keywords":[keyword]}],
                "permissions": [{"kind":"open_url", "schemes":["https"]}],
                "action": {"type":"open_url", "url":"https://example.com"}
            })
            .to_string()
        };
        svc.create_local_shortcut_ui(&shortcut("existing", "before"))
            .unwrap();
        // Different IDs bypass the storage revision guard. Only the manager's
        // writer can serialize the keyword check with the subsequent activation.
        let start = Barrier::new(5);
        let results = std::thread::scope(|scope| {
            let mut writes = Vec::new();
            for i in 0..4 {
                let json = shortcut(&format!("shortcut-{i}"), "SHARED");
                let start = &start;
                let svc = &svc;
                writes.push(scope.spawn(move || {
                    start.wait();
                    svc.create_local_shortcut_ui(&json).map(|_| ())
                }));
            }
            writes.push(scope.spawn(|| {
                start.wait();
                svc.plugins
                    .update_plugin(
                        MutationContext::new("test-client"),
                        "existing",
                        &shortcut("existing", "shared"),
                        1,
                        None,
                    )
                    .map(|_| ())
            }));
            writes
                .into_iter()
                .map(|w| w.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(
            results.iter().filter(|r| r.is_ok()).count(),
            1,
            "{results:?}"
        );
        for error in results.into_iter().filter_map(Result::err) {
            assert!(matches!(
                error.code,
                ErrorCode::PermissionDenied | ErrorCode::KeywordConflict
            ));
        }
        let records = svc.plugins.list_plugins(None, None, None).unwrap();
        let owners = records
            .iter()
            .filter(|record| {
                let manifest = svc.plugins.current_manifest(record).unwrap();
                manifest.triggers.iter().any(|trigger| {
                    matches!(trigger, dotools_protocol::TriggerSpec::Keyword { keywords }
                        if keywords.iter().any(|key| key.eq_ignore_ascii_case("shared")))
                })
            })
            .count();
        assert_eq!(owners, 1);
        drop(svc);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn end_to_end_shortcut_creation_search_execution_and_privacy_gates() {
        let (svc, actions, _notifier) = make_service(false);

        let repo_shortcut_json = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "dotools-repo",
          "name": "项目开源仓库",
          "version": "1.0.0",
          "kind": "shortcut",
          "runtime": "declarative",
          "triggers": [{ "type": "keyword", "keywords": ["项目", "dt"] }],
          "permissions": [{ "kind": "open_url", "schemes": ["https"] }],
          "action": { "type": "open_url", "url": "https://github.com/liangmang-ai/dotools" }
        }"#;

        let meta = RequestMeta {
            request_id: "r1".into(),
            idempotency_key: Some("create-dt-1".into()),
            timeout_ms: None,
        };
        let payload = svc
            .dispatch_ipc_command(
                "client-codex",
                &meta,
                IpcCommand::CreatePlugin {
                    manifest_json: repo_shortcut_json.into(),
                    as_draft: false,
                },
            )
            .await
            .unwrap();
        assert!(matches!(payload, IpcPayload::PluginMutated { .. }));

        // Local search by keyword `dt` and Chinese pinyin initial `xm` both find the shortcut
        let hits = svc.search_local("dt", 10).unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].title, "项目开源仓库");
        let pinyin_hits = svc.search_local("xm", 10).unwrap();
        assert_eq!(pinyin_hits[0].title, "项目开源仓库");

        // Activating the item launches the URL and records recent history
        let res = svc.activate_ui_item(&hits[0], "", false).await.unwrap();
        assert_eq!(res.outcome, dotools_protocol::ExecutionOutcome::Succeeded);
        assert_eq!(
            actions.opened_urls.lock().unwrap().as_slice(),
            ["https://github.com/liangmang-ai/dotools"]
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
    async fn reminder_pages_filter_before_offset_and_scope_occurrences() {
        let (svc, _, _) = make_service(false);
        for client in ["owner", "other", "owner", "other"] {
            svc.reminders
                .create_reminder(
                    Some(client.into()),
                    "tea".into(),
                    None,
                    ScheduleSpec::RelativeSeconds { delay_seconds: 60 },
                    None,
                )
                .await
                .unwrap();
        }
        let mut ids = std::collections::HashSet::new();
        for offset in 0..2 {
            let payload = svc
                .dispatch_ipc_command(
                    "owner",
                    &RequestMeta {
                        request_id: "list".into(),
                        idempotency_key: None,
                        timeout_ms: None,
                    },
                    IpcCommand::ListReminders {
                        include_inactive: false,
                        limit: Some(1),
                        offset,
                    },
                )
                .await
                .unwrap();
            let IpcPayload::Reminders {
                reminders,
                occurrences,
                next_offset,
                ..
            } = payload
            else {
                panic!()
            };
            assert_eq!(next_offset, (offset == 0).then_some(1));
            assert_eq!(reminders.len(), 1);
            assert_eq!(occurrences.len(), 1);
            assert_eq!(reminders[0].id, occurrences[0].reminder_id);
            assert_eq!(reminders[0].created_by_client.as_deref(), Some("owner"));
            assert!(ids.insert(reminders[0].id.clone()));
        }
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
                    limit: None,
                    offset: 0,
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
    fn ambiguous_subtraction_follows_file_matches_and_stays_available() {
        use dotools_protocol::{ItemId, ItemKind, ItemTarget};
        let (svc, _, _) = make_service(false);
        let query = "1500-12000";
        let math = svc.search_local(query, 1).unwrap();
        assert_eq!(math[0].title, "-10500");
        svc.storage
            .record_history_launch(
                &ItemId::new("file:report"),
                ItemKind::File,
                "1500-12000.txt",
                None,
                &ItemTarget::File {
                    path: "1500-12000.txt".into(),
                },
            )
            .unwrap();
        svc.refresh_index_from_storage().unwrap();
        assert_eq!(svc.search_local(query, 1).unwrap()[0].kind, ItemKind::File);
        let hits = svc.search_local(query, 2).unwrap();
        assert_eq!(hits[0].kind, ItemKind::File);
        assert_eq!(hits[1].kind, ItemKind::Calculator);
        assert_eq!(
            svc.search_local("=1500-12000", 1).unwrap()[0].kind,
            ItemKind::Calculator
        );
    }

    #[test]
    fn compact_subtractions_are_fallbacks_behind_files_but_full_dates_and_phones_are_not() {
        use dotools_protocol::ItemKind;
        let (service, _, _) = make_service(false);
        let docs = service.storage.paths().root.join("ranges");
        std::fs::create_dir(&docs).unwrap();
        let examples = [
            ("500-1000", "-500"),
            ("800-1200", "-400"),
            ("100-2000", "-1900"),
            ("2024-10", "2014"),
            ("2000-12", "1988"),
            ("555-1234", "-679"),
            ("2024-01", "2023"),
        ];
        for (query, expected) in examples {
            let rows = service.search_local(query, 1).unwrap();
            assert_eq!(
                rows.first().map(|r| r.title.as_str()),
                Some(expected),
                "{query}"
            );
            std::fs::write(docs.join(format!("{query}.txt")), []).unwrap();
        }
        service.scan_user_directory(&docs).unwrap();
        for (query, expected) in examples {
            assert_eq!(
                service.search_local(query, 1).unwrap()[0].kind,
                ItemKind::File
            );
            let rows = service.search_local(query, 8).unwrap();
            assert_eq!(rows[0].kind, ItemKind::File, "{query}");
            let last = rows.last().unwrap();
            assert_eq!(last.kind, ItemKind::Calculator);
            assert_eq!(last.title, expected);
            assert_eq!(
                service.search_local(&format!("={query}"), 1).unwrap()[0].kind,
                ItemKind::Calculator
            );
        }
        for query in [
            "2024-10-01",
            "01/15/2024",
            "2024/10",
            "+555-1234",
            "010-12345678",
            "138-1234-5678",
            "555-123-4567",
        ] {
            assert!(
                service
                    .search_local(query, 8)
                    .unwrap()
                    .iter()
                    .all(|r| r.kind != ItemKind::Calculator),
                "{query}"
            );
        }
    }

    #[test]
    fn instant_calculator_and_timestamp_builtins_work() {
        assert_eq!(eval_arithmetic("1 + 2 * (3 + 4)"), Some(15.0));
        // Deep recursion must fail cleanly without stack overflow
        let deep = format!("{}1{}", "(".repeat(80), ")".repeat(80));
        assert_eq!(eval_arithmetic(&deep), None);
        let hits = evaluate_instant_builtins("= 100 / 4 + 5");
        assert_eq!(hits[0].title, "30");
        let uuid_hits = evaluate_instant_builtins("uuid");
        assert_eq!(uuid_hits[0].title.len(), 36);
    }

    #[tokio::test]
    async fn security_and_consistency_regression_suite() {
        use chrono::TimeZone;
        use dotools_protocol::{ReminderDefinitionStatus, ScheduleSpec};

        let dir = std::env::temp_dir().join(format!("dotools-host-regression-{}", Uuid::new_v4()));
        let actions = Arc::new(TestActions::default());
        let notifier = Arc::new(TestNotifier::default());
        let svc = AppService::with_backends(
            Storage::open(&dir).unwrap(),
            false,
            actions,
            notifier.clone(),
            Arc::new(TestClipboard::default()),
        )
        .unwrap();

        // Daily schedule respects arbitrary `now` in 2099 and full IANA TZDB (incl. DST)
        let future_now = chrono::Utc.with_ymd_and_hms(2099, 6, 15, 1, 0, 0).unwrap();
        let next = crate::reminders::compute_next_fire_time(
            &ScheduleSpec::Daily {
                hour: 10,
                minute: 30,
                timezone: "Asia/Shanghai".into(),
                follow_current_timezone: false,
            },
            future_now,
        )
        .unwrap();
        assert_eq!(
            next,
            chrono::Utc.with_ymd_and_hms(2099, 6, 15, 2, 30, 0).unwrap()
        );
        // America/Los_Angeles summer (PDT = UTC-7) vs winter (PST = UTC-8)
        let la_summer = crate::reminders::compute_next_fire_time(
            &ScheduleSpec::Daily {
                hour: 9,
                minute: 0,
                timezone: "America/Los_Angeles".into(),
                follow_current_timezone: false,
            },
            chrono::Utc.with_ymd_and_hms(2027, 7, 1, 15, 0, 0).unwrap(),
        )
        .unwrap();
        assert_eq!(
            la_summer,
            chrono::Utc.with_ymd_and_hms(2027, 7, 1, 16, 0, 0).unwrap()
        );
        let la_winter = crate::reminders::compute_next_fire_time(
            &ScheduleSpec::Daily {
                hour: 9,
                minute: 0,
                timezone: "America/Los_Angeles".into(),
                follow_current_timezone: false,
            },
            chrono::Utc.with_ymd_and_hms(2027, 1, 15, 15, 0, 0).unwrap(),
        )
        .unwrap();
        assert_eq!(
            la_winter,
            chrono::Utc.with_ymd_and_hms(2027, 1, 15, 17, 0, 0).unwrap()
        );

        // Ownership check + concurrent reconcile delivers only once + completes one-shot
        let mut grants_a = svc.storage.get_or_create_client_grants("client-a").unwrap();
        grants_a.allow_reminders_write = true;
        grants_a.allow_reminders_summary_read = true;
        svc.storage.save_client_grants(&grants_a).unwrap();

        let mut grants_b = svc.storage.get_or_create_client_grants("client-b").unwrap();
        grants_b.allow_reminders_write = true;
        svc.storage.save_client_grants(&grants_b).unwrap();

        let created = svc
            .dispatch_ipc_command(
                "client-a",
                &RequestMeta {
                    request_id: "r1".into(),
                    idempotency_key: Some("k-once".into()),
                    timeout_ms: None,
                },
                IpcCommand::CreateReminder {
                    title: "吃药".into(),
                    body: Some("绝密正文".into()),
                    schedule: ScheduleSpec::RelativeSeconds { delay_seconds: 1 },
                    on_click_url: None,
                },
            )
            .await
            .unwrap();
        let rid = match created {
            IpcPayload::ReminderMutated { reminder, .. } => {
                assert!(
                    reminder.body.is_none(),
                    "body must be stripped without read grant"
                );
                reminder.id
            }
            _ => panic!("expected ReminderMutated"),
        };

        // Client B cannot modify Client A's reminder
        let err = svc
            .dispatch_ipc_command(
                "client-b",
                &RequestMeta {
                    request_id: "r2".into(),
                    idempotency_key: None,
                    timeout_ms: None,
                },
                IpcCommand::UpdateReminder {
                    reminder_id: rid.clone(),
                    expected_revision: 1,
                    title: Some("劫持".into()),
                    body: None,
                    schedule: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::PermissionDenied);

        // Concurrent reconcilers must deliver only once
        let fire_now = chrono::Utc::now() + chrono::Duration::seconds(5);
        let (c1, c2) = tokio::join!(
            svc.reminders.reconcile_due(fire_now),
            svc.reminders.reconcile_due(fire_now)
        );
        assert_eq!(c1.unwrap() + c2.unwrap(), 1);
        assert_eq!(notifier.sent.lock().unwrap().len(), 1);
        let def = svc.storage.get_reminder(&rid).unwrap().unwrap();
        assert_eq!(def.status, ReminderDefinitionStatus::Completed);

        // Deleting a plugin clears its search index entries completely
        let manifest = r#"{
            "schema_version": 1,
            "api_version": 1,
            "id": "temp-game",
            "name": "临时小游戏",
            "version": "1.0.0",
            "kind": "shortcut",
            "runtime": "declarative",
            "triggers": [{"type": "keyword", "keywords": ["lsyx"]}],
            "permissions": [{"kind": "open_url", "schemes": ["https"]}],
            "action": {"type": "open_url", "url": "https://example.com"}
        }"#;
        svc.dispatch_ipc_command(
            "client-a",
            &RequestMeta {
                request_id: "p1".into(),
                idempotency_key: None,
                timeout_ms: None,
            },
            IpcCommand::CreatePlugin {
                manifest_json: manifest.into(),
                as_draft: false,
            },
        )
        .await
        .unwrap();
        assert!(
            svc.search_local("lsyx", 5)
                .unwrap()
                .iter()
                .any(|i| i.title == "临时小游戏")
        );

        // Deleting a recently launched plugin must also remove it from search results.
        let plugin_item = svc.search_local("lsyx", 5).unwrap().remove(0);
        svc.storage
            .record_history_launch(
                &plugin_item.id,
                plugin_item.kind,
                &plugin_item.title,
                plugin_item.subtitle.as_deref(),
                &plugin_item.target,
            )
            .unwrap();
        svc.refresh_index_from_storage().unwrap();

        // Without history access only registered catalog entries are visible.
        let unauth_items = svc.search_local_with_history("lsyx", 5, false).unwrap();
        assert_eq!(unauth_items.len(), 1);
        assert_eq!(unauth_items[0].id, plugin_item.id);

        // A direct status change must invalidate stale catalog and recent targets.
        let deleted = svc
            .dispatch_ipc_command(
                "client-a",
                &RequestMeta {
                    request_id: "p2".into(),
                    idempotency_key: None,
                    timeout_ms: None,
                },
                IpcCommand::DeletePlugin {
                    plugin_id: "temp-game".into(),
                    expected_revision: 1,
                },
            )
            .await
            .unwrap();
        assert!(
            matches!(deleted, IpcPayload::PluginMutated {record,..} if record.status == dotools_protocol::PluginStatus::Deleted)
        );
        assert!(
            svc.search_local("lsyx", 5)
                .unwrap()
                .iter()
                .all(|i| i.title != "临时小游戏"),
            "deleted plugin must not remain in search index"
        );

        // Verify native host UI QuickShortcutForm creation works end-to-end without MCP host_ui rejection
        let ui_sc_manifest = r#"{
            "schema_version": 1,
            "api_version": 1,
            "id": "ui-shortcut-demo",
            "name": "本地快捷指令",
            "version": "1.0.0",
            "kind": "shortcut",
            "runtime": "declarative",
            "triggers": [{"type": "keyword", "keywords": ["bdkj"]}],
            "permissions": [{"kind": "open_url", "schemes": ["https"]}],
            "action": {"type": "open_url", "url": "https://example.com"}
        }"#;
        let ui_rec = svc.create_local_shortcut_ui(ui_sc_manifest).unwrap();
        assert_eq!(ui_rec.origin, dotools_protocol::PluginOrigin::UserManual);
        assert!(
            svc.search_local("bdkj", 5)
                .unwrap()
                .iter()
                .any(|i| i.title == "本地快捷指令")
        );
        // Duplicate shortcut ID must NOT silently overwrite
        assert_eq!(
            svc.create_local_shortcut_ui(ui_sc_manifest)
                .unwrap_err()
                .code,
            ErrorCode::RevisionConflict
        );
        // Reserved system keyword must be rejected
        let hijack_manifest = ui_sc_manifest
            .replace("ui-shortcut-demo", "ui-shortcut-hijack")
            .replace("bdkj", "dotools");
        assert_eq!(
            svc.create_local_shortcut_ui(&hijack_manifest)
                .unwrap_err()
                .code,
            ErrorCode::PermissionDenied
        );

        // Verify ALL SDK `ItemTarget`, `IfRunningPolicy`, `SecondaryAction`, and `Pagination` variants match worker protocol 1:1
        let sdk_js = r#"
            function main(input) {
                return {
                    view: "list",
                    title: "SDK Check",
                    state: { state: "ready" },
                    items: [
                        {
                            id: "item-app",
                            kind: "application",
                            target: { target_kind: "application", app_id: "com.apple.Safari", path: "/Applications/Safari.app" },
                            title: "Safari",
                            primary_action: { type: "launch_app", app_id: "com.apple.Safari", if_running: "launch_new" },
                            secondary_actions: [{
                                id: "a1",
                                title: "Copy Value",
                                action: { type: "clipboard_set", text: input || "v" },
                                destructive: false
                            }]
                        },
                        {
                            id: "item-file",
                            kind: "file",
                            target: { target_kind: "file", path: "/tmp/a.txt" },
                            title: "a.txt",
                            primary_action: { type: "open_path", path: "/tmp/a.txt" }
                        },
                        {
                            id: "item-dir",
                            kind: "directory",
                            target: { target_kind: "directory", path: "/tmp" },
                            title: "tmp",
                            primary_action: { type: "open_path", path: "/tmp" }
                        },
                        {
                            id: "item-plugin",
                            kind: "plugin",
                            target: { target_kind: "plugin", plugin_id: "dotools-repo" },
                            title: "dotools-repo",
                            primary_action: { type: "run_plugin", plugin_id: "dotools-repo" }
                        },
                        {
                            id: "item-url",
                            kind: "shortcut",
                            target: { target_kind: "url", url: "https://example.com" },
                            title: "url",
                            primary_action: { type: "open_url", url: "https://example.com" }
                        },
                        {
                            id: "item-builtin",
                            kind: "builtin_command",
                            target: { target_kind: "builtin", command_id: "uuid" },
                            title: "UUID",
                            primary_action: { type: "clipboard_set", text: "ok" }
                        }
                    ],
                    pagination: { query_id: 1, offset: 0, limit: 10, total: 6, has_more: false }
                };
            }
        "#;
        let sdk_view = dotools_plugin::quickjs_worker::execute(
            sdk_js,
            "hello",
            std::time::Duration::from_secs(2),
        )
        .unwrap();
        assert!(matches!(sdk_view, dotools_protocol::ViewSpec::List { .. }));

        // Relocating data_root must NOT delete referenced snapshots on reopen
        let moved_dir = std::env::temp_dir().join(format!("dotools-host-moved-{}", Uuid::new_v4()));
        std::fs::remove_dir_all(&moved_dir).ok();
        // Release all SQLite handles before moving the data directory on Windows.
        drop(svc);
        std::fs::rename(&dir, &moved_dir).unwrap();
        let reopened = Storage::open(&moved_dir).unwrap();
        assert!(
            reopened.paths().revision_file("temp-game", 1).is_file(),
            "referenced snapshot must survive data_root relocation"
        );
        drop(reopened);
        std::fs::remove_dir_all(&moved_dir).unwrap();
    }

    #[tokio::test]
    async fn prelaunch_security_boundaries_enforced() {
        let (svc, _actions, _notifier) = make_service(false);

        // L2 JS activation is disabled in v0.1.0.
        let js_manifest = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "temp-conv",
          "name": "Temperature Converter",
          "version": "1.0.0",
          "kind": "plugin",
          "runtime": "js",
          "entry": "main.js",
          "triggers": [{ "type": "prefix", "keywords": ["temp"] }],
          "permissions": []
        }"#;
        let js_err = svc
            .dispatch_ipc_command(
                "client-codex",
                &RequestMeta {
                    request_id: "create-js-plugin".into(),
                    idempotency_key: None,
                    timeout_ms: None,
                },
                IpcCommand::CreatePlugin {
                    manifest_json: js_manifest.into(),
                    as_draft: false,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(
            js_err.code,
            dotools_protocol::ErrorCode::PlatformUnsupported
        );

        // Default MCP clients only see reminders they created, not other clients' titles.
        let _ = svc
            .dispatch_ipc_command(
                "client-a",
                &RequestMeta {
                    request_id: "create-private-reminder".into(),
                    idempotency_key: Some("rem-a".into()),
                    timeout_ms: None,
                },
                IpcCommand::CreateReminder {
                    title: "Private client A title".into(),
                    body: Some("Secret body".into()),
                    schedule: dotools_protocol::ScheduleSpec::RelativeSeconds {
                        delay_seconds: 600,
                    },
                    on_click_url: None,
                },
            )
            .await
            .unwrap();
        let b_list = svc
            .dispatch_ipc_command(
                "client-b",
                &RequestMeta {
                    request_id: "list-as-another-client".into(),
                    idempotency_key: None,
                    timeout_ms: None,
                },
                IpcCommand::ListReminders {
                    limit: None,
                    offset: 0,
                    include_inactive: true,
                },
            )
            .await
            .unwrap();
        if let IpcPayload::Reminders { reminders, .. } = b_list {
            assert!(
                reminders.is_empty(),
                "client-b must not read client-a reminder titles without explicit grant"
            );
        } else {
            panic!("expected Reminders payload");
        }

        // Installing a high-risk shortcut does not grant the caller execution rights.
        let high_risk = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "clip-writer",
          "name": "Clipboard Writer",
          "version": "1.0.0",
          "kind": "shortcut",
          "runtime": "declarative",
          "triggers": [{ "type": "keyword", "keywords": ["cw"] }],
          "permissions": [{ "kind": "clipboard_write" }],
          "action": { "type": "clipboard_set", "text": "hello" }
        }"#;
        let created = svc
            .dispatch_ipc_command(
                "client-a",
                &RequestMeta {
                    request_id: "request-clipboard-shortcut".into(),
                    idempotency_key: None,
                    timeout_ms: None,
                },
                IpcCommand::CreatePlugin {
                    manifest_json: high_risk.into(),
                    as_draft: false,
                },
            )
            .await
            .unwrap();
        let IpcPayload::PluginMutated {
            record,
            operation_id: None,
            ..
        } = created
        else {
            panic!("expected immediate mutation");
        };
        assert_eq!(record.active_revision, 1);
        let denied = svc
            .dispatch_ipc_command(
                "client-a",
                &RequestMeta {
                    request_id: "run-clipboard-shortcut".into(),
                    idempotency_key: None,
                    timeout_ms: None,
                },
                IpcCommand::RunPlugin {
                    plugin_id: record.id,
                    input: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(denied.code, ErrorCode::PermissionDenied);
        assert_eq!(
            std::fs::read_dir(&svc.storage.paths().candidates_dir)
                .unwrap()
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn global_mcp_read_only_guard_persists_and_blocks_mutations_while_allowing_reads() {
        let root = std::env::temp_dir().join(format!("dotools-mcp-ro-{}", Uuid::new_v4()));
        let storage = Storage::open(&root).unwrap();
        let svc = AppService::with_backends(
            storage,
            false,
            Arc::new(TestActions::default()),
            Arc::new(TestNotifier::default()),
            Arc::new(TestClipboard::default()),
        )
        .unwrap();

        assert!(!svc.persisted_mcp_read_only());
        let env_enforced = svc.mcp_write_guard().enforced_by_env;
        let guard = svc.set_mcp_read_only_ui(true).unwrap();
        assert!(guard.read_only);
        assert!(svc.persisted_mcp_read_only());

        // Mutating MCP commands (including CancelOperation) are blocked while global read-only is active
        let err = svc
            .dispatch_ipc_command(
                "client-codex",
                &RequestMeta {
                    request_id: "ro-1".into(),
                    idempotency_key: None,
                    timeout_ms: None,
                },
                IpcCommand::CreateReminder {
                    title: "Blocked".into(),
                    body: None,
                    schedule: ScheduleSpec::RelativeSeconds { delay_seconds: 60 },
                    on_click_url: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::PermissionDenied);

        let cancel_err = svc
            .dispatch_ipc_command(
                "client-codex",
                &RequestMeta {
                    request_id: "ro-cancel".into(),
                    idempotency_key: None,
                    timeout_ms: None,
                },
                IpcCommand::CancelOperation {
                    operation_id: "op-any".into(),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(cancel_err.code, ErrorCode::PermissionDenied);

        // Read-only MCP commands continue working normally
        let list = svc
            .dispatch_ipc_command(
                "client-codex",
                &RequestMeta {
                    request_id: "ro-2".into(),
                    idempotency_key: None,
                    timeout_ms: None,
                },
                IpcCommand::ListPlugins {
                    runtime: None,
                    status: None,
                    keyword: None,
                },
            )
            .await
            .unwrap();
        assert!(matches!(list, IpcPayload::Plugins { .. }));

        // Registered clients are visible via list_mcp_client_grants_ui and field-level atomic updates persist
        let clients = svc.list_mcp_client_grants_ui().unwrap();
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].client_id, "client-codex");
        assert!(!clients[0].allow_history_read);
        let updated = svc
            .update_client_grant_field_ui("client-codex", ClientGrantField::HistoryRead, true)
            .unwrap();
        assert!(updated.allow_history_read);
        assert!(!updated.allow_clipboard_read);

        // Read-only flag and client grant survive host restart
        drop(svc);
        let reopened = AppService::with_backends(
            Storage::open(&root).unwrap(),
            false,
            Arc::new(TestActions::default()),
            Arc::new(TestNotifier::default()),
            Arc::new(TestClipboard::default()),
        )
        .unwrap();
        assert!(reopened.persisted_mcp_read_only());
        assert!(reopened.mcp_write_guard().read_only);
        let persisted_clients = reopened.list_mcp_client_grants_ui().unwrap();
        assert!(persisted_clients[0].allow_history_read);

        // Corrupt host_settings value fails closed on startup
        reopened
            .storage
            .set_host_setting("mcp_read_only", "corrupt")
            .unwrap();
        let corrupt_err = AppService::with_backends(
            Storage::open(&root).unwrap(),
            false,
            Arc::new(TestActions::default()),
            Arc::new(TestNotifier::default()),
            Arc::new(TestClipboard::default()),
        )
        .err()
        .expect("corrupt host_settings must fail closed");
        assert_eq!(corrupt_err.code, ErrorCode::StorageError);

        // Disabling read-only persists `false` cleanly (and re-enables writes when env override is absent)
        let after_disable = reopened.set_mcp_read_only_ui(false).unwrap();
        assert!(!reopened.persisted_mcp_read_only());
        assert_eq!(after_disable.read_only, env_enforced);
        if !env_enforced {
            let ok = reopened
                .dispatch_ipc_command(
                    "client-codex",
                    &RequestMeta {
                        request_id: "ro-3".into(),
                        idempotency_key: Some("rem-ok".into()),
                        timeout_ms: None,
                    },
                    IpcCommand::CreateReminder {
                        title: "Allowed again".into(),
                        body: None,
                        schedule: ScheduleSpec::RelativeSeconds { delay_seconds: 60 },
                        on_click_url: None,
                    },
                )
                .await
                .unwrap();
            assert!(matches!(ok, IpcPayload::ReminderMutated { .. }));
        }

        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }
}
