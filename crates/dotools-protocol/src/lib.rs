pub mod clipboard;
pub mod error;
pub mod history;
pub mod ipc;
pub mod plugin;
pub mod reminder;
pub mod strict_json;
pub mod ui;

pub use clipboard::*;
pub use error::*;
pub use history::*;
pub use ipc::*;
pub use plugin::*;
pub use reminder::*;
pub use strict_json::*;
pub use ui::*;

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};

    fn sample_shortcut_json() -> &'static str {
        r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "dotools-repo",
          "name": "项目开源仓库",
          "version": "1.0.0",
          "kind": "shortcut",
          "runtime": "declarative",
          "triggers": [
            { "type": "keyword", "keywords": ["项目", "xiangmu", "dt"] }
          ],
          "permissions": [
            { "kind": "open_url", "schemes": ["https"] }
          ],
          "action": {
            "type": "open_url",
            "url": "https://github.com/liangmang-ai/dotools"
          }
        }"#
    }

    #[test]
    fn schema_guidance_identifies_legal_variants_and_missing_fields() {
        let mut bad: serde_json::Value = serde_json::from_str(sample_shortcut_json()).unwrap();
        bad["triggers"][0] = serde_json::json!({"type":"unknown"});
        bad["action"] = serde_json::json!({"type":"open_url"});
        bad["permissions"][0] = serde_json::json!({"kind":"open_url"});
        let error = parse_strict_plugin_str(&bad.to_string()).unwrap_err();
        for (path, text) in [
            ("/triggers/0/type", "keyword"),
            ("/triggers/0/type", "prefix"),
            ("/permissions/0/schemes", "schemes"),
            ("/action/url", "url"),
        ] {
            assert!(
                error
                    .issues
                    .iter()
                    .any(|i| i.path == path && i.message.contains(text)),
                "{path}: {error:?}"
            );
        }
    }

    #[test]
    fn schema_guidance_reports_all_missing_fields_for_the_selected_action_only() {
        let mut bad: serde_json::Value = serde_json::from_str(sample_shortcut_json()).unwrap();
        bad["action"] = serde_json::json!({"type":"notify"});
        let error = parse_strict_plugin_str(&bad.to_string()).unwrap_err();
        let mut paths: Vec<_> = error
            .issues
            .iter()
            .map(|issue| issue.path.as_str())
            .collect();
        paths.sort_unstable();
        assert_eq!(paths, ["/action/body", "/action/title"]);
    }

    #[test]
    fn accepts_valid_declarative_shortcut_and_roundtrips_canonical_snapshot() {
        let manifest = parse_strict_plugin_bytes(sample_shortcut_json().as_bytes())
            .expect("valid shortcut manifest");
        assert_eq!(manifest.id, "dotools-repo");
        assert_eq!(manifest.runtime, PluginRuntime::Declarative);
        assert_eq!(manifest.kind, PluginKind::Shortcut);
        assert!(!manifest.has_high_risk_permissions());

        // Regression test 1: canonical serialized snapshot must re-parse strictly without null errors
        let (canonical, hash1) = canonical_manifest_json_and_hash(&manifest).unwrap();
        assert!(!canonical.contains(": null"));
        let reparsed = parse_strict_plugin_bytes(canonical.as_bytes())
            .expect("canonical snapshot must pass strict parser");
        assert_eq!(manifest, reparsed);
        let (_, hash2) = canonical_manifest_json_and_hash(&reparsed).unwrap();
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn approval_names_reject_layout_and_direction_controls() {
        let mut json: serde_json::Value = serde_json::from_str(sample_shortcut_json()).unwrap();
        for name in [
            " ",
            "ok\n动作",
            "a\u{2028}b",
            "\u{202e}abc",
            "a\u{2066}b",
            "a\u{200f}b",
            "\u{061c}",
        ] {
            json["name"] = name.into();
            let err = parse_strict_plugin_str(&json.to_string()).unwrap_err();
            assert!(err.issues.iter().any(|issue| issue.path == "/name"));
        }
        json["name"] = "字".repeat(120).into();
        assert!(parse_strict_plugin_str(&json.to_string()).is_ok());
        json["name"] = "字".repeat(121).into();
        assert!(parse_strict_plugin_str(&json.to_string()).is_err());
    }

    #[test]
    fn rejects_duplicate_json_keys() {
        let dup = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "dup-test",
          "id": "dup-override",
          "name": "Dup",
          "version": "1.0.0",
          "runtime": "declarative",
          "triggers": [{ "type": "keyword", "keywords": ["dup"] }],
          "permissions": [{ "kind": "open_url", "schemes": ["https"] }],
          "action": { "type": "open_url", "url": "https://example.com" }
        }"#;
        let err = parse_strict_plugin_bytes(dup.as_bytes()).unwrap_err();
        assert_eq!(err.code, ErrorCode::DuplicateKey);
    }

    #[test]
    fn rejects_nested_duplicate_keys() {
        let dup = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "dup-nested",
          "name": "Dup",
          "version": "1.0.0",
          "runtime": "declarative",
          "triggers": [{ "type": "keyword", "keywords": ["dup"] }],
          "permissions": [{ "kind": "open_url", "schemes": ["https"] }],
          "action": {
            "type": "open_url",
            "url": "https://safe.example.com",
            "url": "https://evil.example.com"
          }
        }"#;
        let err = parse_strict_plugin_bytes(dup.as_bytes()).unwrap_err();
        assert_eq!(err.code, ErrorCode::DuplicateKey);
    }

    #[test]
    fn rejects_excessive_payload_size() {
        let huge = vec![b' '; MAX_PLUGIN_JSON_BYTES + 1];
        let err = parse_strict_plugin_bytes(&huge).unwrap_err();
        assert_eq!(err.code, ErrorCode::PayloadTooLarge);
    }

    #[test]
    fn rejects_excessive_nesting_depth() {
        let mut s = String::new();
        for _ in 0..(MAX_JSON_DEPTH + 4) {
            s.push_str("{\"a\":");
        }
        s.push('1');
        for _ in 0..(MAX_JSON_DEPTH + 4) {
            s.push('}');
        }
        let err = parse_strict_plugin_bytes(s.as_bytes()).unwrap_err();
        assert_eq!(err.code, ErrorCode::DepthExceeded);
    }

    #[test]
    fn rejects_unknown_top_level_and_nested_fields() {
        let bad = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "unknown-field",
          "name": "Test",
          "version": "1.0.0",
          "runtime": "declarative",
          "origin": "builtin",
          "triggers": [{ "type": "keyword", "keywords": ["test"] }],
          "permissions": [{ "kind": "open_url", "schemes": ["https"] }],
          "action": { "type": "open_url", "url": "https://example.com" }
        }"#;
        let err = parse_strict_plugin_bytes(bad.as_bytes()).unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed);

        let bad_nested = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "unknown-nested",
          "name": "Test",
          "version": "1.0.0",
          "runtime": "declarative",
          "triggers": [{ "type": "keyword", "keywords": ["test"], "extra": 1 }],
          "permissions": [{ "kind": "open_url", "schemes": ["https"] }],
          "action": { "type": "open_url", "url": "https://example.com" }
        }"#;
        let err2 = parse_strict_plugin_bytes(bad_nested.as_bytes()).unwrap_err();
        assert_eq!(err2.code, ErrorCode::ValidationFailed);
    }

    #[test]
    fn rejects_permission_mismatch_for_action() {
        // Regression test 2: action uses open_url(https) without declaring matching permission
        let missing_perm = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "no-perm",
          "name": "No Perm",
          "version": "1.0.0",
          "runtime": "declarative",
          "triggers": [{ "type": "keyword", "keywords": ["np"] }],
          "action": { "type": "open_url", "url": "https://example.com" }
        }"#;
        let err = parse_strict_plugin_bytes(missing_perm.as_bytes()).unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed);
        assert!(err.issues.iter().any(|i| i.code == "undeclared_permission"));

        // Scheme mismatch: declared https, action uses http
        let scheme_mismatch = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "scheme-mismatch",
          "name": "Scheme Mismatch",
          "version": "1.0.0",
          "runtime": "declarative",
          "triggers": [{ "type": "keyword", "keywords": ["sm"] }],
          "permissions": [{ "kind": "open_url", "schemes": ["https"] }],
          "action": { "type": "open_url", "url": "http://example.com" }
        }"#;
        let err2 = parse_strict_plugin_bytes(scheme_mismatch.as_bytes()).unwrap_err();
        assert_eq!(err2.code, ErrorCode::ValidationFailed);
        assert!(
            err2.issues
                .iter()
                .any(|i| i.code == "undeclared_permission")
        );
    }

    #[test]
    fn enforces_strict_permission_risk_classification() {
        assert!(
            !Permission::OpenUrl {
                schemes: vec!["https".into()]
            }
            .is_high_risk()
        );
        assert!(!Permission::Notify.is_high_risk());
        assert!(Permission::OpenUrl { schemes: vec![] }.is_high_risk());
        assert!(
            Permission::OpenUrl {
                schemes: vec!["http".into()]
            }
            .is_high_risk()
        );
        assert!(Permission::ClipboardWrite.is_high_risk());
        assert!(Permission::WindowInspect.is_high_risk());
        assert!(
            Permission::LaunchApp {
                allowed_apps: vec!["steam".into()],
                allowed_args: vec![],
            }
            .is_high_risk()
        );
    }

    #[test]
    fn rejects_retry_on_inherently_irreversible_action_even_if_flag_omitted() {
        // Regression test 3: author omits `irreversible`, host still forbids retry on `notify` / `launch_app`
        let bad = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "bad-retry",
          "name": "Bad Retry",
          "version": "1.0.0",
          "kind": "workflow",
          "runtime": "declarative",
          "triggers": [{ "type": "keyword", "keywords": ["br"] }],
          "permissions": [{ "kind": "notify" }],
          "workflow": {
            "steps": [
              {
                "id": "s1",
                "action": { "type": "notify", "title": "hi", "body": "ok" },
                "on_error": { "retry": { "max_attempts": 2 } }
              }
            ]
          }
        }"#;
        let err = parse_strict_plugin_bytes(bad.as_bytes()).unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed);
        assert!(
            err.issues
                .iter()
                .any(|i| i.code == "irreversible_retry_forbidden")
        );

        // Idempotent wait_window with retry <= 3 is allowed
        let ok_wait = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "ok-wait",
          "name": "OK Wait",
          "version": "1.0.0",
          "kind": "workflow",
          "runtime": "declarative",
          "triggers": [{ "type": "keyword", "keywords": ["ow"] }],
          "permissions": [
            { "kind": "window_inspect" },
            { "kind": "notify" }
          ],
          "workflow": {
            "steps": [
              {
                "id": "wait_steam",
                "action": { "type": "wait_window", "app_or_title": "Steam", "timeout_ms": 15000 },
                "on_error": { "retry": { "max_attempts": 2 } }
              },
              {
                "id": "done_notify",
                "action": { "type": "notify", "title": "Ready", "body": "Steam ready" },
                "when": { "kind": "step_succeeded", "step_id": "wait_steam" }
              }
            ]
          }
        }"#;
        let parsed = parse_strict_plugin_bytes(ok_wait.as_bytes()).expect("valid workflow");
        let (canonical, _) = canonical_manifest_json_and_hash(&parsed).unwrap();
        assert_eq!(
            parsed,
            parse_strict_plugin_bytes(canonical.as_bytes()).unwrap()
        );
    }

    #[test]
    fn enforces_draft_revocation_and_all_seven_conditions() {
        // Regression test 4: Draft auto-edit revocation rules (PRD §11.4 D1)
        let now = Utc::now();
        let mut draft = DraftRecord {
            draft_id: "draft-1".into(),
            plugin_id: "dotools-repo".into(),
            status: DraftStatus::Draft,
            origin: PluginOrigin::AiCreated,
            locked: false,
            base_revision: None,
            draft_revision: 1,
            client_id: "client-a".into(),
            content_hash: "abc".into(),
            manifest_json: sample_shortcut_json().into(),
            user_taken_over: false,
            expires_at: now + Duration::minutes(15),
            revoked_at: None,
            created_at: now,
            updated_at: now,
        };

        assert!(draft.can_auto_edit("client-a", 1, true, now));
        // Wrong client
        assert!(!draft.can_auto_edit("client-b", 1, true, now));
        // Stale expected revision
        assert!(!draft.can_auto_edit("client-a", 0, true, now));
        // High-risk escalation
        assert!(!draft.can_auto_edit("client-a", 1, false, now));
        // Expired
        assert!(!draft.can_auto_edit("client-a", 1, true, now + Duration::minutes(16)));
        // Committed -> permanently revoked
        draft.status = DraftStatus::Committed;
        assert!(!draft.can_auto_edit("client-a", 1, true, now));
        // User takeover
        draft.status = DraftStatus::Draft;
        draft.user_taken_over = true;
        assert!(!draft.can_auto_edit("client-a", 1, true, now));
        // Locked
        draft.user_taken_over = false;
        draft.locked = true;
        assert!(!draft.can_auto_edit("client-a", 1, true, now));
    }

    #[test]
    fn enforces_conservative_privacy_defaults() {
        // Regression test 5: Clipboard off by default; MCP grants hide sensitive fields
        let clip = ClipboardPolicy::default();
        assert!(!clip.enabled);
        assert_eq!(clip.retention_days, Some(30));

        let grants = ClientPrivacyGrants::conservative_default("client-1");
        assert!(!grants.allow_history_read);
        assert!(!grants.allow_clipboard_read);
        assert!(!grants.allow_clipboard_write);
        assert!(!grants.allow_reminders_body_read);
        assert!(!grants.allow_plugin_source_read);
        assert!(!grants.allow_search_files);
    }

    #[test]
    fn jsonrpc_2_0_request_and_response_are_mutually_exclusive() {
        let req = JsonRpcRequest::command(
            RequestMeta {
                request_id: "req-42".into(),
                idempotency_key: Some("idem-42".into()),
                timeout_ms: Some(5000),
            },
            IpcCommand::CreatePlugin {
                manifest_json: sample_shortcut_json().into(),
                as_draft: true,
            },
        );
        let req_json = serde_json::to_string(&req).unwrap();
        assert!(req_json.contains("\"jsonrpc\":\"2.0\""));
        let decoded: JsonRpcRequest = serde_json::from_str(&req_json).unwrap();
        assert_eq!(req, decoded);

        let ok_resp = JsonRpcResponse::ok(
            "req-42",
            IpcResult::Payload(Box::new(IpcPayload::Pong {
                host_version: "0.1.0".into(),
            })),
        );
        let ok_val: serde_json::Value = serde_json::to_value(&ok_resp).unwrap();
        assert!(ok_val.get("result").is_some());
        assert!(ok_val.get("error").is_none());

        let err_resp = JsonRpcResponse::err("req-42", DomainError::revision_conflict(1, 2));
        let err_val: serde_json::Value = serde_json::to_value(&err_resp).unwrap();
        assert!(err_val.get("error").is_some());
        assert!(err_val.get("result").is_none());
        assert_eq!(
            err_val["error"]["code"].as_i64(),
            Some(ErrorCode::RevisionConflict.to_jsonrpc_code() as i64)
        );
    }

    #[test]
    fn absolute_reminders_reject_extended_years_and_out_of_range_dates() {
        let now = "2027-03-01T12:00:00Z".parse().unwrap();
        for (fire_at, valid) in [
            ("2037-03-01T12:00:00Z", true),
            ("2037-03-01T12:00:01Z", false),
            ("+10000-01-01T00:00:00Z", false),
        ] {
            let schedule = ScheduleSpec::Absolute {
                fire_at: fire_at.parse().unwrap(),
                timezone: "UTC".into(),
            };
            assert_eq!(schedule.validate(now).is_ok(), valid, "{fire_at}");
        }
    }

    #[test]
    fn validates_reminder_schedules_and_timezones() {
        let now = Utc::now();
        assert!(
            ScheduleSpec::RelativeSeconds {
                delay_seconds: 1200
            }
            .validate(now)
            .is_ok()
        );
        assert!(
            ScheduleSpec::RelativeSeconds { delay_seconds: 0 }
                .validate(now)
                .is_err()
        );
        assert!(
            ScheduleSpec::Absolute {
                fire_at: now - Duration::seconds(10),
                timezone: "Asia/Shanghai".into(),
            }
            .validate(now)
            .is_err()
        );
        assert!(
            ScheduleSpec::Daily {
                hour: 25,
                minute: 0,
                timezone: "Asia/Shanghai".into(),
                follow_current_timezone: true,
            }
            .validate(now)
            .is_err()
        );
        assert!(
            ScheduleSpec::Daily {
                hour: 9,
                minute: 30,
                timezone: "Invalid Zone".into(),
                follow_current_timezone: true,
            }
            .validate(now)
            .is_err()
        );
    }

    #[test]
    fn rejects_forbidden_url_schemes_and_undeclared_target_and_traversal() {
        let bad_url = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "bad-url",
          "name": "Bad URL",
          "version": "1.0.0",
          "runtime": "declarative",
          "triggers": [{ "type": "keyword", "keywords": ["bad"] }],
          "permissions": [{ "kind": "open_url", "schemes": ["javascript"] }],
          "action": { "type": "open_url", "url": "javascript:alert(1)" }
        }"#;
        let err = parse_strict_plugin_bytes(bad_url.as_bytes()).unwrap_err();
        assert!(err.issues.iter().any(|i| i.code == "forbidden_url_scheme"));

        let bad_js = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "bad-js",
          "name": "Bad JS",
          "version": "1.0.0",
          "runtime": "js",
          "entry": "../../etc/passwd",
          "triggers": [{ "type": "keyword", "keywords": ["bjs"] }]
        }"#;
        let err2 = parse_strict_plugin_bytes(bad_js.as_bytes()).unwrap_err();
        assert!(err2.issues.iter().any(|i| i.code == "unsafe_relative_path"));
    }

    #[test]
    fn forbids_run_plugin_inside_manifest_json_and_business_validator() {
        let bad_run = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "sneaky-caller",
          "name": "Sneaky Caller",
          "version": "1.0.0",
          "runtime": "declarative",
          "triggers": [{ "type": "keyword", "keywords": ["sc"] }],
          "action": { "type": "run_plugin", "plugin_id": "high-risk-plugin" }
        }"#;
        let err = parse_strict_plugin_bytes(bad_run.as_bytes()).unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed);

        // Also rejected by business validator if constructed in Rust
        let mut manifest = parse_strict_plugin_bytes(sample_shortcut_json().as_bytes()).unwrap();
        manifest.action = Some(ActionSpec::RunPlugin {
            plugin_id: "other".into(),
            input: None,
        });
        let err2 = validate_manifest(&manifest).unwrap_err();
        assert!(
            err2.issues
                .iter()
                .any(|i| i.code == "forbidden_manifest_action")
        );
    }

    #[test]
    fn strict_jsonrpc_parsers_reject_both_result_and_error_and_mismatches() {
        let both = br#"{"jsonrpc":"2.0","id":"1","result":{"frame":"hello","protocol_version":1,"host_version":"0.1.0","assigned_client_id":"c1","safe_mode":false},"error":{"code":-32603,"message":"err","data":{"code":"internal","message":"err"}}}"#;
        assert_eq!(
            parse_jsonrpc_response(both).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let neither = br#"{"jsonrpc":"2.0","id":"1"}"#;
        assert_eq!(
            parse_jsonrpc_response(neither).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let wrong_ver = br#"{"jsonrpc":"1.0","id":"1","method":"ping","params":{"meta":{"request_id":"1"},"command":{"op":"ping"}}}"#;
        assert_eq!(
            parse_jsonrpc_request(wrong_ver).unwrap_err().code,
            ErrorCode::ProtocolMismatch
        );

        let id_mismatch = br#"{"jsonrpc":"2.0","id":"1","method":"ping","params":{"meta":{"request_id":"2"},"command":{"op":"ping"}}}"#;
        assert_eq!(
            parse_jsonrpc_request(id_mismatch).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let method_mismatch = br#"{"jsonrpc":"2.0","id":"1","method":"list_plugins","params":{"meta":{"request_id":"1"},"command":{"op":"ping"}}}"#;
        assert_eq!(
            parse_jsonrpc_request(method_mismatch).unwrap_err().code,
            ErrorCode::ValidationFailed
        );
    }

    #[test]
    fn canonical_serializer_rejects_pretty_output_exceeding_size_limit() {
        let mut manifest = parse_strict_plugin_bytes(sample_shortcut_json().as_bytes()).unwrap();
        // Pack metadata strings so pretty-printed JSON exceeds MAX_PLUGIN_JSON_BYTES
        for i in 0..300 {
            manifest
                .metadata
                .insert(format!("k{i:03}"), "x".repeat(950));
        }
        let err = canonical_manifest_json_and_hash(&manifest).unwrap_err();
        assert_eq!(err.code, ErrorCode::PayloadTooLarge);
    }
}
