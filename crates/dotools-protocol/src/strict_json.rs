use crate::error::{DomainError, DomainResult, ErrorCode, ValidationIssue};
use crate::plugin::{
    ActionSpec, CURRENT_API_VERSION, CURRENT_SCHEMA_VERSION, MAX_RETRY_ATTEMPTS, Permission,
    PluginManifest, PluginRuntime, StepCondition, StepErrorPolicy, TriggerSpec,
};
use jsonschema::{ValidationError, error::ValidationErrorKind};
use regex::Regex;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt;
use std::sync::LazyLock;
use url::Url;

pub const MAX_PLUGIN_JSON_BYTES: usize = 256 * 1024;
pub const MAX_PLUGIN_NAME_CHARS: usize = 120;
pub const MAX_TRIGGER_KEYWORD_CHARS: usize = 64;
pub const MAX_JSON_DEPTH: usize = 32;
pub const MAX_WORKFLOW_STEPS: usize = 32;
pub const MAX_STEP_TIMEOUT_MS: u64 = 120_000;
pub const MAX_WORKFLOW_DURATION_MS: u64 = 300_000;
pub const MAX_STRING_LEN: usize = 16 * 1024;

/// Published schema and MCP resource use the same checked-in bytes.
pub const PLUGIN_JSON_SCHEMA_2020_12: &str = include_str!("../../../schema/plugin.v1.json");

static SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(PLUGIN_JSON_SCHEMA_2020_12).expect("valid embedded schema")
});
static COMPILED_SCHEMA: LazyLock<jsonschema::Validator> =
    LazyLock::new(|| jsonschema::draft202012::new(&SCHEMA).expect("valid draft2020-12 validator"));

fn schema_issue(error: &ValidationError<'_>) -> ValidationIssue {
    let mut path = error.instance_path().to_string();
    if let ValidationErrorKind::Required {
        property: Value::String(field),
    } = error.kind()
    {
        path.push('/');
        path.push_str(field);
    }
    ValidationIssue::new(
        path,
        "schema_violation",
        error.masked().to_string(),
        Some(
            "Use get_plugin_schema or dotools://schema/plugin for exact field constraints.".into(),
        ),
    )
}

// Resolve the discriminator from the same schema the host serves. Reporting every
// failing branch would suggest contradictory fields from unrelated variants.
fn variant_issues(error: &ValidationError<'_>) -> Option<Vec<ValidationIssue>> {
    let ValidationErrorKind::OneOfNotValid { context } = error.kind() else {
        return None;
    };
    let variants = SCHEMA.pointer(error.schema_path().as_str())?.as_array()?;
    let tag = ["type", "kind"].into_iter().find(|field| {
        variants
            .iter()
            .all(|variant| variant["properties"][*field]["const"].is_string())
    })?;
    let names: Vec<_> = variants
        .iter()
        .filter_map(|v| v["properties"][tag]["const"].as_str())
        .collect();
    if let Some(index) = names.iter().position(|&name| error.instance()[tag] == name) {
        let details = context.get(index).filter(|details| !details.is_empty())?;
        return Some(details.iter().map(schema_issue).collect());
    }
    Some(vec![ValidationIssue::new(
        format!("{}/{tag}", error.instance_path()),
        "schema_violation",
        format!("Expected {tag} to be one of {}", names.join(", ")),
        Some(
            "Use get_plugin_schema or dotools://schema/plugin to check the required fields.".into(),
        ),
    )])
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
/// and independent business-layer & permission validation.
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
    let mut value = StrictJsonSeed {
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
                storage: None,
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
                Some(
                    "Ensure valid UTF-8 standard JSON without comments or trailing commas.".into(),
                ),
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

    let schema_errors: Vec<ValidationIssue> = COMPILED_SCHEMA
        .iter_errors(&value)
        .flat_map(|err| variant_issues(&err).unwrap_or_else(|| vec![schema_issue(&err)]))
        .collect();
    if !schema_errors.is_empty() {
        return Err(DomainError::validation(
            "plugin.json failed JSON Schema 2020-12 validation",
            schema_errors,
        ));
    }

    // Editor metadata is never resolved, fetched, persisted or hashed. Remove
    // it only after strict syntax, resource limits and schema validation.
    if let Some(object) = value.as_object_mut() {
        object.remove("$schema");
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

/// Derives minimum permissions required by a declarative action.
pub fn derive_action_permissions(action: &ActionSpec) -> Vec<Permission> {
    match action {
        ActionSpec::OpenUrl { url } => {
            let scheme = Url::parse(url)
                .map(|u| u.scheme().to_ascii_lowercase())
                .unwrap_or_else(|_| "https".to_string());
            vec![Permission::OpenUrl {
                schemes: vec![scheme],
            }]
        }
        ActionSpec::SearchTemplate { url_template, .. } => {
            let sample = url_template.replace("{query}", "test");
            let scheme = Url::parse(&sample)
                .map(|u| u.scheme().to_ascii_lowercase())
                .unwrap_or_else(|_| "https".to_string());
            vec![Permission::OpenUrl {
                schemes: vec![scheme],
            }]
        }
        ActionSpec::OpenPath { path } => vec![Permission::OpenPath {
            allowed_roots: vec![path.clone()],
        }],
        ActionSpec::LaunchApp { app_id, args, .. } => vec![Permission::LaunchApp {
            allowed_apps: vec![app_id.clone()],
            allowed_args: args.clone(),
        }],
        ActionSpec::WaitWindow { .. } => vec![Permission::WindowInspect],
        ActionSpec::Notify { .. } => vec![Permission::Notify],
        ActionSpec::ClipboardSet { .. } => vec![Permission::ClipboardWrite],
        ActionSpec::InvokeTarget { target_id, .. } => vec![Permission::GuiAutomation {
            target_ids: vec![target_id.clone()],
        }],
        ActionSpec::Delay { .. }
        | ActionSpec::PromptHandover { .. }
        | ActionSpec::RunPlugin { .. } => Vec::new(),
    }
}

/// Validates whether declared manifest permissions cover a specific action.
pub fn permissions_cover_action(
    declared: &[Permission],
    action: &ActionSpec,
) -> Result<(), String> {
    match action {
        ActionSpec::OpenUrl { url } => {
            let scheme = Url::parse(url)
                .map(|u| u.scheme().to_ascii_lowercase())
                .map_err(|e| format!("invalid url `{url}`: {e}"))?;
            let ok = declared.iter().any(|p| match p {
                Permission::OpenUrl { schemes } => {
                    schemes.iter().any(|s| s.eq_ignore_ascii_case(&scheme))
                }
                _ => false,
            });
            if !ok {
                return Err(format!(
                    "missing permission `open_url` allowing scheme `{scheme}`"
                ));
            }
        }
        ActionSpec::SearchTemplate { url_template, .. } => {
            let sample = url_template.replace("{query}", "test");
            let scheme = Url::parse(&sample)
                .map(|u| u.scheme().to_ascii_lowercase())
                .map_err(|e| format!("invalid url_template `{url_template}`: {e}"))?;
            let ok = declared.iter().any(|p| match p {
                Permission::OpenUrl { schemes } => {
                    schemes.iter().any(|s| s.eq_ignore_ascii_case(&scheme))
                }
                _ => false,
            });
            if !ok {
                return Err(format!(
                    "missing permission `open_url` allowing scheme `{scheme}` for search_template"
                ));
            }
        }
        ActionSpec::OpenPath { path } => {
            let ok = declared.iter().any(|p| match p {
                Permission::OpenPath { allowed_roots } => {
                    !allowed_roots.is_empty()
                        && allowed_roots
                            .iter()
                            .any(|root| path_within_root(path, root))
                }
                _ => false,
            });
            if !ok {
                return Err(format!(
                    "missing permission `open_path` with `allowed_roots` covering `{path}`"
                ));
            }
        }
        ActionSpec::LaunchApp { app_id, args, .. } => {
            let ok = declared.iter().any(|p| match p {
                Permission::LaunchApp {
                    allowed_apps,
                    allowed_args,
                } => allowed_args == args && allowed_apps.contains(app_id),
                _ => false,
            });
            if !ok {
                return Err(format!(
                    "missing permission `launch_app` allowing `{app_id}` with these exact arguments"
                ));
            }
        }
        ActionSpec::WaitWindow { .. } => {
            if !declared
                .iter()
                .any(|p| matches!(p, Permission::WindowInspect))
            {
                return Err("missing permission `window_inspect` for `wait_window`".into());
            }
        }
        ActionSpec::Notify { .. } => {
            if !declared.iter().any(|p| matches!(p, Permission::Notify)) {
                return Err("missing permission `notify` for `notify` action".into());
            }
        }
        ActionSpec::ClipboardSet { .. } => {
            if !declared
                .iter()
                .any(|p| matches!(p, Permission::ClipboardWrite))
            {
                return Err(
                    "missing permission `clipboard_write` for `clipboard_set` action".into(),
                );
            }
        }
        ActionSpec::InvokeTarget { target_id, .. } => {
            let ok = declared.iter().any(|p| match p {
                Permission::GuiAutomation { target_ids } => target_ids.contains(target_id),
                _ => false,
            });
            if !ok {
                return Err(format!(
                    "missing permission `gui_automation` allowing target `{target_id}`"
                ));
            }
        }
        ActionSpec::Delay { .. }
        | ActionSpec::PromptHandover { .. }
        | ActionSpec::RunPlugin { .. } => {}
    }
    Ok(())
}

/// Validates a concrete expanded URL (e.g. after `{query}` substitution) against allowed schemes.
pub fn validate_expanded_url(raw: &str, declared: &[Permission]) -> DomainResult<Url> {
    let mut issues = Vec::new();
    validate_url_syntax_and_scheme("$", raw, &mut issues);
    if !issues.is_empty() {
        return Err(DomainError::validation(
            "expanded URL failed validation",
            issues,
        ));
    }
    let parsed = Url::parse(raw).expect("validated above");
    let scheme = parsed.scheme().to_ascii_lowercase();
    let allowed = declared.iter().any(|p| match p {
        Permission::OpenUrl { schemes } => schemes.iter().any(|s| s.eq_ignore_ascii_case(&scheme)),
        _ => false,
    });
    if !allowed {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            format!("URL scheme `{scheme}` is not permitted by plugin permissions"),
        ));
    }
    Ok(parsed)
}

fn path_within_root(path: &str, root: &str) -> bool {
    // Check a Windows manifest consistently even in the offline macOS CLI.
    // Dispatch still resolves both paths on the actual filesystem.
    let normalize = |value: &str| {
        let value = value.replace('\\', "/");
        if windows_absolute(path) && windows_absolute(root) {
            value.to_lowercase()
        } else {
            value
        }
    };
    let norm_p = normalize(path);
    let norm_r = normalize(root);
    let r = norm_r.trim_end_matches('/');
    if r.is_empty() {
        return false;
    }
    norm_p == r || norm_p.starts_with(&format!("{r}/"))
}

/// Characters which can split a UI label or reorder adjacent approval fields.
pub fn is_unsafe_display_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// IDs become snapshot directories on both platforms. Windows device names
/// remain reserved with a file extension, even when the manifest is authored elsewhere.
pub fn portable_plugin_id(id: &str) -> bool {
    let stem = id.split('.').next().unwrap_or_default();
    (2..=64).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && !id.contains("..")
        && !id.ends_with('.')
        && id.bytes().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-')
        })
        && !matches!(stem, "con" | "prn" | "aux" | "nul")
        && !matches!(
            stem.as_bytes(),
            [b'c', b'o', b'm', b'1'..=b'9'] | [b'l', b'p', b't', b'1'..=b'9']
        )
}

/// Independent business-layer & permission consistency validation beyond JSON Schema syntax.
pub fn validate_manifest(manifest: &PluginManifest) -> DomainResult<()> {
    let mut issues = Vec::new();

    validate_identity(manifest, &mut issues);
    validate_runtime(manifest, &mut issues);
    validate_triggers(manifest, &mut issues);
    validate_actions(manifest, &mut issues);
    validate_runtime_permissions(manifest, &mut issues);

    if !issues.is_empty() {
        return Err(DomainError::validation(
            "plugin manifest failed business validation",
            issues,
        ));
    }

    Ok(())
}

fn validate_identity(manifest: &PluginManifest, issues: &mut Vec<ValidationIssue>) {
    if !portable_plugin_id(&manifest.id) {
        issues.push(ValidationIssue::new(
            "/id", "unsafe_plugin_id", "plugin id cannot be used as a snapshot directory",
            Some("Use 2–64 lowercase letters, digits, underscores, hyphens or single internal dots. Begin with a letter or digit and avoid Windows device names.".into()),
        ));
    }

    if manifest.name.trim().is_empty()
        || manifest.name.chars().count() > MAX_PLUGIN_NAME_CHARS
        || manifest.name.chars().any(is_unsafe_display_char)
    {
        issues.push(ValidationIssue::new(
            "/name",
            "unsafe_display_name",
            format!("plugin names must contain 1–{MAX_PLUGIN_NAME_CHARS} characters without line breaks, controls or bidi formatting"),
            None,
        ));
    }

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
}

fn validate_runtime(manifest: &PluginManifest, issues: &mut Vec<ValidationIssue>) {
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
            Some(entry) => validate_relative_path("/entry", entry, issues),
            None => issues.push(ValidationIssue::new(
                "/entry",
                "missing_entry",
                format!("runtime `{:?}` requires an `entry` path", manifest.runtime),
                Some("Provide a safe relative entry file path such as `dist/main.js`.".into()),
            )),
        },
    }
}

fn validate_triggers(manifest: &PluginManifest, issues: &mut Vec<ValidationIssue>) {
    // Alias metadata and prefixes reserve the same names as keywords.
    let bindings = manifest
        .triggers
        .iter()
        .filter_map(|trigger| match trigger {
            TriggerSpec::Keyword { keywords } | TriggerSpec::Prefix { keywords, .. } => {
                Some(keywords)
            }
            _ => None,
        })
        .flatten()
        .map(String::as_str)
        .chain(
            ["alias", "aliases"]
                .into_iter()
                .filter_map(|key| manifest.metadata.get(key))
                .flat_map(|value| value.split(','))
                .filter(|name| !name.trim().is_empty()),
        );
    if bindings
        .enumerate()
        .any(|(index, key)| index >= 16 || key.chars().count() > MAX_TRIGGER_KEYWORD_CHARS)
    {
        issues.push(ValidationIssue::new(
            "/triggers",
            "keyword_limit",
            format!("at most 16 keywords, prefixes and aliases combined, each at most {MAX_TRIGGER_KEYWORD_CHARS} characters"),
            Some("Reduce the total across triggers, metadata.alias and metadata.aliases.".into()),
        ));
    }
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
                if pattern.chars().count() > 256 {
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
}

fn validate_workflow(
    wf: &crate::WorkflowSpec,
    permissions: &[Permission],
    declared_targets: &HashSet<&str>,
    issues: &mut Vec<ValidationIssue>,
) {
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
            Some(format!(
                "Set max_duration_ms <= {MAX_WORKFLOW_DURATION_MS}."
            )),
        ));
    }
    validate_steps(wf, permissions, declared_targets, issues);
}

fn validate_steps(
    wf: &crate::WorkflowSpec,
    permissions: &[Permission],
    declared_targets: &HashSet<&str>,
    issues: &mut Vec<ValidationIssue>,
) {
    let mut seen_step_ids = HashSet::new();
    let mut mandatory_delay = 0_u64;
    let workflow_budget = wf.max_duration_ms.unwrap_or(MAX_WORKFLOW_DURATION_MS);
    for (idx, step) in wf.steps.iter().enumerate() {
        let base = format!("/workflow/steps/{idx}");
        if let ActionSpec::Delay { duration_ms } = step.action {
            // The executor checks the deadline before polling the action. A tie
            // also times out. Do not add mutually exclusive branches together.
            if duration_ms >= step.timeout_ms.unwrap_or(MAX_STEP_TIMEOUT_MS) {
                issues.push(ValidationIssue::new(
                    format!("{base}/action/duration_ms"),
                    "delay_exceeds_step_budget",
                    "delay must leave time before the step deadline",
                    Some("Reduce the delay or increase timeout_ms.".into()),
                ));
            }
            if step.when.is_none() {
                mandatory_delay = mandatory_delay.saturating_add(duration_ms);
            } else if duration_ms >= workflow_budget {
                issues.push(ValidationIssue::new(
                    format!("{base}/action/duration_ms"),
                    "delay_exceeds_workflow_budget",
                    "conditional delay must fit within the workflow deadline",
                    None,
                ));
            }
        }
        if !seen_step_ids.insert(step.id.as_str()) {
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
        if let Some(cond) = &step.when {
            match cond {
                StepCondition::StepSucceeded { step_id }
                | StepCondition::StepFailed { step_id }
                | StepCondition::StepSkipped { step_id } => {
                    if step_id == &step.id || !seen_step_ids.contains(step_id.as_str()) {
                        issues.push(ValidationIssue::new(
                            format!("{base}/when/step_id"),
                            "invalid_condition_step_ref",
                            format!(
                                "condition references unknown or non-preceding step `{step_id}`"
                            ),
                            Some(
                                "Reference the `id` of an earlier step in `workflow.steps`.".into(),
                            ),
                        ));
                    }
                }
                StepCondition::Platform { .. } => {}
            }
        }
        if let StepErrorPolicy::Retry { max_attempts } = step.on_error {
            if step.is_effective_irreversible() {
                issues.push(ValidationIssue::new(
                        format!("{base}/on_error"),
                        "irreversible_retry_forbidden",
                        "non-idempotent or irreversible workflow steps must not configure automatic retry",
                        Some("Use `stop`, `skip`, or `handover`; retry is only allowed on idempotent wait/delay steps.".into()),
                    ));
            } else if max_attempts == 0 || max_attempts > MAX_RETRY_ATTEMPTS {
                issues.push(ValidationIssue::new(
                    format!("{base}/on_error/retry/max_attempts"),
                    "retry_limit_exceeded",
                    format!("max_attempts must be between 1 and {MAX_RETRY_ATTEMPTS}"),
                    Some(format!("Set max_attempts <= {MAX_RETRY_ATTEMPTS}.")),
                ));
            }
        }
        validate_action(
            &format!("{base}/action"),
            &step.action,
            permissions,
            declared_targets,
            issues,
        );
    }
    if mandatory_delay >= workflow_budget {
        issues.push(ValidationIssue::new(
            "/workflow/max_duration_ms",
            "delay_exceeds_workflow_budget",
            "unconditional delays must leave time before the workflow deadline",
            Some("Reduce delays or increase max_duration_ms.".into()),
        ));
    }
}
fn validate_actions(manifest: &PluginManifest, issues: &mut Vec<ValidationIssue>) {
    let declared_targets: HashSet<&str> = manifest.targets.iter().map(|t| t.id.as_str()).collect();
    if let Some(action) = &manifest.action {
        validate_action(
            "/action",
            action,
            &manifest.permissions,
            &declared_targets,
            issues,
        );
    }

    if let Some(wf) = &manifest.workflow {
        validate_workflow(wf, &manifest.permissions, &declared_targets, issues);
    }
}

fn validate_runtime_permissions(manifest: &PluginManifest, issues: &mut Vec<ValidationIssue>) {
    for (index, grant) in manifest.permissions.iter().enumerate() {
        if let Permission::OpenUrl { schemes } = grant {
            for (i, scheme) in schemes.iter().enumerate() {
                if !matches!(
                    scheme.to_ascii_lowercase().as_str(),
                    "https" | "http" | "notes"
                ) {
                    issues.push(ValidationIssue::new(
                        format!("/permissions/{index}/schemes/{i}"),
                        "forbidden_url_scheme",
                        "unsupported URL scheme in open_url permission",
                        Some("Declare only https, http or notes.".into()),
                    ));
                }
            }
        }
    }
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
}

fn has_parent_segment(path: &str) -> bool {
    path.split(['/', '\\']).any(|part| part == "..")
}

fn validate_relative_path(path_ptr: &str, rel: &str, issues: &mut Vec<ValidationIssue>) {
    if rel.is_empty()
        || rel.contains('\0')
        || rel.starts_with('/')
        || rel.starts_with('\\')
        || has_parent_segment(rel)
        || rel.contains(':')
    {
        issues.push(ValidationIssue::new(
            path_ptr,
            "unsafe_relative_path",
            format!("path `{rel}` must be a safe relative path without traversal"),
            Some("Use a relative path inside the plugin directory, e.g. `dist/main.js`.".into()),
        ));
    }
}

pub(crate) fn windows_absolute(path: &str) -> bool {
    // Manifest validation must work offline on either platform. The host still
    // checks canonical paths and permission roots on the actual target OS.
    let windows_drive =
        matches!(path.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic());
    let windows_unc = path.strip_prefix(r"\\").is_some_and(|rest| {
        rest.split_once(['\\', '/'])
            .is_some_and(|(server, share)| !server.is_empty() && !share.is_empty())
    });
    windows_drive || windows_unc
}

fn validate_safe_target_path(path_ptr: &str, path: &str, issues: &mut Vec<ValidationIssue>) {
    if !path.starts_with('/') && !windows_absolute(path) {
        issues.push(ValidationIssue::new(
            path_ptr,
            "absolute_path_required",
            "open_path requires an absolute path. Home-directory expansion is unavailable.",
            Some("Use a full path within an approved root.".into()),
        ));
    }
    if path.trim().is_empty() || path.contains('\0') || has_parent_segment(path) {
        issues.push(ValidationIssue::new(
            path_ptr,
            "unsafe_target_path",
            format!("target path `{path}` is empty, contains NUL, or contains traversal `..`"),
            Some("Provide a clean canonical path without `..` segments.".into()),
        ));
    }
}

fn validate_action(
    base: &str,
    action: &ActionSpec,
    declared_permissions: &[Permission],
    declared_targets: &HashSet<&str>,
    issues: &mut Vec<ValidationIssue>,
) {
    match action {
        ActionSpec::OpenUrl { url } => {
            validate_url_syntax_and_scheme(&format!("{base}/url"), url, issues);
        }
        ActionSpec::SearchTemplate { url_template, .. } => {
            if !url_template.contains("{query}") {
                issues.push(ValidationIssue::new(
                    format!("{base}/url_template"),
                    "missing_query_placeholder",
                    "search_template url_template must contain `{query}` placeholder",
                    Some("Include `{query}` where the search term should be substituted.".into()),
                ));
            }
            let sample = url_template.replace("{query}", "dotools_test");
            validate_url_syntax_and_scheme(&format!("{base}/url_template"), &sample, issues);
        }
        ActionSpec::OpenPath { path } => {
            validate_safe_target_path(&format!("{base}/path"), path, issues);
        }
        ActionSpec::LaunchApp { app_id, args, .. } => {
            if args.iter().any(|arg| arg.chars().any(char::is_control)) {
                issues.push(ValidationIssue::new(
                    format!("{base}/args"),
                    "unsafe_arguments",
                    "launch arguments may not contain control characters",
                    None,
                ));
            }
            if app_id.trim().is_empty() || app_id.chars().any(char::is_control) {
                issues.push(ValidationIssue::new(
                    format!("{base}/app_id"),
                    "empty_app_id",
                    "launch_app requires non-empty `app_id` without control bytes",
                    Some("Specify an application identifier, bundle ID, or AUMID.".into()),
                ));
            }
        }
        ActionSpec::Delay { duration_ms } => {
            if *duration_ms == 0 || *duration_ms > MAX_STEP_TIMEOUT_MS {
                issues.push(ValidationIssue::new(
                    format!("{base}/duration_ms"),
                    "delay_too_long",
                    format!("delay {duration_ms}ms must be between 1 and {MAX_STEP_TIMEOUT_MS}ms"),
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
        ActionSpec::RunPlugin { .. } => {
            issues.push(ValidationIssue::new(
                base,
                "forbidden_manifest_action",
                "`run_plugin` is reserved for host UI actions and forbidden inside plugin manifests to prevent recursive or privilege-escalating calls",
                Some("Inline allowed declarative steps directly instead of invoking another plugin.".into()),
            ));
        }
        ActionSpec::InvokeTarget { target_id, action } => {
            if !declared_targets.contains(target_id.as_str()) {
                issues.push(ValidationIssue::new(
                    format!("{base}/target_id"),
                    "undeclared_target",
                    format!("target `{target_id}` is not declared in manifest `targets`"),
                    Some(
                        "Declare the logical target in top-level `targets` before referencing it."
                            .into(),
                    ),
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

    if let Err(reason) = permissions_cover_action(declared_permissions, action) {
        issues.push(ValidationIssue::new(
            base,
            "undeclared_permission",
            reason,
            Some(
                "Add the corresponding least-privilege entry into top-level `permissions`.".into(),
            ),
        ));
    }
}

fn validate_url_syntax_and_scheme(path: &str, raw: &str, issues: &mut Vec<ValidationIssue>) {
    match Url::parse(raw) {
        Ok(parsed) => {
            if !parsed.username().is_empty() || parsed.password().is_some() {
                issues.push(ValidationIssue::new(
                    path,
                    "url_credentials",
                    "URLs with user information are not permitted",
                    Some("Remove credentials from the URL.".into()),
                ));
            }
            let scheme = parsed.scheme().to_ascii_lowercase();
            // A registered handler can run code. Support only web URLs and the
            // established Notes search route, including after query expansion.
            let allowed_syntax = matches!(scheme.as_str(), "https" | "http")
                || (scheme == "notes"
                    && parsed.host_str() == Some("search")
                    && parsed.port().is_none());
            if !allowed_syntax {
                issues.push(ValidationIssue::new(
                    path,
                    "forbidden_url_scheme",
                    format!("URL scheme `{scheme}:` is forbidden in `open_url`"),
                    Some("Use https://, http:// or notes://search/ (use open_path for local documents).".into()),
                ));
            }
            if matches!(scheme.as_str(), "https" | "http") && parsed.host_str().is_none() {
                issues.push(ValidationIssue::new(
                    path,
                    "missing_url_host",
                    format!("URL `{raw}` must include a valid host"),
                    Some("Provide a full URL such as `https://example.com`.".into()),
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
/// Enforces `MAX_PLUGIN_JSON_BYTES` on the serialized output so persisted snapshots are always reloadable.
pub fn canonical_manifest_json_and_hash(
    manifest: &PluginManifest,
) -> DomainResult<(String, String)> {
    let canonical = serde_json::to_string_pretty(manifest).map_err(|e| {
        DomainError::new(
            ErrorCode::Internal,
            format!("failed to serialize canonical manifest: {e}"),
        )
    })?;
    if canonical.len() > MAX_PLUGIN_JSON_BYTES {
        return Err(DomainError::new(
            ErrorCode::PayloadTooLarge,
            format!(
                "canonicalized plugin.json size {} bytes exceeds maximum {} bytes",
                canonical.len(),
                MAX_PLUGIN_JSON_BYTES
            ),
        ));
    }
    let hash = sha256_hex(canonical.as_bytes());
    Ok((canonical, hash))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}
