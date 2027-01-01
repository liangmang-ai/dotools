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

    fn sample_xiaoji_json() -> &'static str {
        r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "xiaoji-game",
          "name": "小鸡网页游戏",
          "version": "1.0.0",
          "kind": "shortcut",
          "runtime": "declarative",
          "triggers": [
            { "type": "keyword", "keywords": ["小鸡", "xiaoji", "xj"] }
          ],
          "permissions": [
            { "kind": "open_url", "schemes": ["https"] }
          ],
          "action": {
            "type": "open_url",
            "url": "https://example.com/xiaoji"
          }
        }"#
    }

    #[test]
    fn accepts_valid_declarative_shortcut() {
        let manifest = parse_strict_plugin_bytes(sample_xiaoji_json().as_bytes())
            .expect("valid xiaoji manifest");
        assert_eq!(manifest.id, "xiaoji-game");
        assert_eq!(manifest.runtime, PluginRuntime::Declarative);
        assert_eq!(manifest.kind, PluginKind::Shortcut);
        assert!(!manifest.permissions[0].is_high_risk());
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
    fn rejects_unknown_top_level_fields() {
        let bad = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "unknown-field",
          "name": "Test",
          "version": "1.0.0",
          "runtime": "declarative",
          "origin": "builtin",
          "triggers": [{ "type": "keyword", "keywords": ["test"] }],
          "action": { "type": "open_url", "url": "https://example.com" }
        }"#;
        let err = parse_strict_plugin_bytes(bad.as_bytes()).unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed);
    }

    #[test]
    fn rejects_forbidden_url_schemes() {
        let bad = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "bad-url",
          "name": "Bad URL",
          "version": "1.0.0",
          "runtime": "declarative",
          "triggers": [{ "type": "keyword", "keywords": ["bad"] }],
          "action": { "type": "open_url", "url": "javascript:alert(1)" }
        }"#;
        let err = parse_strict_plugin_bytes(bad.as_bytes()).unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed);
        assert!(err.issues.iter().any(|i| i.code == "forbidden_url_scheme"));
    }

    #[test]
    fn rejects_irreversible_step_with_retry() {
        let bad = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "bad-wf",
          "name": "Bad WF",
          "version": "1.0.0",
          "kind": "workflow",
          "runtime": "declarative",
          "triggers": [{ "type": "keyword", "keywords": ["bwf"] }],
          "workflow": {
            "steps": [
              {
                "id": "s1",
                "action": { "type": "notify", "title": "hi", "body": "ok" },
                "irreversible": true,
                "on_error": { "retry": { "max_attempts": 3 } }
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
    }

    #[test]
    fn rejects_undeclared_target_reference() {
        let bad = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "bad-target",
          "name": "Bad Target",
          "version": "1.0.0",
          "kind": "workflow",
          "runtime": "declarative",
          "triggers": [{ "type": "keyword", "keywords": ["bt"] }],
          "workflow": {
            "steps": [
              {
                "id": "s1",
                "action": { "type": "invoke_target", "target_id": "missing_btn", "action": "press" }
              }
            ]
          }
        }"#;
        let err = parse_strict_plugin_bytes(bad.as_bytes()).unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed);
        assert!(err.issues.iter().any(|i| i.code == "undeclared_target"));
    }

    #[test]
    fn rejects_path_traversal_for_js_entry() {
        let bad = r#"{
          "schema_version": 1,
          "api_version": 1,
          "id": "bad-js",
          "name": "Bad JS",
          "version": "1.0.0",
          "runtime": "js",
          "entry": "../../etc/passwd",
          "triggers": [{ "type": "keyword", "keywords": ["bjs"] }]
        }"#;
        let err = parse_strict_plugin_bytes(bad.as_bytes()).unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed);
        assert!(err.issues.iter().any(|i| i.code == "unsafe_relative_path"));
    }

    #[test]
    fn canonical_hash_is_deterministic() {
        let m = parse_strict_plugin_bytes(sample_xiaoji_json().as_bytes()).unwrap();
        let (_, h1) = canonical_manifest_json_and_hash(&m).unwrap();
        let (_, h2) = canonical_manifest_json_and_hash(&m).unwrap();
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 64);
    }

    #[test]
    fn ipc_envelope_roundtrip_preserves_fields() {
        let env = IpcEnvelope {
            meta: RequestMeta {
                request_id: "req-1".into(),
                idempotency_key: Some("idem-1".into()),
                timeout_ms: Some(5000),
            },
            command: IpcCommand::CreatePlugin {
                manifest_json: sample_xiaoji_json().into(),
                as_draft: true,
            },
        };
        let encoded = serde_json::to_string(&env).unwrap();
        let decoded: IpcEnvelope = serde_json::from_str(&encoded).unwrap();
        assert_eq!(env, decoded);
    }
}
