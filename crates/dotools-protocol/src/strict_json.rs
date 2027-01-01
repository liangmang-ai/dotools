use crate::error::{DomainError, DomainResult, ErrorCode, ValidationIssue};
use crate::plugin::{
    ActionSpec, CURRENT_API_VERSION, CURRENT_SCHEMA_VERSION, Permission, PluginManifest,
    PluginRuntime, StepErrorPolicy, TriggerSpec,
};
use regex::Regex;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt;
use std::sync::OnceLock;
use url::Url;

pub const MAX_PLUGIN_JSON_BYTES: usize = 256 * 1024;
pub const MAX_JSON_DEPTH: usize = 32;
pub const MAX_WORKFLOW_STEPS: usize = 32;
pub const MAX_STEP_TIMEOUT_MS: u64 = 120_000;
pub const MAX_WORKFLOW_DURATION_MS: u64 = 300_000;
pub const MAX_STRING_LEN: usize = 16 * 1024;

/// Authoritative JSON Schema Draft 2020-12 for `plugin.json` (served via `dotools://schema/plugin`).
pub const PLUGIN_JSON_SCHEMA_2020_12: &str = r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "dotools://schema/plugin/v1",
  "title": "DoTools Plugin Manifest v1",
  "type": "object",
  "additionalProperties": false,
  "required": ["schema_version", "api_version", "id", "name", "version", "runtime", "triggers"],
  "properties": {
    "schema_version": { "type": "integer", "const": 1 },
    "api_version": { "type": "integer", "const": 1 },
    "id": { "type": "string", "minLength": 2, "maxLength": 64, "pattern": "^[a-z0-9][a-z0-9._-]{1,63}$" },
    "name": { "type": "string", "minLength": 1, "maxLength": 120 },
    "version": { "type": "string", "minLength": 1, "maxLength": 32 },
    "description": { "type": "string", "maxLength": 512 },
    "author": { "type": "string", "maxLength": 120 },
    "icon": { "type": "string", "maxLength": 256 },
    "kind": { "type": "string", "enum": ["shortcut", "workflow", "plugin"] },
    "runtime": { "type": "string", "enum": ["declarative", "js", "stdio"] },
    "entry": { "type": "string", "minLength": 1, "maxLength": 256 },
    "platforms": {
      "type": "array",
      "minItems": 1,
      "uniqueItems": true,
      "items": { "type": "string", "enum": ["macos", "windows"] }
    },
    "triggers": {
      "type": "array",
      "minItems": 1,
      "maxItems": 32,
      "items": { "type": "object" }
    },
    "permissions": {
      "type": "array",
      "maxItems": 64,
      "items": { "type": "object" }
    },
    "preferences": {
      "type": "array",
      "maxItems": 32,
      "items": { "type": "object" }
    },
    "targets": {
      "type": "array",
      "maxItems": 32,
      "items": { "type": "object" }
    },
    "action": { "type": "object" },
    "workflow": { "type": "object" },
    "metadata": {
      "type": "object",
      "additionalProperties": { "type": "string", "maxLength": 1024 }
    }
  }
}"#;

static COMPILED_SCHEMA: OnceLock<jsonschema::Validator> = OnceLock::new();

fn validator() -> &'static jsonschema::Validator {
    COMPILED_SCHEMA.get_or_init(|| {
        let schema_val: Value =
            serde_json::from_str(PLUGIN_JSON_SCHEMA_2020_12).expect("valid embedded schema");
        jsonschema::draft202012::new(&schema_val).expect("valid draft2020-12 validator")
    })
}

/// Custom recursive JSON deserializer enforcing max nesting depth and rejecting duplicate object keys.
struct StrictJsonSeed {
    depth: usize,
    max_depth: usize,
}

impl<'de> DeserializeSeed<'de> for StrictJsonSeed {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        if self.depth > self.max_depth {
            return Err(de::Error::custom(format!(
                "JSON nesting depth exceeded maximum {}",
                self.max_depth
            )));
        }
        deserializer.deserialize_any(StrictJsonVisitor {
            depth: self.depth,
            max_depth: self.max_depth,
        })
    }
}

struct StrictJsonVisitor {
    depth: usize,
    max_depth: usize,
}

impl<'de> Visitor<'de> for StrictJsonVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any valid strict JSON value without duplicate object keys")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        serde_json::Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| de::Error::custom("non-finite JSON number"))
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if v.len() > MAX_STRING_LEN {
            return Err(de::Error::custom(format!(
                "string length {} exceeds maximum {}",
                v.len(),
                MAX_STRING_LEN
            )));
        }
        Ok(Value::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if v.len() > MAX_STRING_LEN {
            return Err(de::Error::custom(format!(
                "string length {} exceeds maximum {}",
                v.len(),
                MAX_STRING_LEN
            )));
        }
        Ok(Value::String(v))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut vec = Vec::new();
        while let Some(elem) = seq.next_element_seed(StrictJsonSeed {
            depth: self.depth + 1,
            max_depth: self.max_depth,
        })? {
            vec.push(elem);
        }
        Ok(Value::Array(vec))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut obj = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if obj.contains_key(&key) {
                return Err(de::Error::custom(format!("duplicate_key:{key}")));
            }
            let val = map.next_value_seed(StrictJsonSeed {
                depth: self.depth + 1,
                max_depth: self.max_depth,
            })?;
            obj.insert(key, val);
        }
        Ok(Value::Object(obj))
    }
}

/// Strictly parses raw UTF-8 JSON bytes into a validated `PluginManifest`.
/// Enforces byte limit, UTF-8, max depth, duplicate-key rejection, JSON Schema 2020-12,
/// and independent business-layer validation.
pub fn parse_strict_plugin_bytes(raw: &[u8]) -> DomainResult<PluginManifest> {
    if raw.len() > MAX_PLUGIN_JSON_BYTES {
        return Err(DomainError::new(
            ErrorCode::PayloadTooLarge,
            format!(
                "plugin.json size {} bytes exceeds limit of {} bytes",
                raw.len(),
                MAX_PLUGIN_JSON_BYTES
            ),
        ));
    }

    let text = std::str::from_utf8(raw)
        .map_err(|e| DomainError::new(ErrorCode::InvalidUtf8, format!("invalid UTF-8: {e}")))?;

    parse_strict_plugin_str(text)
}

pub fn parse_strict_plugin_str(text: &str) -> DomainResult<PluginManifest> {
    if text.len() > MAX_PLUGIN_JSON_BYTES {
        return Err(DomainError::new(
            ErrorCode::PayloadTooLarge,
            format!(
                "plugin.json size {} bytes exceeds limit of {} bytes",
                text.len(),
                MAX_PLUGIN_JSON_BYTES
            ),
        ));
    }

    let mut de = serde_json::Deserializer::from_str(text);
    let value = StrictJsonSeed {
        depth: 0,
        max_depth: MAX_JSON_DEPTH,
    }
    .deserialize(&mut de)
    .map_err(|e| {
        let msg = e.to_string();
        if let Some(idx) = msg.find("duplicate_key:") {
            let key = msg[idx + "duplicate_key:".len()..]
                .split_whitespace()
                .next()
                .unwrap_or("unknown");
            return DomainError {
                code: ErrorCode::DuplicateKey,
                message: format!("duplicate JSON object key detected: `{key}`"),
                issues: vec![ValidationIssue::new(
                    "$",
                    "duplicate_key",
                    format!("duplicate key `{key}` is forbidden by DoTools strict JSON rules"),
                    Some(format!("Remove duplicate occurrences of `{key}`.")),
                )],
                operation_id: None,
                current_revision: None,
            };
        }
        if msg.contains("nesting depth exceeded") {
            return DomainError::new(ErrorCode::DepthExceeded, msg);
        }
        DomainError::validation(
            format!("invalid JSON syntax: {msg}"),
            vec![ValidationIssue::new(
                "$",
                "json_syntax",
                msg,
                Some("Ensure valid UTF-8 standard JSON without comments or trailing commas.".into()),
            )],
        )
    })?;

    de.end().map_err(|e| {
        DomainError::validation(
            format!("trailing characters after JSON document: {e}"),
            vec![ValidationIssue::new(
                "$",
                "json_trailing",
                e.to_string(),
                Some("Provide a single JSON object.".into()),
            )],
        )
    })?;

    // JSON Schema Draft 2020-12 check
    let schema_errors: Vec<ValidationIssue> = validator()
        .iter_errors(&value)
        .map(|err| {
            ValidationIssue::new(
                err.instance_path().to_string(),
                "schema_violation",
                err.to_string(),
                Some("Check dotools://schema/plugin for exact field constraints.".into()),
            )
        })
        .collect();
    if !schema_errors.is_empty() {
        return Err(DomainError::validation(
            "plugin.json failed JSON Schema 2020-12 validation",
            schema_errors,
        ));
    }

    let manifest: PluginManifest = serde_json::from_value(value).map_err(|e| {
        DomainError::validation(
            format!("manifest structural decode error: {e}"),
            vec![ValidationIssue::new(
                "$",
                "decode_error",
                e.to_string(),
                Some("Verify enum tags and required fields match dotools://schema/plugin.".into()),
            )],
        )
    })?;

    validate_manifest(&manifest)?;
    Ok(manifest)
}

/// Independent business-layer validation beyond JSON Schema syntax.
pub fn validate_manifest(manifest: &PluginManifest) -> DomainResult<()> {
    let mut issues = Vec::new();

    if manifest.schema_version != CURRENT_SCHEMA_VERSION {
        issues.push(ValidationIssue::new(
            "/schema_version",
            "unsupported_schema_version",
            format!("unsupported schema_version {}", manifest.schema_version),
            Some(format!("Set schema_version to {CURRENT_SCHEMA_VERSION}.")),
        ));
    }

    if manifest.api_version != CURRENT_API_VERSION {
        issues.push(ValidationIssue::new(
            "/api_version",
            "unsupported_api_version",
            format!("unsupported api_version {}", manifest.api_version),
            Some(format!("Set api_version to {CURRENT_API_VERSION}.")),
        ));
    }

    // Runtime-specific requirements
    match manifest.runtime {
        PluginRuntime::Declarative => {
            if manifest.action.is_none() && manifest.workflow.is_none() {
                issues.push(ValidationIssue::new(
                    "$",
                    "missing_declarative_body",
                    "declarative plugin must define either `action` or `workflow`",
                    Some("Add an `action` object for a shortcut or a `workflow` object for multi-step execution.".into()),
                ));
            }
            if manifest.action.is_some() && manifest.workflow.is_some() {
                issues.push(ValidationIssue::new(
                    "$",
                    "ambiguous_declarative_body",
                    "declarative plugin cannot define both `action` and `workflow` simultaneously",
                    Some("Keep `action` for single-step shortcuts or move all steps into `workflow.steps`.".into()),
                ));
            }
        }
        PluginRuntime::Js | PluginRuntime::Stdio => match &manifest.entry {
            Some(entry) => validate_relative_path("/entry", entry, &mut issues),
            None => issues.push(ValidationIssue::new(
                "/entry",
                "missing_entry",
                format!("runtime `{:?}` requires an `entry` path", manifest.runtime),
                Some("Provide a safe relative entry file path such as `dist/main.js`.".into()),
            )),
        },
    }

    // Validate triggers
    for (idx, trigger) in manifest.triggers.iter().enumerate() {
        let base = format!("/triggers/{idx}");
        match trigger {
            TriggerSpec::Keyword { keywords } | TriggerSpec::Prefix { keywords, .. } => {
                if keywords.is_empty() {
                    issues.push(ValidationIssue::new(
                        format!("{base}/keywords"),
                        "empty_keywords",
                        "trigger keywords cannot be empty",
                        Some("Provide at least one non-empty keyword.".into()),
                    ));
                }
                for (k_idx, kw) in keywords.iter().enumerate() {
                    if kw.trim().is_empty() {
                        issues.push(ValidationIssue::new(
                            format!("{base}/keywords/{k_idx}"),
                            "blank_keyword",
                            "keyword cannot be blank",
                            Some("Use a meaningful non-whitespace trigger keyword.".into()),
                        ));
                    }
                }
            }
            TriggerSpec::Regex { pattern } => {
                if pattern.len() > 256 {
                    issues.push(ValidationIssue::new(
                        format!("{base}/pattern"),
                        "regex_too_long",
                        "regex trigger pattern exceeds 256 characters",
                        Some("Simplify the regex pattern.".into()),
                    ));
                } else if let Err(e) = Regex::new(pattern) {
                    issues.push(ValidationIssue::new(
                        format!("{base}/pattern"),
                        "invalid_regex",
                        format!("invalid regex pattern: {e}"),
                        Some("Fix regular expression syntax.".into()),
                    ));
                }
            }
            TriggerSpec::Clipboard { content_types } => {
                if content_types.is_empty() {
                    issues.push(ValidationIssue::new(
                        format!("{base}/content_types"),
                        "empty_content_types",
                        "clipboard trigger requires at least one content type",
                        Some("Use `text`, `image`, or `files`.".into()),
                    ));
                }
            }
            TriggerSpec::Hotkey { accelerator } => {
                if accelerator.trim().is_empty() {
                    issues.push(ValidationIssue::new(
                        format!("{base}/accelerator"),
                        "empty_hotkey",
                        "hotkey accelerator cannot be empty",
                        Some("Use format like `CmdOrCtrl+Shift+K`.".into()),
                    ));
                }
            }
        }
    }

    // Validate actions & workflows
    let declared_targets: HashSet<&str> = manifest.targets.iter().map(|t| t.id.as_str()).collect();
    if let Some(action) = &manifest.action {
        validate_action("/action", action, &declared_targets, &mut issues);
    }
    if let Some(wf) = &manifest.workflow {
        if wf.steps.is_empty() {
            issues.push(ValidationIssue::new(
                "/workflow/steps",
                "empty_workflow",
                "workflow must contain at least one step",
                Some("Add one or more steps to `workflow.steps`.".into()),
            ));
        }
        if wf.steps.len() > MAX_WORKFLOW_STEPS {
            issues.push(ValidationIssue::new(
                "/workflow/steps",
                "too_many_steps",
                format!(
                    "workflow has {} steps, exceeding maximum {}",
                    wf.steps.len(),
                    MAX_WORKFLOW_STEPS
                ),
                Some("Split into smaller workflows or use L2 JS runtime for complex logic.".into()),
            ));
        }
        if let Some(max_dur) = wf.max_duration_ms
            && max_dur > MAX_WORKFLOW_DURATION_MS
        {
            issues.push(ValidationIssue::new(
                "/workflow/max_duration_ms",
                "duration_exceeded",
                format!("workflow max_duration_ms {max_dur} exceeds limit {MAX_WORKFLOW_DURATION_MS}"),
                Some(format!("Set max_duration_ms <= {MAX_WORKFLOW_DURATION_MS}.")),
            ));
        }
        let mut step_ids = HashSet::new();
        for (idx, step) in wf.steps.iter().enumerate() {
            let base = format!("/workflow/steps/{idx}");
            if !step_ids.insert(step.id.as_str()) {
                issues.push(ValidationIssue::new(
                    format!("{base}/id"),
                    "duplicate_step_id",
                    format!("duplicate workflow step id `{}`", step.id),
                    Some("Ensure every workflow step has a unique `id`.".into()),
                ));
            }
            if let Some(timeout) = step.timeout_ms
                && timeout > MAX_STEP_TIMEOUT_MS
            {
                issues.push(ValidationIssue::new(
                    format!("{base}/timeout_ms"),
                    "step_timeout_exceeded",
                    format!("step timeout_ms {timeout} exceeds limit {MAX_STEP_TIMEOUT_MS}"),
                    Some(format!("Set timeout_ms <= {MAX_STEP_TIMEOUT_MS}.")),
                ));
            }
            if step.irreversible && matches!(step.on_error, StepErrorPolicy::Retry { .. }) {
                issues.push(ValidationIssue::new(
                    format!("{base}/on_error"),
                    "irreversible_retry_forbidden",
                    "irreversible workflow steps must not configure automatic retry",
                    Some("Use `stop` or `handover` for irreversible steps.".into()),
                ));
            }
            validate_action(&format!("{base}/action"), &step.action, &declared_targets, &mut issues);
        }
    }

    // Validate permission consistency for L3
    if manifest.runtime == PluginRuntime::Stdio
        && !manifest
            .permissions
            .iter()
            .any(|p| matches!(p, Permission::LocalProgram))
    {
        issues.push(ValidationIssue::new(
            "/permissions",
            "missing_local_program_permission",
            "stdio runtime plugins must declare `{ \"kind\": \"local_program\" }` permission",
            Some("Add `{ \"kind\": \"local_program\" }` to `permissions`.".into()),
        ));
    }

    if !issues.is_empty() {
        return Err(DomainError::validation(
            "plugin manifest failed business validation",
            issues,
        ));
    }

    Ok(())
}

fn validate_relative_path(path_ptr: &str, rel: &str, issues: &mut Vec<ValidationIssue>) {
    if rel.starts_with('/') || rel.starts_with('\\') || rel.contains("..") || rel.contains(':') {
        issues.push(ValidationIssue::new(
            path_ptr,
            "unsafe_relative_path",
            format!("path `{rel}` must be a safe relative path without traversal"),
            Some("Use a relative path inside the plugin directory, e.g. `dist/main.js`.".into()),
        ));
    }
}

fn validate_action(
    base: &str,
    action: &ActionSpec,
    declared_targets: &HashSet<&str>,
    issues: &mut Vec<ValidationIssue>,
) {
    match action {
        ActionSpec::OpenUrl { url } => validate_url(&format!("{base}/url"), url, issues),
        ActionSpec::SearchTemplate { url_template, .. } => {
            let sample = url_template.replace("{query}", "test");
            validate_url(&format!("{base}/url_template"), &sample, issues);
            if !url_template.contains("{query}") {
                issues.push(ValidationIssue::new(
                    format!("{base}/url_template"),
                    "missing_query_placeholder",
                    "search_template url_template must contain `{query}` placeholder",
                    Some("Include `{query}` where the search term should be substituted.".into()),
                ));
            }
        }
        ActionSpec::OpenPath { path } => {
            if path.trim().is_empty() {
                issues.push(ValidationIssue::new(
                    format!("{base}/path"),
                    "empty_path",
                    "open_path cannot be empty",
                    Some("Provide a valid target file or directory path.".into()),
                ));
            }
        }
        ActionSpec::LaunchApp { app_id, .. } => {
            if app_id.trim().is_empty() {
                issues.push(ValidationIssue::new(
                    format!("{base}/app_id"),
                    "empty_app_id",
                    "launch_app requires non-empty `app_id`",
                    Some("Specify an application identifier, bundle ID, or AUMID.".into()),
                ));
            }
        }
        ActionSpec::Delay { duration_ms } => {
            if *duration_ms > MAX_STEP_TIMEOUT_MS {
                issues.push(ValidationIssue::new(
                    format!("{base}/duration_ms"),
                    "delay_too_long",
                    format!("delay {duration_ms}ms exceeds limit {MAX_STEP_TIMEOUT_MS}ms"),
                    Some(format!("Keep delay <= {MAX_STEP_TIMEOUT_MS}ms.")),
                ));
            }
        }
        ActionSpec::WaitWindow {
            app_or_title,
            timeout_ms,
        } => {
            if app_or_title.trim().is_empty() {
                issues.push(ValidationIssue::new(
                    format!("{base}/app_or_title"),
                    "empty_window_matcher",
                    "wait_window requires non-empty `app_or_title`",
                    Some("Provide a window title or application name.".into()),
                ));
            }
            if *timeout_ms == 0 || *timeout_ms > MAX_STEP_TIMEOUT_MS {
                issues.push(ValidationIssue::new(
                    format!("{base}/timeout_ms"),
                    "invalid_timeout",
                    format!("wait_window timeout_ms must be between 1 and {MAX_STEP_TIMEOUT_MS}"),
                    Some("Set timeout_ms to a reasonable value such as 15000.".into()),
                ));
            }
        }
        ActionSpec::Notify { title, .. } => {
            if title.trim().is_empty() {
                issues.push(ValidationIssue::new(
                    format!("{base}/title"),
                    "empty_notification_title",
                    "notify action requires non-empty title",
                    Some("Provide a short notification title.".into()),
                ));
            }
        }
        ActionSpec::ClipboardSet { .. } | ActionSpec::PromptHandover { .. } => {}
        ActionSpec::InvokeTarget { target_id, action } => {
            if !declared_targets.contains(target_id.as_str()) {
                issues.push(ValidationIssue::new(
                    format!("{base}/target_id"),
                    "undeclared_target",
                    format!("target `{target_id}` is not declared in manifest `targets`"),
                    Some("Declare the logical target in top-level `targets` before referencing it.".into()),
                ));
            }
            if action.trim().is_empty() {
                issues.push(ValidationIssue::new(
                    format!("{base}/action"),
                    "empty_target_action",
                    "invoke_target requires a non-empty action name",
                    Some("Use a semantic action such as `invoke` or `press`.".into()),
                ));
            }
        }
    }
}

fn validate_url(path: &str, raw: &str, issues: &mut Vec<ValidationIssue>) {
    match Url::parse(raw) {
        Ok(parsed) => {
            let scheme = parsed.scheme().to_ascii_lowercase();
            if matches!(scheme.as_str(), "javascript" | "data" | "vbscript") {
                issues.push(ValidationIssue::new(
                    path,
                    "forbidden_url_scheme",
                    format!("URL scheme `{scheme}:` is forbidden"),
                    Some("Use `https://` or an explicit approved URI scheme.".into()),
                ));
            }
        }
        Err(e) => {
            issues.push(ValidationIssue::new(
                path,
                "invalid_url",
                format!("invalid URL `{raw}`: {e}"),
                Some("Provide a valid absolute URL such as `https://example.com`.".into()),
            ));
        }
    }
}

/// Computes deterministic SHA-256 hex digest over canonical pretty-printed manifest JSON.
pub fn canonical_manifest_json_and_hash(manifest: &PluginManifest) -> DomainResult<(String, String)> {
    let canonical = serde_json::to_string_pretty(manifest).map_err(|e| {
        DomainError::new(
            ErrorCode::Internal,
            format!("failed to serialize canonical manifest: {e}"),
        )
    })?;
    let hash = sha256_hex(canonical.as_bytes());
    Ok((canonical, hash))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}
