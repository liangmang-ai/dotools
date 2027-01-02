//! The advertised tool catalog is also the dispatch allowlist. The caller
//! never supplies an IPC opcode, client identity, or approval decision.
use dotools_protocol::{
    DomainError, DomainResult, ErrorCode, IpcCommand, MAX_RELATIVE_REMINDER_SECONDS,
    MAX_WORKFLOW_DURATION_MS, RequestMeta, ValidationIssue,
};
use rmcp::model::{JsonObject, Tool};
use serde_json::{Value, json};
use std::sync::LazyLock;
use uuid::Uuid;

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object", "properties":properties, "required":required, "additionalProperties":false})
}

fn schedule() -> Value {
    let timezone = json!({"type":"string","description":"IANA timezone, UTC or Local"});
    json!({"oneOf":[
        object(json!({
            "kind":{"const":"relative_seconds"},
            "delay_seconds":{"type":"integer","minimum":1,"maximum":MAX_RELATIVE_REMINDER_SECONDS}
        }), &["kind","delay_seconds"]),
        object(json!({
            "kind":{"const":"absolute"}, "fire_at":{"type":"string","format":"date-time"},
            "timezone":timezone
        }), &["kind","fire_at","timezone"]),
        object(json!({
            "kind":{"const":"daily"}, "hour":{"type":"integer","minimum":0,"maximum":23},
            "minute":{"type":"integer","minimum":0,"maximum":59}, "timezone":timezone,
            "follow_current_timezone":{"type":"boolean","default":false,
                "description":"Set true to follow the system time zone. Otherwise timezone is honored. Local always follows the system."}
        }), &["kind","hour","minute","timezone"])
    ]})
}

const EXAMPLE_MANIFEST: &str = r#"{"schema_version":1,"api_version":1,"id":"docs","name":"Docs","version":"1","kind":"shortcut","runtime":"declarative","triggers":[{"type":"keyword","keywords":["docs"]}],"permissions":[{"kind":"open_url","schemes":["https"]}],"action":{"type":"open_url","url":"https://example.org"}}"#;

pub(crate) static TOOLS: LazyLock<Vec<Tool>> = LazyLock::new(|| {
    let mut tools = Vec::new();
    let mut add = |name: &'static str, description: &str, mut props: Value, required: &[&str]| {
        props["timeout_ms"] = json!({"type":"integer","minimum":1,"maximum":MAX_WORKFLOW_DURATION_MS,
            "description":"Command deadline in milliseconds. A timeout does not undo side effects."});
        let Value::Object(schema) = object(props, required) else {
            unreachable!()
        };
        tools.push(Tool::new(name, description.to_owned(), schema));
    };
    let text = json!({"type":"string"});
    let id = json!({"type":"string","minLength":1});
    let rev = json!({"type":"integer","minimum":0});
    let limit = json!({"type":"integer","minimum":1,"maximum":i64::MAX});
    let manifest = json!({"type":"string","description":"Raw UTF-8 plugin.json text. Call get_plugin_schema or read dotools://schema/plugin for field definitions. Preserve all keys, including duplicates, for strict host validation."});
    let key = json!({"type":"string","minLength":1,"description":"Reuse only for identical retries of one business intent."});
    add(
        "get_plugin_schema",
        "Read the complete plugin.json schema (JSON Schema 2020-12, also at dotools://schema/plugin).",
        json!({}),
        &[],
    );
    add(
        "list_plugins",
        "List plugins with optional runtime, status and keyword filters.",
        json!({
            "runtime":{"type":"string","enum":["declarative","js","stdio"]},
            "status":{"type":"string","enum":["active","disabled","pending_approval","quarantined","deleted"]},
            "keyword":text
        }),
        &[],
    );
    add(
        "get_plugin",
        "Read plugin metadata and source when authorized.",
        json!({"plugin_id":id}),
        &["plugin_id"],
    );
    add(
        "create_plugin",
        &format!(
            "Create a low-risk plugin, request approval, or create an editable draft. Call get_plugin_schema for all fields. Example manifest_json: {EXAMPLE_MANIFEST}"
        ),
        json!({
            "manifest_json":manifest, "as_draft":{"type":"boolean","default":false}, "idempotency_key":key
        }),
        &["manifest_json"],
    );
    add(
        "update_plugin",
        "Submit a revision-checked update. For a draft supply draft_id and its revision.",
        json!({
            "plugin_id":id, "manifest_json":manifest, "expected_revision":rev, "draft_id":id, "idempotency_key":key
        }),
        &["plugin_id", "manifest_json", "expected_revision"],
    );
    add(
        "commit_draft",
        "Commit a draft or request native approval. Activation revokes its edit grant.",
        json!({
            "draft_id":id, "expected_draft_revision":rev, "idempotency_key":key
        }),
        &["draft_id", "expected_draft_revision"],
    );
    add(
        "toggle_plugin",
        "Request enabling or disabling a plugin.",
        json!({
            "plugin_id":id, "enabled":{"type":"boolean"}, "expected_revision":rev, "idempotency_key":key
        }),
        &["plugin_id", "enabled", "expected_revision"],
    );
    add(
        "delete_plugin",
        "Request deletion of a plugin at a known revision.",
        json!({
            "plugin_id":id, "expected_revision":rev, "idempotency_key":key
        }),
        &["plugin_id", "expected_revision"],
    );
    add(
        "restore_plugin",
        "Restore a snapshot subject to current host policy and approval.",
        json!({
            "plugin_id":id, "expected_revision":rev, "target_revision":rev, "idempotency_key":key
        }),
        &["plugin_id", "expected_revision"],
    );
    add(
        "test_plugin",
        &format!(
            "Simulate an active plugin, draft or unsaved candidate without external effects. For raw JSON use target.target=candidate_json and pass target.manifest_json as a string. Call get_plugin_schema for all fields. Example manifest_json: {EXAMPLE_MANIFEST}"
        ),
        json!({
            "target":{"oneOf":[
                object(json!({"target":{"const":"active_plugin"},"plugin_id":id}), &["target","plugin_id"]),
                object(json!({"target":{"const":"draft"},"draft_id":id}), &["target","draft_id"]),
                object(json!({"target":{"const":"candidate_json"},"manifest_json":manifest}), &["target","manifest_json"])
            ]}, "mock_input":text
        }),
        &["target"],
    );
    add(
        "run_plugin",
        "Run an active plugin with real effects. Omit timeout_ms to use the workflow time limit. If outcome_unknown, check list_pending_operations or get_operation before retrying.",
        json!({"plugin_id":id,"input":text}),
        &["plugin_id"],
    );
    add(
        "get_plugin_logs",
        "Get recent redacted plugin logs.",
        json!({"plugin_id":id,"limit":limit}),
        &["plugin_id"],
    );
    add(
        "get_operation",
        "Inspect your own operation by ID.",
        json!({"operation_id":id}),
        &["operation_id"],
    );
    add(
        "list_pending_operations",
        "List your running operations and pending approvals.",
        json!({}),
        &[],
    );
    add(
        "cancel_operation",
        "Request cancellation of your own pending or running operation.",
        json!({"operation_id":id}),
        &["operation_id"],
    );
    add(
        "list_reminders",
        "Read authorized reminders with up to 8 latest occurrences each. Pass next_offset as offset for the next page.",
        json!({
            "include_inactive":{"type":"boolean","default":false},
            "limit":{"type":"integer","minimum":1,"maximum":50,"default":50},
            "offset":{"type":"integer","minimum":0,"default":0}
        }),
        &[],
    );
    add(
        "create_reminder",
        "Schedule a reminder. Supply an idempotency key for safe retries and inspect the returned schedule status.",
        json!({
            "title":{"type":"string","minLength":1,"maxLength":200},
            "body":{"type":"string","description":"Up to 4096 UTF-8 bytes"},
            "schedule":schedule(), "idempotency_key":key
        }),
        &["title", "schedule"],
    );
    add(
        "update_reminder",
        "Update a reminder at its current revision.",
        json!({
            "reminder_id":id, "expected_revision":rev,
            "title":{"type":"string","minLength":1,"maxLength":200},
            "body":{"type":"string","description":"Up to 4096 UTF-8 bytes"}, "schedule":schedule()
        }),
        &["reminder_id", "expected_revision"],
    );
    add(
        "delete_reminder",
        "Cancel a reminder at its current revision.",
        json!({
            "reminder_id":id, "expected_revision":rev
        }),
        &["reminder_id", "expected_revision"],
    );
    add(
        "send_notification",
        "Submit a system notification and return the actual permission and submission status.",
        json!({
            "title":id, "body":text
        }),
        &["title", "body"],
    );
    add(
        "search_items",
        "Search the launcher within the client's privacy grants.",
        json!({"query":text,"limit":limit}),
        &["query"],
    );
    add(
        "clipboard_read",
        "Read authorized clipboard history.",
        json!({"limit":limit}),
        &[],
    );
    add(
        "clipboard_write",
        "Write text to the system clipboard when authorized.",
        json!({"text":text}),
        &["text"],
    );
    add(
        "get_diagnostics",
        "Read host diagnostics. Restricted counters may be reported as zero.",
        json!({}),
        &[],
    );
    tools
});

fn invalid(path: &str) -> DomainError {
    DomainError::validation(
        "Invalid tool arguments",
        vec![ValidationIssue::new(
            path,
            "invalid_argument",
            "Missing, unknown or incorrectly typed argument",
            Some("Check the tool input schema. Pass plugin manifests as raw JSON strings.".into()),
        )],
    )
}

pub(crate) fn route(name: &str, mut args: JsonObject) -> DomainResult<(RequestMeta, IpcCommand)> {
    let tool = TOOLS
        .iter()
        .find(|tool| tool.name == name)
        .ok_or_else(|| DomainError::new(ErrorCode::NotFound, "Unknown DoTools tool"))?;
    if matches!(name, "create_reminder" | "send_notification") && args.contains_key("on_click_url")
    {
        return Err(DomainError::new(
            ErrorCode::PlatformUnsupported,
            "on_click_url is unavailable; omit it to send a plain notification",
        ));
    }
    let props = &tool.input_schema["properties"];
    for (field, value) in &args {
        let Some(schema) = props.get(field) else {
            return Err(invalid("$"));
        };
        if value.is_null()
            || (schema.get("minLength").is_some()
                && value.as_str().is_none_or(|s| s.trim().is_empty()))
            || (schema.get("minimum").is_some()
                && value.as_u64().is_none_or(|n| {
                    n < schema["minimum"].as_u64().unwrap()
                        || n > schema["maximum"].as_u64().unwrap_or(u64::MAX)
                }))
        {
            return Err(invalid(&format!("/{field}")));
        }
    }
    // The protocol's internally tagged enums ignore unknown fields by
    // default. Do not let a target combine a draft and a different candidate.
    if let Some(target) = args.get("target") {
        let field = match target["target"].as_str() {
            Some("active_plugin") => "plugin_id",
            Some("draft") => "draft_id",
            Some("candidate_json") => "manifest_json",
            _ => return Err(invalid("/target/target")),
        };
        if target.as_object().is_none_or(|o| o.len() != 2)
            || target[field]
                .as_str()
                .is_none_or(|s| field != "manifest_json" && s.trim().is_empty())
        {
            return Err(invalid(&format!("/target/{field}")));
        }
    }
    let meta = RequestMeta {
        request_id: Uuid::new_v4().to_string(),
        idempotency_key: args
            .remove("idempotency_key")
            .and_then(|v| v.as_str().map(str::to_owned)),
        timeout_ms: args.remove("timeout_ms").and_then(|v| v.as_u64()),
    };
    args.insert("op".into(), Value::String(name.into()));
    let command = serde_json::from_value(Value::Object(args)).map_err(|_| invalid("$"))?;
    Ok((meta, command))
}
