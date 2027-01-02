//! Cross-platform one-click MCP client discovery, snippet generation, and atomic config installer.
//! Supports Codex, Claude Desktop, Cursor, and Claude Code on macOS and Windows.

mod backups;
pub mod identity;

use dotools_protocol::{DomainError, DomainResult, ErrorCode, sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use toml_edit::{Array, DocumentMut, Item, Table, Value as TomlValue, value as toml_value};
use uuid::Uuid;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpClientTarget {
    Codex,
    ClaudeDesktop,
    Cursor,
    ClaudeCode,
}

impl McpClientTarget {
    pub const ALL: [Self; 4] = [
        Self::Codex,
        Self::ClaudeDesktop,
        Self::Cursor,
        Self::ClaudeCode,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::ClaudeDesktop => "claude-desktop",
            Self::Cursor => "cursor",
            Self::ClaudeCode => "claude-code",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::ClaudeDesktop => "Claude Desktop",
            Self::Cursor => "Cursor",
            Self::ClaudeCode => "Claude Code",
        }
    }

    pub fn client_name(self) -> &'static str {
        self.id()
    }

    pub fn is_toml(self) -> bool {
        matches!(self, Self::Codex)
    }

    /// Resolves the canonical per-user config file path for the target AI client.
    /// Honors `CODEX_HOME` for Codex when set and non-empty.
    pub fn config_path(self) -> Option<PathBuf> {
        let home = dirs::home_dir()?;
        let config_dir = dirs::config_dir();
        let codex_home = std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Some(self.config_path_with_env(&home, config_dir.as_deref(), codex_home.as_deref()))
    }

    pub fn config_path_with_roots(self, home: &Path, config_dir: Option<&Path>) -> PathBuf {
        self.config_path_with_env(home, config_dir, None)
    }

    pub fn config_path_with_env(
        self,
        home: &Path,
        config_dir: Option<&Path>,
        codex_home: Option<&Path>,
    ) -> PathBuf {
        match self {
            Self::Codex => {
                let root = codex_home
                    .filter(|path| !path.as_os_str().is_empty())
                    // Canonicalize the working directory only. Resolving the
                    // override itself could hide symlinks from the safety check.
                    .map(|path| {
                        if path.has_root() {
                            path.to_path_buf()
                        } else {
                            crate::normalize_path_absolute(Path::new(".")).join(path)
                        }
                    })
                    .unwrap_or_else(|| home.join(".codex"));
                root.join("config.toml")
            }
            Self::ClaudeDesktop => {
                let base = config_dir.map(Path::to_path_buf).unwrap_or_else(|| {
                    if cfg!(target_os = "macos") {
                        home.join("Library").join("Application Support")
                    } else {
                        home.join(".config")
                    }
                });
                base.join("Claude").join("claude_desktop_config.json")
            }
            Self::Cursor => home.join(".cursor").join("mcp.json"),
            Self::ClaudeCode => home.join(".claude.json"),
        }
    }

    /// Returns the trusted base root above which OS-level symlinks (such as macOS `/var -> /private/var`)
    /// are expected, and below which every path component must be free of symlinks/reparse points.
    fn trusted_base_root(self, config: &Path) -> Option<PathBuf> {
        let home = dirs::home_dir()?;
        match self {
            Self::Codex => config
                .parent()?
                .parent()
                .map(Path::to_path_buf)
                .or(Some(home)),
            Self::ClaudeDesktop => dirs::config_dir().or_else(|| {
                Some(if cfg!(target_os = "macos") {
                    home.join("Library").join("Application Support")
                } else {
                    home.join(".config")
                })
            }),
            Self::Cursor | Self::ClaudeCode => Some(home),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpClientInstallState {
    /// The entry points to this executable and includes a valid identity slot.
    Configured,
    /// The executable changed or the entry lacks a valid identity slot.
    NeedsUpdate,
    /// A client config file exists without a usable DoTools entry.
    InstalledNotConfigured,
    /// No recognized client config file. A directory alone does not prove installation.
    NotDetected,
}

/// Read-only assessment. Actual writes still run all checks under the lock.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpConfigPreflight {
    Ready,
    UnsafePath,
    MoveApplication,
    ReadOnly,
    InvalidConfig,
    #[default]
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpClientStatus {
    pub target: McpClientTarget,
    pub display_name: String,
    pub config_path: String,
    pub binary_path: String,
    pub state: McpClientInstallState,
    #[serde(default)]
    pub directory_present: bool,
    #[serde(default)]
    pub client_found: bool,
    #[serde(default)]
    pub preflight: McpConfigPreflight,
    /// Distinguishes legacy configurations from executable-only changes.
    #[serde(default)]
    pub needs_identity_slot: bool,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpInstallOutcome {
    pub target: McpClientTarget,
    pub config_path: String,
    pub binary_path: String,
    pub backup_path: Option<String>,
    pub dry_run: bool,
    pub changed: bool,
    pub installed: bool,
    pub snippet: String,
}

/// Resolves the best path to the current `dotools` executable.
pub fn resolve_dotools_binary() -> DomainResult<PathBuf> {
    let exe = std::env::current_exe().map_err(|e| {
        DomainError::new(
            ErrorCode::Internal,
            format!("unable to resolve current dotools executable path: {e}"),
        )
    })?;
    Ok(crate::normalize_path_absolute(&exe))
}

/// Builds the CLI `args` list for a client's MCP server entry.
/// When `custom_data_dir` is provided (i.e. a non-default profile), `--data-dir <path>` is
/// prepended so the client always connects to the exact profile being configured.
pub fn build_mcp_args(target: McpClientTarget, custom_data_dir: Option<&Path>) -> Vec<String> {
    proxy_args(target, custom_data_dir, Uuid::new_v4())
}

// A slot identifies one installation, not a credential. Never use the
// caller-supplied client label as a vault key on its own.
fn proxy_args(target: McpClientTarget, custom_data_dir: Option<&Path>, slot: Uuid) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(dir) = custom_data_dir {
        let resolved = crate::normalize_path_absolute(dir);
        let dir_str = resolved.to_string_lossy().into_owned();
        if !dir_str.is_empty() {
            args.push("--data-dir".to_string());
            args.push(dir_str);
        }
    }
    args.push("mcp".to_string());
    args.push("--client-name".to_string());
    args.push(target.client_name().to_string());
    args.push("--auto-wake".to_string());
    args.push("--identity-slot".to_string());
    args.push(slot.to_string());
    args
}

/// Renders the copy-pasteable TOML or JSON config snippet for a target AI client.
pub fn render_snippet(
    target: McpClientTarget,
    binary_path: &Path,
    custom_data_dir: Option<&Path>,
) -> String {
    let bin = binary_path.to_string_lossy().into_owned();
    let args = build_mcp_args(target, custom_data_dir);
    match target {
        McpClientTarget::Codex => {
            let mut doc = DocumentMut::new();
            let mut mcp_servers = Table::new();
            mcp_servers.set_implicit(true);
            let mut dotools = Table::new();
            dotools.insert("command", toml_value(bin));
            dotools.insert("args", Item::Value(TomlValue::Array(make_toml_args(&args))));
            mcp_servers.insert("dotools", Item::Table(dotools));
            doc.insert("mcp_servers", Item::Table(mcp_servers));
            doc.to_string()
        }
        McpClientTarget::ClaudeDesktop | McpClientTarget::Cursor => {
            let obj = json!({
                "mcpServers": {
                    "dotools": {
                        "command": bin,
                        "args": args,
                    }
                }
            });
            serde_json::to_string_pretty(&obj).unwrap_or_default()
        }
        McpClientTarget::ClaudeCode => {
            let obj = json!({
                "mcpServers": {
                    "dotools": {
                        "type": "stdio",
                        "command": bin,
                        "args": args,
                    }
                }
            });
            serde_json::to_string_pretty(&obj).unwrap_or_default()
        }
    }
}

/// Inspects all supported AI clients on the local machine without modifying any files.
pub fn detect_all_clients(
    binary_path: &Path,
    custom_data_dir: Option<&Path>,
) -> Vec<McpClientStatus> {
    McpClientTarget::ALL
        .into_iter()
        .filter_map(|target| {
            let path = target.config_path()?;
            let mut status = detect_client_at_path(target, &path, binary_path, custom_data_dir);
            // Inspect known local executable locations only. Never run a client
            // or follow instructions from an untrusted configuration file.
            status.client_found = match target {
                McpClientTarget::ClaudeCode | McpClientTarget::Codex => {
                    let name = if target == McpClientTarget::Codex {
                        "codex"
                    } else {
                        "claude"
                    };
                    let binary = format!("{name}{}", std::env::consts::EXE_SUFFIX);
                    dirs::home_dir()
                        .is_some_and(|home| home.join(".local/bin").join(&binary).is_file())
                        || dirs::data_dir().is_some_and(|data| {
                            data.join("npm").join(format!("{name}.cmd")).is_file()
                        })
                }
                _ => false,
            };
            Some(status)
        })
        .collect()
}

pub fn detect_client_at_path(
    target: McpClientTarget,
    config_path: &Path,
    binary_path: &Path,
    custom_data_dir: Option<&Path>,
) -> McpClientStatus {
    // Validate before inspecting any config content. In particular, do not
    // read through a rejected junction while rendering the Settings page.
    let root = target.trusted_base_root(config_path);
    let safe = validate_safe_config_path(config_path, root.as_deref()).is_ok();
    let directory_present = safe
        && config_path.parent().is_some_and(|parent| {
            if target == McpClientTarget::ClaudeCode {
                parent.join(".claude").is_dir()
            } else {
                parent.is_dir()
            }
        });
    let mut entry = None;
    let preflight = if !safe {
        McpConfigPreflight::UnsafePath
    } else {
        let existed = config_path.is_file();
        let raw = if existed {
            fs::read_to_string(config_path)
        } else {
            Ok(String::new())
        };
        match raw {
            Err(_) => McpConfigPreflight::Unavailable,
            Ok(raw) => {
                entry = configured_entry(target, &raw);
                if !existed && config_path.exists() {
                    McpConfigPreflight::InvalidConfig
                } else if writable_config_permissions(config_path).is_err()
                    || config_path
                        .parent()
                        .and_then(|p| p.metadata().ok())
                        .is_some_and(|m| m.permissions().readonly() && !cfg!(windows))
                {
                    McpConfigPreflight::ReadOnly
                } else if prepare_install(
                    target,
                    config_path,
                    binary_path,
                    custom_data_dir,
                    existed,
                    &raw,
                    entry.is_some(),
                )
                .is_err()
                {
                    McpConfigPreflight::InvalidConfig
                } else {
                    McpConfigPreflight::Ready
                }
            }
        }
    };
    #[cfg(target_os = "macos")]
    let preflight = if check_install_location(binary_path).is_err() {
        McpConfigPreflight::MoveApplication
    } else {
        preflight
    };
    let state = if safe {
        inspect_install_state(target, config_path, binary_path, entry.as_ref())
    } else {
        McpClientInstallState::NotDetected
    };
    McpClientStatus {
        target,
        display_name: target.display_name().to_string(),
        config_path: config_path.to_string_lossy().into_owned(),
        binary_path: binary_path.to_string_lossy().into_owned(),
        state,
        directory_present,
        client_found: false,
        preflight,
        needs_identity_slot: entry.is_some_and(|entry| entry.slot.is_none()),
        snippet: render_snippet(target, binary_path, custom_data_dir),
    }
}

fn inspect_install_state(
    _target: McpClientTarget,
    config_path: &Path,
    binary_path: &Path,
    entry: Option<&ConfiguredEntry>,
) -> McpClientInstallState {
    if let Some(entry) = entry {
        let path = Path::new(&entry.command);
        return if entry.slot.is_some()
            && path.is_absolute()
            && path.is_file()
            && path.canonicalize().is_ok_and(|actual| {
                binary_path
                    .canonicalize()
                    .is_ok_and(|expected| actual == expected)
            }) {
            McpClientInstallState::Configured
        } else {
            McpClientInstallState::NeedsUpdate
        };
    }
    if config_path.is_file() {
        return McpClientInstallState::InstalledNotConfigured;
    }

    McpClientInstallState::NotDetected
}

struct ConfiguredEntry {
    command: String,
    slot: Option<Uuid>,
}

fn configured_entry(target: McpClientTarget, raw: &str) -> Option<ConfiguredEntry> {
    let (command, slot) = if target.is_toml() {
        let doc = raw.parse::<DocumentMut>().ok()?;
        let entry = doc
            .get("mcp_servers")?
            .as_table_like()?
            .get("dotools")?
            .as_table_like()?;
        let command = entry.get("command")?.as_str()?.to_owned();
        let slot = entry
            .get("args")
            .and_then(Item::as_array)
            .and_then(|args| identity_slot(args.iter().map(TomlValue::as_str)));
        (command, slot)
    } else {
        let val = serde_json::from_str::<Value>(raw).ok()?;
        let entry = val.get("mcpServers")?.get("dotools")?;
        let command = entry.get("command")?.as_str()?.to_owned();
        let slot = entry
            .get("args")
            .and_then(Value::as_array)
            .and_then(|args| identity_slot(args.iter().map(Value::as_str)));
        (command, slot)
    };
    (!command.trim().is_empty()).then_some(ConfiguredEntry { command, slot })
}

/// Actionable error for an executable running from a temporary macOS location.
pub const MCP_MOVE_TO_APPLICATIONS: &str =
    "Move DoTools.app to Applications and reopen it before configuring MCP";

#[cfg(any(target_os = "macos", test))]
fn check_install_location(binary_path: &Path) -> DomainResult<()> {
    if binary_path
        .components()
        .any(|part| part.as_os_str() == "AppTranslocation")
    {
        return Err(DomainError::new(
            ErrorCode::ValidationFailed,
            MCP_MOVE_TO_APPLICATIONS,
        ));
    }
    Ok(())
}

fn identity_slot<'a>(mut args: impl Iterator<Item = Option<&'a str>>) -> Option<Uuid> {
    // Match both CLI spellings, rejecting duplicate or malformed arguments.
    // Use the same UUID version check as HostClient::use_identity_slot.
    let mut slot = None;
    while let Some(arg) = args.next() {
        let arg = arg?;
        let raw = if arg == "--identity-slot" {
            args.next()??
        } else if let Some(value) = arg.strip_prefix("--identity-slot=") {
            value
        } else {
            continue;
        };
        let id = Uuid::parse_str(raw).ok()?;
        if slot.is_some() || id.get_version_num() != 4 {
            return None;
        }
        slot = Some(id);
    }
    slot
}

fn make_toml_args(args: &[String]) -> Array {
    let mut arr = Array::new();
    for a in args {
        arr.push(a.as_str());
    }
    arr
}

fn detect_crlf(raw: &str) -> bool {
    raw.contains("\r\n")
}

fn restore_line_endings(output: String, use_crlf: bool) -> String {
    if !use_crlf {
        return output;
    }
    output.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// Syntax-aware TOML upsert for Codex `config.toml`:
/// - Uses `toml_edit` to preserve comments, formatting, `[[skills.config]]` arrays,
///   quoted keys containing `#`/`.`, multiline strings, and CRLF line endings.
/// - Preserves user-managed security/config keys inside `[mcp_servers.dotools]`
///   (e.g. `enabled`, `disabled_tools`, `[mcp_servers.dotools.env]`).
/// - Handles dotted keys (`mcp_servers.dotools.command = "old"`) without creating duplicates.
/// - Fails closed on invalid TOML or non-table `mcp_servers` / `mcp_servers.dotools`.
fn upsert_codex_toml(
    existing: &str,
    binary_path: &Path,
    custom_data_dir: Option<&Path>,
    retained_slot: Option<Uuid>,
) -> DomainResult<(String, bool)> {
    let use_crlf = detect_crlf(existing);
    let mut doc: DocumentMut = existing.parse().map_err(|e| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            format!("existing Codex config.toml is invalid TOML (refusing to overwrite): {e}"),
        )
    })?;

    let bin = binary_path.to_string_lossy().into_owned();
    let slot = doc
        .get("mcp_servers")
        .and_then(Item::as_table_like)
        .and_then(|table| table.get("dotools"))
        .and_then(Item::as_table_like)
        .and_then(|table| table.get("args"))
        .and_then(Item::as_array)
        .and_then(|args| identity_slot(args.iter().map(TomlValue::as_str)))
        .or(retained_slot)
        .unwrap_or_else(Uuid::new_v4);
    let args = proxy_args(McpClientTarget::Codex, custom_data_dir, slot);

    if let Some(existing_servers) = doc.get("mcp_servers")
        && !existing_servers.is_table_like()
    {
        return Err(DomainError::new(
            ErrorCode::ValidationFailed,
            "existing `mcp_servers` in Codex config.toml is not a TOML table",
        ));
    }
    if doc.get("mcp_servers").is_none() {
        let mut servers = Table::new();
        servers.set_implicit(true);
        doc.insert("mcp_servers", Item::Table(servers));
    }

    let servers = doc
        .get_mut("mcp_servers")
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| {
            DomainError::new(
                ErrorCode::ValidationFailed,
                "failed to access `mcp_servers` table in Codex config.toml",
            )
        })?;

    if let Some(existing_dotools) = servers.get("dotools")
        && !existing_dotools.is_table_like()
    {
        return Err(DomainError::new(
            ErrorCode::ValidationFailed,
            "existing `mcp_servers.dotools` in Codex config.toml is not a TOML table",
        ));
    }

    if let Some(dotools_tbl) = servers.get_mut("dotools").and_then(Item::as_table_like_mut) {
        if dotools_tbl.contains_key("url")
            || dotools_tbl
                .get("type")
                .is_some_and(|v| v.as_str() != Some("stdio"))
        {
            return Err(DomainError::new(
                ErrorCode::ValidationFailed,
                "existing `[mcp_servers.dotools]` uses non-stdio transport (`url` / `type`); refusing to overwrite",
            ));
        }
        if dotools_tbl.get("command").and_then(Item::as_str) == Some(&bin)
            && dotools_tbl
                .get("args")
                .and_then(Item::as_array)
                .is_some_and(|values| {
                    values
                        .iter()
                        .map(TomlValue::as_str)
                        .eq(args.iter().map(|arg| Some(arg.as_str())))
                })
        {
            return Ok((existing.to_owned(), false));
        }
        // Update ONLY `command` and `args`, preserving all user-managed fields (`enabled`,
        // `disabled_tools`, `[mcp_servers.dotools.env]`, comments, etc.).
        for (key, mut item) in [
            ("command", toml_value(bin)),
            ("args", Item::Value(TomlValue::Array(make_toml_args(&args)))),
        ] {
            // Mutate in place to preserve key decoration (including leading comments).
            if let Some(current) = dotools_tbl.get_mut(key) {
                if let (Some(old), Some(new)) = (current.as_value(), item.as_value_mut()) {
                    *new.decor_mut() = old.decor().clone();
                }
                *current = item;
            } else {
                dotools_tbl.insert(key, item);
            }
        }
    } else {
        let mut dotools = Table::new();
        dotools.insert("command", toml_value(bin));
        dotools.insert("args", Item::Value(TomlValue::Array(make_toml_args(&args))));
        servers.insert("dotools", Item::Table(dotools));
    }

    let rendered = restore_line_endings(doc.to_string(), use_crlf);
    // Validate the resulting document parses back cleanly before replacing on disk.
    let _: DocumentMut = rendered.parse().map_err(|e| {
        DomainError::new(
            ErrorCode::Internal,
            format!("generated Codex config.toml failed validation: {e}"),
        )
    })?;
    let changed = rendered != existing;
    Ok((rendered, changed))
}

/// Syntax-aware TOML removal of `mcp_servers.dotools` (including dotted keys and noncontiguous
/// nested subtables like `[mcp_servers.dotools.env]`), preserving all other tables and comments.
fn remove_codex_toml(existing: &str) -> DomainResult<(String, bool)> {
    let use_crlf = detect_crlf(existing);
    let mut doc: DocumentMut = existing.parse().map_err(|e| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            format!("existing Codex config.toml is invalid TOML (refusing to overwrite): {e}"),
        )
    })?;

    let removed =
        if let Some(servers) = doc.get_mut("mcp_servers").and_then(Item::as_table_like_mut) {
            servers.remove("dotools").is_some()
        } else {
            false
        };

    if !removed {
        return Ok((existing.to_string(), false));
    }

    let rendered = restore_line_endings(doc.to_string(), use_crlf);
    let _: DocumentMut = rendered.parse().map_err(|e| {
        DomainError::new(
            ErrorCode::Internal,
            format!("updated Codex config.toml failed validation: {e}"),
        )
    })?;
    let changed = rendered != existing;
    Ok((rendered, changed))
}

fn parse_json_root_strict(
    existing: &str,
    existed_on_disk: bool,
) -> DomainResult<Map<String, Value>> {
    if !existed_on_disk || existing.is_empty() {
        return Ok(Map::new());
    }
    // Fail closed on non-empty whitespace-only or malformed JSON files.
    let parsed: Value = serde_json::from_str(existing).map_err(|e| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            format!("existing JSON config is invalid (refusing to overwrite): {e}"),
        )
    })?;
    match parsed {
        Value::Object(map) => Ok(map),
        _ => Err(DomainError::new(
            ErrorCode::ValidationFailed,
            "existing JSON config root must be a JSON object",
        )),
    }
}

fn upsert_json_config(
    target: McpClientTarget,
    existing: &str,
    existed_on_disk: bool,
    binary_path: &Path,
    custom_data_dir: Option<&Path>,
    retained_slot: Option<Uuid>,
) -> DomainResult<(String, bool)> {
    let use_crlf = detect_crlf(existing);
    let mut root = parse_json_root_strict(existing, existed_on_disk)?;

    let servers_val = root
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let servers = servers_val.as_object_mut().ok_or_else(|| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            "existing `mcpServers` field is not a JSON object",
        )
    })?;

    let entry_val = servers
        .entry("dotools".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let entry = entry_val.as_object_mut().ok_or_else(|| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            "existing `mcpServers.dotools` entry is not a JSON object",
        )
    })?;
    if entry.contains_key("url")
        || entry
            .get("type")
            .is_some_and(|v| v.as_str() != Some("stdio"))
    {
        return Err(DomainError::new(
            ErrorCode::ValidationFailed,
            "existing `mcpServers.dotools` uses non-stdio transport (`url` / `type`); refusing to overwrite",
        ));
    }

    // Update ONLY DoTools transport fields while preserving user-managed fields (`env`, `disabled`, etc.).
    let bin = binary_path.to_string_lossy().into_owned();
    let slot = entry
        .get("args")
        .and_then(Value::as_array)
        .and_then(|args| identity_slot(args.iter().map(Value::as_str)))
        .or(retained_slot)
        .unwrap_or_else(Uuid::new_v4);
    let args = proxy_args(target, custom_data_dir, slot);
    if entry.get("command").and_then(Value::as_str) == Some(&bin)
        && entry.get("args") == Some(&json!(args))
        && (target != McpClientTarget::ClaudeCode || entry.contains_key("type"))
    {
        return Ok((existing.to_owned(), false));
    }
    if target == McpClientTarget::ClaudeCode {
        entry.insert("type".to_string(), Value::String("stdio".to_string()));
    }
    entry.insert("command".to_string(), Value::String(bin));
    entry.insert(
        "args".to_string(),
        Value::Array(args.into_iter().map(Value::String).collect()),
    );

    let mut rendered = serde_json::to_string_pretty(&Value::Object(root)).map_err(|e| {
        DomainError::new(
            ErrorCode::Internal,
            format!("failed to serialize MCP JSON config: {e}"),
        )
    })?;
    rendered.push('\n');
    let rendered = restore_line_endings(rendered, use_crlf);
    let changed = rendered != existing;
    Ok((rendered, changed))
}

fn remove_json_config(existing: &str, existed_on_disk: bool) -> DomainResult<(String, bool)> {
    if !existed_on_disk || existing.is_empty() {
        return Ok((existing.to_string(), false));
    }
    let use_crlf = detect_crlf(existing);
    let mut root = parse_json_root_strict(existing, existed_on_disk)?;
    let removed = root
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .is_some_and(|servers| servers.remove("dotools").is_some());
    if !removed {
        return Ok((existing.to_string(), false));
    }
    let mut rendered = serde_json::to_string_pretty(&Value::Object(root)).map_err(|e| {
        DomainError::new(
            ErrorCode::Internal,
            format!("failed to serialize MCP JSON config: {e}"),
        )
    })?;
    rendered.push('\n');
    let rendered = restore_line_endings(rendered, use_crlf);
    let changed = rendered != existing;
    Ok((rendered, changed))
}

/// Atomically installs or updates DoTools MCP configuration for the target AI client.
pub fn install_client_config(
    target: McpClientTarget,
    binary_path: &Path,
    custom_data_dir: Option<&Path>,
    dry_run: bool,
) -> DomainResult<McpInstallOutcome> {
    let config_path = target.config_path().ok_or_else(|| {
        DomainError::new(
            ErrorCode::StorageError,
            format!(
                "unable to resolve config path for {}",
                target.display_name()
            ),
        )
    })?;
    let base_root = target.trusted_base_root(&config_path);
    install_client_config_at_path_with_root(
        target,
        &config_path,
        base_root.as_deref(),
        binary_path,
        custom_data_dir,
        dry_run,
    )
}

pub fn install_client_config_at_path(
    target: McpClientTarget,
    config_path: &Path,
    binary_path: &Path,
    custom_data_dir: Option<&Path>,
    dry_run: bool,
) -> DomainResult<McpInstallOutcome> {
    let base_root = config_path.parent().and_then(Path::parent);
    install_client_config_at_path_with_root(
        target,
        config_path,
        base_root,
        binary_path,
        custom_data_dir,
        dry_run,
    )
}

// Use the same parser, merge rules and retained-slot checks for the
// settings dry-run and the locked, revalidated write. Detection writes no
// test files and never opens the system credential store.
fn prepare_install(
    target: McpClientTarget,
    config_path: &Path,
    binary_path: &Path,
    custom_data_dir: Option<&Path>,
    existed: bool,
    existing: &str,
    currently_installed: bool,
) -> DomainResult<(String, bool)> {
    let retained = if currently_installed {
        None
    } else {
        backups::Installation::read(config_path)?.retained(target, custom_data_dir)
    };
    if target.is_toml() {
        upsert_codex_toml(existing, binary_path, custom_data_dir, retained)
    } else {
        upsert_json_config(
            target,
            existing,
            existed,
            binary_path,
            custom_data_dir,
            retained,
        )
    }
}

fn install_client_config_at_path_with_root(
    target: McpClientTarget,
    config_path: &Path,
    trusted_base_root: Option<&Path>,
    binary_path: &Path,
    custom_data_dir: Option<&Path>,
    dry_run: bool,
) -> DomainResult<McpInstallOutcome> {
    #[cfg(target_os = "macos")]
    check_install_location(binary_path)?;
    let _tx_lock = acquire_config_lock(config_path)?;
    retry_config_edit(|| {
        validate_safe_config_path(config_path, trusted_base_root)?;

        let existed = reject_symlink_or_reparse(config_path)?.is_some();
        let existing = if existed {
            fs::read_to_string(config_path).map_err(|e| {
                DomainError::new(
                    ErrorCode::StorageError,
                    format!("failed to read {}: {e}", config_path.display()),
                )
            })?
        } else {
            String::new()
        };

        let currently_installed = configured_entry(target, &existing).is_some();
        let (updated, changed) = prepare_install(
            target,
            config_path,
            binary_path,
            custom_data_dir,
            existed,
            &existing,
            currently_installed,
        )?;

        if changed {
            writable_config_permissions(config_path)?;
        }
        let snippet = render_snippet(target, binary_path, custom_data_dir);
        if dry_run || !changed {
            return Ok(McpInstallOutcome {
                target,
                config_path: config_path.to_string_lossy().into_owned(),
                binary_path: binary_path.to_string_lossy().into_owned(),
                backup_path: None,
                dry_run,
                changed,
                installed: if dry_run { currently_installed } else { true },
                snippet,
            });
        }

        let backup_path = write_config_atomically(
            config_path,
            trusted_base_root,
            existed,
            existing.as_bytes(),
            updated.as_bytes(),
        )?;
        Ok(McpInstallOutcome {
            target,
            config_path: config_path.to_string_lossy().into_owned(),
            binary_path: binary_path.to_string_lossy().into_owned(),
            backup_path: backup_path.map(|p| p.to_string_lossy().into_owned()),
            dry_run: false,
            changed: true,
            installed: true,
            snippet,
        })
    })
}

/// Atomically removes ONLY the `dotools` entry from the target AI client config.
pub fn uninstall_client_config(
    target: McpClientTarget,
    binary_path: &Path,
    custom_data_dir: Option<&Path>,
    dry_run: bool,
) -> DomainResult<McpInstallOutcome> {
    uninstall_client_config_with_options(
        target,
        binary_path,
        custom_data_dir,
        dry_run,
        McpRemovalOptions::default(),
    )
}

#[derive(Debug, Clone, Copy, Default)]
pub struct McpRemovalOptions {
    pub delete_backups: bool,
    pub forget_identity: bool,
}

pub fn uninstall_client_config_with_options(
    target: McpClientTarget,
    binary_path: &Path,
    custom_data_dir: Option<&Path>,
    dry_run: bool,
    options: McpRemovalOptions,
) -> DomainResult<McpInstallOutcome> {
    let config_path = target.config_path().ok_or_else(|| {
        DomainError::new(
            ErrorCode::StorageError,
            format!(
                "unable to resolve config path for {}",
                target.display_name()
            ),
        )
    })?;
    let base_root = target.trusted_base_root(&config_path);
    uninstall_client_config_at_path_with_root(
        target,
        &config_path,
        base_root.as_deref(),
        binary_path,
        custom_data_dir,
        dry_run,
        options,
    )
}

pub fn uninstall_client_config_at_path(
    target: McpClientTarget,
    config_path: &Path,
    binary_path: &Path,
    custom_data_dir: Option<&Path>,
    dry_run: bool,
) -> DomainResult<McpInstallOutcome> {
    let base_root = config_path.parent().and_then(Path::parent);
    uninstall_client_config_at_path_with_root(
        target,
        config_path,
        base_root,
        binary_path,
        custom_data_dir,
        dry_run,
        McpRemovalOptions::default(),
    )
}

fn uninstall_client_config_at_path_with_root(
    target: McpClientTarget,
    config_path: &Path,
    trusted_base_root: Option<&Path>,
    binary_path: &Path,
    custom_data_dir: Option<&Path>,
    dry_run: bool,
    options: McpRemovalOptions,
) -> DomainResult<McpInstallOutcome> {
    let _tx_lock = acquire_config_lock(config_path)?;
    let mut requested_slot = None;
    let mut outcome = retry_config_edit(|| {
        validate_safe_config_path(config_path, trusted_base_root)?;

        let snippet = render_snippet(target, binary_path, custom_data_dir);
        if reject_symlink_or_reparse(config_path)?.is_none() {
            return Ok(McpInstallOutcome {
                target,
                config_path: config_path.to_string_lossy().into_owned(),
                binary_path: binary_path.to_string_lossy().into_owned(),
                backup_path: None,
                dry_run,
                changed: false,
                installed: false,
                snippet,
            });
        }

        let existing = fs::read_to_string(config_path).map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("failed to read {}: {e}", config_path.display()),
            )
        })?;

        let configured = configured_entry(target, &existing);
        let currently_installed = configured.is_some();

        let (updated, changed) = if target.is_toml() {
            remove_codex_toml(&existing)?
        } else {
            remove_json_config(&existing, true)?
        };

        if dry_run || !changed {
            return Ok(McpInstallOutcome {
                target,
                config_path: config_path.to_string_lossy().into_owned(),
                binary_path: binary_path.to_string_lossy().into_owned(),
                backup_path: None,
                dry_run,
                changed,
                installed: if dry_run { currently_installed } else { false },
                snippet,
            });
        }

        let slot = configured.and_then(|entry| entry.slot);
        if options.forget_identity && *requested_slot.get_or_insert(slot) != slot {
            // A retry after a concurrent config edit cannot authorize another slot.
            return Err(DomainError::new(
                ErrorCode::RevisionConflict,
                "The configured MCP identity changed. Review the connection and retry.",
            ));
        }
        if let Some(slot) = slot {
            writable_config_permissions(config_path)?;
            let mut history = backups::Installation::read(config_path)?;
            check_snapshot(config_path, Some(existing.as_bytes()))?;
            if options.forget_identity {
                // Refuse to remove the connection on vault denial. Only the
                // current configured reference may select a credential to erase.
                history.remember(target, custom_data_dir, None)?;
                check_snapshot(config_path, Some(existing.as_bytes()))?;
                identity::forget(slot)?;
            } else {
                history.remember(target, custom_data_dir, Some(slot))?;
            }
        }
        let backup_path = write_config_atomically(
            config_path,
            trusted_base_root,
            true,
            existing.as_bytes(),
            updated.as_bytes(),
        )?;
        Ok(McpInstallOutcome {
            target,
            config_path: config_path.to_string_lossy().into_owned(),
            binary_path: binary_path.to_string_lossy().into_owned(),
            backup_path: backup_path.map(|p| p.to_string_lossy().into_owned()),
            dry_run: false,
            changed: true,
            installed: false,
            snippet,
        })
    })?;
    if !dry_run && options.delete_backups {
        validate_safe_config_path(config_path, trusted_base_root)?;
        let mut history = backups::Installation::read(config_path)?;
        if history.exists() {
            history.prune(true)?;
            outcome.backup_path = None;
        }
    }
    Ok(outcome)
}

/// Guards a single config path against both intra-process threads and separate processes.
struct ConfigPathLock {
    key: PathBuf,
    _os_file: File,
}

impl Drop for ConfigPathLock {
    fn drop(&mut self) {
        let (lock, cvar) = in_process_locks();
        if let Ok(mut held) = lock.lock() {
            held.remove(&self.key);
            cvar.notify_all();
        }
    }
}

fn in_process_locks() -> &'static (Mutex<HashSet<PathBuf>>, Condvar) {
    static LOCKS: OnceLock<(Mutex<HashSet<PathBuf>>, Condvar)> = OnceLock::new();
    LOCKS.get_or_init(|| (Mutex::new(HashSet::new()), Condvar::new()))
}

fn canonical_lock_key(path: &Path) -> PathBuf {
    crate::normalize_path_absolute(path)
}

fn acquire_config_lock(config_path: &Path) -> DomainResult<ConfigPathLock> {
    let key = canonical_lock_key(config_path);
    let (lock, cvar) = in_process_locks();
    let mut held = lock
        .lock()
        .map_err(|_| DomainError::new(ErrorCode::Internal, "config lock set poisoned"))?;
    while !held.insert(key.clone()) {
        held = cvar
            .wait(held)
            .map_err(|_| DomainError::new(ErrorCode::Internal, "config lock condvar poisoned"))?;
    }
    drop(held);

    // Release the in-process lock key automatically if cross-process lock acquisition fails.
    struct ReleaseOnErr(Option<PathBuf>);
    impl Drop for ReleaseOnErr {
        fn drop(&mut self) {
            if let Some(k) = self.0.take() {
                let (lock, cvar) = in_process_locks();
                if let Ok(mut held) = lock.lock() {
                    held.remove(&k);
                    cvar.notify_all();
                }
            }
        }
    }
    let mut guard = ReleaseOnErr(Some(key.clone()));

    // Fail closed if the per-user cross-process lock cannot be acquired.
    let lock_root = dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("dotools")
        .join("mcp-locks");
    fs::create_dir_all(&lock_root).map_err(|e| {
        DomainError::new(
            ErrorCode::StorageError,
            format!(
                "failed to create MCP config lock directory {}: {e}",
                lock_root.display()
            ),
        )
    })?;
    reject_symlink_or_reparse(&lock_root)?;
    let hash = sha256_hex(key.to_string_lossy().as_bytes());
    let lock_path = lock_root.join(format!("{}.lock", &hash[..24]));
    reject_symlink_or_reparse(&lock_path)?;

    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
        opts.custom_flags(libc_o_nofollow());
    }
    let file = opts.open(&lock_path).map_err(|e| {
        DomainError::new(
            ErrorCode::StorageError,
            format!(
                "failed to open MCP config lockfile {}: {e}",
                lock_path.display()
            ),
        )
    })?;
    file.lock().map_err(|e| {
        DomainError::new(
            ErrorCode::StorageError,
            format!(
                "failed to acquire cross-process lock {}: {e}",
                lock_path.display()
            ),
        )
    })?;

    guard.0 = None;
    Ok(ConfigPathLock {
        key,
        _os_file: file,
    })
}

#[cfg(unix)]
fn libc_o_nofollow() -> i32 {
    #[cfg(target_os = "macos")]
    {
        0x0100 // O_NOFOLLOW on macOS / BSD
    }
    #[cfg(not(target_os = "macos"))]
    {
        0x20000 // O_NOFOLLOW on Linux x86_64/aarch64
    }
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Rejects symlinks, Windows reparse points, and unreadable metadata (fail-closed).
fn reject_symlink_or_reparse(path: &Path) -> DomainResult<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) {
                return Err(DomainError::new(
                    ErrorCode::PermissionDenied,
                    format!(
                        "refusing to operate on symbolic link / reparse point: {}",
                        path.display()
                    ),
                ));
            }
            Ok(Some(meta))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(DomainError::new(
            ErrorCode::PermissionDenied,
            format!("unable to inspect metadata for {}: {e}", path.display()),
        )),
    }
}

/// Validates that the target config file, its backup path, and all path components below
/// `trusted_base_root` (or the immediate parent if no base root is provided) are free of
/// symlinks / Windows reparse points and `..` traversal components.
fn validate_safe_config_path(target: &Path, trusted_base_root: Option<&Path>) -> DomainResult<()> {
    if target
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            format!("refusing path with parent traversal: {}", target.display()),
        ));
    }

    // Check every path component strictly below `trusted_base_root` (so OS root symlinks like
    // macOS `/var -> /private/var` are allowed while symlinked `.codex` / `Claude` / `.cursor`
    // directories are rejected).
    if let Some(base) = trusted_base_root
        && let Ok(rel) = target.strip_prefix(base)
    {
        let mut cur = base.to_path_buf();
        for comp in rel.components() {
            cur.push(comp);
            reject_symlink_or_reparse(&cur)?;
        }
    } else {
        if let Some(parent) = target.parent() {
            reject_symlink_or_reparse(parent)?;
        }
        reject_symlink_or_reparse(target)?;
    }

    let backup = backup_path_for(target);
    reject_symlink_or_reparse(&backup)?;
    Ok(())
}

fn backup_path_for(target: &Path) -> PathBuf {
    let fname = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    target.with_file_name(format!("{fname}.dotools.bak"))
}

#[cfg(windows)]
fn create_private_file_windows(path: &Path) -> std::io::Result<File> {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::os::windows::io::{FromRawHandle, RawHandle};
    use std::ptr::null_mut;
    use widestring::U16CString;
    use windows_sys::Win32::{
        Foundation::{INVALID_HANDLE_VALUE, LocalFree},
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::{
            CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_GENERIC_WRITE,
        },
    };

    let owner_sid = crate::windows::process_user_sid(std::process::id())?;
    let sddl = U16CString::from_str(format!("D:P(A;;FA;;;{owner_sid})"))
        .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "invalid owner SID"))?;
    let path_w = U16CString::from_os_str(path)
        .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "temp path contains NUL"))?;

    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: sddl is NUL-terminated and sd is a writable descriptor out parameter.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        )
    };
    if ok == 0 || sd.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    struct LocalFreeGuard(*mut c_void);
    impl Drop for LocalFreeGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: This guard uniquely owns a descriptor allocated by the conversion API.
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }
    let _sd_guard = LocalFreeGuard(sd);

    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    // SAFETY: path_w and the descriptor in sa stay live through the synchronous call.
    let handle = unsafe {
        CreateFileW(
            path_w.as_ptr(),
            FILE_GENERIC_WRITE,
            0,
            &sa,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // `CreateFileW` transfers handle ownership; `File` closes it on drop.
    // SAFETY: The checked, non-null handle is owned exclusively by this new File.
    Ok(unsafe { File::from_raw_handle(handle as RawHandle) })
}

fn create_unique_temp_file(
    parent: &Path,
    stem: &str,
    existing_perms: Option<&fs::Permissions>,
) -> DomainResult<(PathBuf, File)> {
    #[cfg(not(unix))]
    let _ = existing_perms;
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{stem}.dotools.{pid}.{seq}.tmp"));

        #[cfg(windows)]
        let open_res = create_private_file_windows(&candidate);

        #[cfg(not(windows))]
        let open_res = {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
                let mode = existing_perms.map(|p| p.mode() & 0o777).unwrap_or(0o600);
                opts.mode(mode);
                opts.custom_flags(libc_o_nofollow());
            }
            opts.open(&candidate)
        };

        match open_res {
            Ok(file) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = existing_perms.map(|p| p.mode() & 0o777).unwrap_or(0o600);
                    // Explicitly apply mode so process umask never weakens permissions.
                    let _ = file.set_permissions(fs::Permissions::from_mode(mode));
                }
                return Ok((candidate, file));
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(DomainError::new(
                    ErrorCode::StorageError,
                    format!("failed to create temp file {}: {e}", candidate.display()),
                ));
            }
        }
    }
    Err(DomainError::new(
        ErrorCode::StorageError,
        "failed to allocate unique temporary config filename",
    ))
}

#[cfg(windows)]
fn replace_existing_file_preserving_acl(
    tmp_path: &Path,
    dest: &Path,
    backup_path: Option<&Path>,
) -> std::io::Result<()> {
    use std::ptr::null;
    use widestring::U16CString;
    use windows_sys::Win32::{
        Foundation::ERROR_UNABLE_TO_MOVE_REPLACEMENT_2,
        Storage::FileSystem::{REPLACEFILE_WRITE_THROUGH, ReplaceFileW},
    };

    let dest_w = U16CString::from_os_str(dest).map_err(|_| {
        std::io::Error::new(ErrorKind::InvalidInput, "destination path contains NUL")
    })?;
    let tmp_w = U16CString::from_os_str(tmp_path)
        .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "temp path contains NUL"))?;
    let bak_w = backup_path
        .map(|p| {
            U16CString::from_os_str(p).map_err(|_| {
                std::io::Error::new(ErrorKind::InvalidInput, "backup path contains NUL")
            })
        })
        .transpose()?;
    let bak_ptr = bak_w.as_ref().map_or(null(), |s| s.as_ptr());
    // When `backup_path` is supplied, `ReplaceFileW` moves the original `dest` (keeping its
    // existing NTFS DACL) to `backup_path` and copies `dest`'s DACL/attributes onto `tmp_path`.
    // SAFETY: The UTF-16 paths outlive this call. The optional backup pointer may be null.
    let ok = unsafe {
        ReplaceFileW(
            dest_w.as_ptr(),
            tmp_w.as_ptr(),
            bak_ptr,
            REPLACEFILE_WRITE_THROUGH,
            null(),
            null(),
        )
    };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        // Error 1177 (`ERROR_UNABLE_TO_MOVE_REPLACEMENT_2`) means `dest` was already moved to
        // `backup_path` while `tmp_path` could not be moved into `dest`. Retry restoring `dest`
        // from `backup_path` on transient sharing violations, and explicitly surface the backup
        // path if restoration still fails.
        if err.raw_os_error() == Some(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2 as i32)
            && let Some(bak) = backup_path
        {
            let mut last_restore_err = None;
            for delay_ms in [0u64, 15, 30, 60, 120] {
                if delay_ms > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                }
                match fs::rename(bak, dest) {
                    Ok(()) => {
                        last_restore_err = None;
                        break;
                    }
                    Err(e) => last_restore_err = Some(e),
                }
            }
            if let Some(restore_err) = last_restore_err {
                return Err(std::io::Error::new(
                    err.kind(),
                    format!(
                        "ReplaceFileW failed ({err}) and automatic rollback from backup {} to {} failed ({restore_err}); original config is preserved at {}",
                        bak.display(),
                        dest.display(),
                        bak.display()
                    ),
                ));
            }
        }
        Err(err)
    } else {
        Ok(())
    }
}

// Our lock serializes DoTools writers. The client may still save its own configuration.
fn retry_config_edit<T>(mut edit: impl FnMut() -> DomainResult<T>) -> DomainResult<T> {
    for _ in 0..2 {
        match edit() {
            Err(e) if e.code == ErrorCode::RevisionConflict => continue,
            result => return result,
        }
    }
    edit()
}

fn check_snapshot(path: &Path, expected: Option<&[u8]>) -> DomainResult<()> {
    let present = reject_symlink_or_reparse(path)?.is_some();
    if present == expected.is_some()
        && expected.is_none_or(|bytes| fs::read(path).is_ok_and(|current| current == bytes))
    {
        return Ok(());
    }
    Err(DomainError::new(
        ErrorCode::RevisionConflict,
        format!(
            "{} changed during setup. Pause client edits, then retry.",
            path.display()
        ),
    ))
}

fn write_and_replace_atomically(
    dest: &Path,
    expected: Option<&[u8]>,
    windows_backup: Option<&Path>,
    bytes: &[u8],
    existing_perms: Option<&fs::Permissions>,
) -> DomainResult<()> {
    let parent = dest.parent().ok_or_else(|| {
        DomainError::new(
            ErrorCode::StorageError,
            "config path has no parent directory",
        )
    })?;
    let stem = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");

    let (tmp_path, mut tmp_file) = create_unique_temp_file(parent, stem, existing_perms)?;

    let write_res = (|| -> std::io::Result<()> {
        tmp_file.write_all(bytes)?;
        tmp_file.sync_all()?;
        Ok(())
    })();
    drop(tmp_file);

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(DomainError::new(
            ErrorCode::StorageError,
            format!("failed to write temp config {}: {e}", tmp_path.display()),
        ));
    }

    // Re-read after flushing the temporary file, immediately before replacement.
    if let Err(err) = check_snapshot(dest, expected) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    #[cfg(windows)]
    let replace_res = if expected.is_some() {
        replace_existing_file_preserving_acl(&tmp_path, dest, windows_backup)
    } else {
        // MoveFileW has no overwrite flag, even if a concurrent writer wins the race.
        use std::os::windows::ffi::OsStrExt;
        let wide = |p: &Path| {
            p.as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>()
        };
        let (from, to) = (wide(&tmp_path), wide(dest));
        // SAFETY: Both paths are NUL-terminated and remain live for the call.
        if unsafe { windows_sys::Win32::Storage::FileSystem::MoveFileW(from.as_ptr(), to.as_ptr()) }
            == 0
        {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    #[cfg(not(windows))]
    let replace_res = {
        let _ = windows_backup;
        if expected.is_some() {
            fs::rename(&tmp_path, dest)
        } else {
            // Publish without clobbering a file created after the snapshot check.
            let res = fs::hard_link(&tmp_path, dest);
            let _ = fs::remove_file(&tmp_path);
            res
        }
    };

    if let Err(e) = replace_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(DomainError::new(
            ErrorCode::StorageError,
            format!(
                "failed to atomically replace {} with {}: {e}",
                dest.display(),
                tmp_path.display()
            ),
        ));
    }
    Ok(())
}

/// Atomically writes `updated_bytes` to `target`:
/// 1. Validates parent/target/backup are free of symlinks/reparse points.
/// 2. Preserves existing file permissions (Unix mode or Windows NTFS ACL via `ReplaceFileW`).
/// 3. If `target` existed (even 0 bytes), writes a fresh backup preserving the original ACL/mode.
/// 4. Atomically replaces `target` via a unique temp file + `sync_all` + atomic replacement.
fn writable_config_permissions(target: &Path) -> DomainResult<Option<fs::Permissions>> {
    let existing_perms = reject_symlink_or_reparse(target)?.map(|m| m.permissions());
    if let Some(ref perms) = existing_perms
        && perms.readonly()
    {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            format!(
                "refusing to overwrite read-only config: {}",
                target.display()
            ),
        ));
    }
    Ok(existing_perms)
}

fn write_config_atomically(
    target: &Path,
    trusted_base_root: Option<&Path>,
    existed: bool,
    original_bytes: &[u8],
    updated_bytes: &[u8],
) -> DomainResult<Option<PathBuf>> {
    validate_safe_config_path(target, trusted_base_root)?;

    let parent = target.parent().ok_or_else(|| {
        DomainError::new(
            ErrorCode::StorageError,
            "config path has no parent directory",
        )
    })?;
    if reject_symlink_or_reparse(parent)?.is_none() {
        fs::create_dir_all(parent).map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("failed to create directory {}: {e}", parent.display()),
            )
        })?;
        // Re-validate newly created parent components are not symlinks.
        validate_safe_config_path(target, trusted_base_root)?;
    }

    let existing_perms = writable_config_permissions(target)?;
    let expected = existed.then_some(original_bytes);
    check_snapshot(target, expected)?;
    let mut history = backups::Installation::read(target)?;
    let backup = if existed {
        let path = history.reserve(original_bytes)?;
        #[cfg(not(windows))]
        write_and_replace_atomically(&path, None, None, original_bytes, existing_perms.as_ref())?;
        Some(path)
    } else {
        None
    };

    write_and_replace_atomically(
        target,
        expected,
        backup.as_deref(),
        updated_bytes,
        existing_perms.as_ref(),
    )?;
    if backup.is_some() {
        history.prune(false)?;
    }
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updating_client_paths_preserves_only_that_installations_random_slot() {
        for target in McpClientTarget::ALL {
            let update = |previous: &str, binary: &str| {
                if target.is_toml() {
                    upsert_codex_toml(previous, Path::new(binary), None, None)
                        .unwrap()
                        .0
                } else {
                    upsert_json_config(
                        target,
                        previous,
                        !previous.is_empty(),
                        Path::new(binary),
                        None,
                        None,
                    )
                    .unwrap()
                    .0
                }
            };
            let first = update("", "first");
            let second = update(&first, "second");
            assert!(first.contains("--identity-slot"));
            assert_eq!(first.replace("first", "second"), second);
            assert_ne!(first, update("", "first"));
        }
    }

    #[test]
    fn reconnecting_a_removed_client_reuses_its_identity_in_the_same_profile() {
        let dir = std::env::temp_dir().join(format!("mcp-reconnect-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let binary = dir.join("dotools");
        for target in McpClientTarget::ALL {
            let config = dir.join(target.id());
            let connect = |profile: Option<&Path>| {
                install_client_config_at_path_with_root(
                    target,
                    &config,
                    Some(&dir),
                    &binary,
                    profile,
                    false,
                )
                .unwrap();
                configured_entry(target, &fs::read_to_string(&config).unwrap())
                    .unwrap()
                    .slot
                    .unwrap()
            };
            let remove = || {
                uninstall_client_config_at_path_with_root(
                    target,
                    &config,
                    Some(&dir),
                    &binary,
                    None,
                    false,
                    McpRemovalOptions::default(),
                )
                .unwrap()
            };
            let slot = connect(None);
            remove();
            assert_eq!(connect(None), slot);
            remove();
            assert_ne!(connect(Some(&dir)), slot);
            backups::Installation::read(&config)
                .unwrap()
                .prune(true)
                .unwrap();
            fs::remove_file(backups::ledger_path(&config)).unwrap();
            fs::remove_file(config).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn explicit_identity_removal_is_dry_run_safe_and_keeps_the_config_on_denial() {
        use keyring::credential::{Credential, CredentialBuilderApi};
        use std::sync::{Arc, atomic::AtomicUsize};

        struct TestStore(Uuid, Arc<AtomicUsize>);
        impl CredentialBuilderApi for TestStore {
            fn build(
                &self,
                _: Option<&str>,
                service: &str,
                user: &str,
            ) -> keyring::Result<Box<Credential>> {
                assert_eq!(service, "ai.liangmang.dotools.mcp");
                assert_eq!(user, self.0.to_string());
                let mock = keyring::mock::MockCredential::default();
                if self.1.fetch_add(1, Ordering::SeqCst) == 0 {
                    mock.set_error(keyring::Error::NoStorageAccess(Box::new(
                        std::io::Error::other("denied"),
                    )));
                }
                Ok(Box::new(mock))
            }

            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
        }
        let dir = std::env::temp_dir().join(format!("mcp-forget-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let target = McpClientTarget::Cursor;
        let config = dir.join("client.json");
        let binary = dir.join("dotools");
        let connect = || {
            install_client_config_at_path_with_root(
                target,
                &config,
                Some(&dir),
                &binary,
                None,
                false,
            )
            .unwrap();
            configured_entry(target, &fs::read_to_string(&config).unwrap())
                .unwrap()
                .slot
                .unwrap()
        };
        let remove = |dry_run, forget_identity| {
            uninstall_client_config_at_path_with_root(
                target,
                &config,
                Some(&dir),
                &binary,
                None,
                dry_run,
                McpRemovalOptions {
                    delete_backups: true,
                    forget_identity,
                },
            )
        };
        let slot = connect();
        let calls = Arc::new(AtomicUsize::new(0));
        keyring::set_default_credential_builder(Box::new(TestStore(slot, calls.clone())));
        remove(false, false).unwrap();
        assert_eq!(connect(), slot);
        let original = fs::read(&config).unwrap();
        remove(true, true).unwrap();
        let permissions = fs::metadata(&config).unwrap().permissions();
        let mut readonly = permissions.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&config, readonly).unwrap();
        assert_eq!(
            detect_client_at_path(target, &config, &binary, None).preflight,
            McpConfigPreflight::ReadOnly
        );
        assert_eq!(
            remove(false, true).unwrap_err().code,
            ErrorCode::PermissionDenied
        );
        fs::set_permissions(&config, permissions).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            remove(false, true).unwrap_err().code,
            ErrorCode::CredentialUnavailable
        );
        assert_eq!(fs::read(&config).unwrap(), original);
        remove(false, true).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_ne!(connect(), slot);
        backups::Installation::read(&config)
            .unwrap()
            .prune(true)
            .unwrap();
        fs::remove_file(backups::ledger_path(&config)).unwrap();
        fs::remove_file(config).unwrap();
        fs::remove_dir(dir).unwrap();
        fs::remove_file(std::env::temp_dir().join(format!("dotools-mcp-{slot}.lock"))).unwrap();
    }

    #[test]
    fn repeated_configuration_keeps_original_and_three_latest_backups() {
        let dir = std::env::temp_dir().join(format!("mcp-retain-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let cfg = dir.join("client.json");
        let target = McpClientTarget::Cursor;
        let binary = dir.join("dotools");
        let original = r#"{"other":"synthetic"}"#;
        fs::write(&cfg, original).unwrap();
        let mut backups = Vec::new();
        for _ in 0..4 {
            let install = install_client_config_at_path_with_root(
                target,
                &cfg,
                Some(&dir),
                &binary,
                None,
                false,
            )
            .unwrap();
            let remove = uninstall_client_config_at_path_with_root(
                target,
                &cfg,
                Some(&dir),
                &binary,
                None,
                false,
                McpRemovalOptions::default(),
            )
            .unwrap();
            for result in [install, remove] {
                backups.push(PathBuf::from(result.backup_path.unwrap()));
            }
        }
        assert_eq!(backups.iter().filter(|file| file.exists()).count(), 4);
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), original);
        assert!(backups[5..].iter().all(|file| file.is_file()));
        fs::write(&backups[5], "edited").unwrap();
        let unrelated = cfg.with_file_name(format!("client.json.dotools.bak.{}", Uuid::new_v4()));
        fs::write(&unrelated, "manual").unwrap();
        let purge = |dry_run| {
            uninstall_client_config_at_path_with_root(
                target,
                &cfg,
                Some(&dir),
                &binary,
                None,
                dry_run,
                McpRemovalOptions {
                    delete_backups: true,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        purge(true);
        assert_eq!(backups.iter().filter(|file| file.exists()).count(), 4);
        purge(false);
        assert_eq!(fs::read_to_string(&backups[5]).unwrap(), "edited");
        assert_eq!(fs::read_to_string(&unrelated).unwrap(), "manual");
        assert_eq!(backups.iter().filter(|file| file.exists()).count(), 1);
        for file in [
            backups[5].clone(),
            unrelated,
            backups::ledger_path(&cfg),
            cfg,
        ] {
            fs::remove_file(file).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn formatting_only_updates_do_not_rewrite_user_config() {
        let binary = std::env::current_exe().unwrap();
        for target in McpClientTarget::ALL {
            let first = render_snippet(target, &binary, None);
            let (custom, update) = if target.is_toml() {
                let custom = first
                    .replace("args = [", "args = [   ")
                    .replace(", ", ",    ");
                let updated = upsert_codex_toml(&custom, &binary, None, None).unwrap();
                (custom, updated)
            } else {
                let custom = serde_json::from_str::<Value>(&first).unwrap().to_string();
                let updated =
                    upsert_json_config(target, &custom, true, &binary, None, None).unwrap();
                (custom, updated)
            };
            assert_eq!(update, (custom, false));
        }
    }

    #[test]
    fn temporary_app_translocation_is_rejected_before_writing() {
        assert!(
            check_install_location(Path::new(
                "/private/var/folders/foo/AppTranslocation/abc/d/DoTools.app/Contents/MacOS/dotools"
            ))
            .is_err()
        );
        assert!(
            check_install_location(Path::new(
                "/Applications/DoTools.app/Contents/MacOS/dotools"
            ))
            .is_ok()
        );
    }

    fn config_with_args(target: McpClientTarget, binary: &Path, args: &[&str]) -> String {
        if target.is_toml() {
            format!(
                "[mcp_servers.dotools]\ncommand = {}\nargs = {}\n",
                json!(binary),
                json!(args),
            )
        } else {
            json!({"mcpServers":{"dotools":{"command":binary,"args":args}}}).to_string()
        }
    }

    #[test]
    fn guidance_empty_directory_does_not_confirm_a_client() {
        let dir = std::env::temp_dir().join(format!("mcp-empty-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let cfg = dir.join("config.toml");
        let status =
            detect_client_at_path(McpClientTarget::Codex, &cfg, &dir.join("dotools"), None);
        assert!(!cfg.exists());
        assert!(status.directory_present);
        assert_eq!(status.state, McpClientInstallState::NotDetected);
        assert_eq!(status.preflight, McpConfigPreflight::Ready);
        let traversal = dir.join("ignored/../config.toml");
        assert_eq!(
            detect_client_at_path(
                McpClientTarget::Codex,
                &traversal,
                &dir.join("dotools"),
                None
            )
            .preflight,
            McpConfigPreflight::UnsafePath
        );
        fs::write(&cfg, "[malformed").unwrap();
        assert_eq!(
            detect_client_at_path(McpClientTarget::Codex, &cfg, &dir.join("dotools"), None)
                .preflight,
            McpConfigPreflight::InvalidConfig
        );
        assert_eq!(fs::read_to_string(&cfg).unwrap(), "[malformed");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_file(&cfg).unwrap();
        fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn v010_config_needs_identity_update_even_when_executable_is_unchanged() {
        let dir = std::env::temp_dir().join(format!("mcp-v010-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let binary = dir.join("dotools");
        fs::write(&binary, []).unwrap();
        for target in McpClientTarget::ALL {
            let cfg = dir.join(target.id());
            let args = ["mcp", "--client-name", target.client_name(), "--auto-wake"];
            let original = config_with_args(target, &binary, &args);
            fs::write(&cfg, &original).unwrap();
            let status = || detect_client_at_path(target, &cfg, &binary, None);
            let update = |dry_run| {
                install_client_config_at_path_with_root(
                    target,
                    &cfg,
                    Some(&dir),
                    &binary,
                    None,
                    dry_run,
                )
                .unwrap()
            };
            assert_eq!(status().state, McpClientInstallState::NeedsUpdate);
            assert!(status().needs_identity_slot);
            assert!(update(true).changed);
            assert_eq!(fs::read_to_string(&cfg).unwrap(), original);

            let updated = update(false);
            assert!(updated.changed);
            let backup = updated.backup_path.unwrap();
            assert_eq!(fs::read_to_string(&backup).unwrap(), original);
            let installed = fs::read_to_string(&cfg).unwrap();
            assert!(installed.contains("--identity-slot"));
            assert_eq!(status().state, McpClientInstallState::Configured);
            assert!(!status().needs_identity_slot);
            assert!(!update(false).changed);
            assert_eq!(fs::read_to_string(&cfg).unwrap(), installed);

            fs::remove_file(backup).unwrap();
            fs::remove_file(backups::ledger_path(&cfg)).unwrap();
            fs::remove_file(cfg).unwrap();
        }
        fs::remove_file(binary).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn invalid_identity_slots_need_repair_and_valid_cli_spellings_are_preserved() {
        let binary = std::env::current_exe().unwrap();
        let cfg = std::env::temp_dir().join(format!("mcp-slot-{}", Uuid::new_v4()));
        let slot = Uuid::new_v4().to_string();
        let inline = format!("--identity-slot={slot}");
        for target in McpClientTarget::ALL {
            let status = |args: &[&str]| {
                fs::write(&cfg, config_with_args(target, &binary, args)).unwrap();
                detect_client_at_path(target, &cfg, &binary, None)
            };
            for args in [
                &["mcp", "--identity-slot"][..],
                &["mcp", "--identity-slot", "broken"],
                &[
                    "mcp",
                    "--identity-slot",
                    "00000000-0000-0000-0000-000000000000",
                ],
                &["mcp", "--identity-slot", &slot, &inline],
            ] {
                let client = status(args);
                assert_eq!(client.state, McpClientInstallState::NeedsUpdate);
                assert!(client.needs_identity_slot);
            }
            assert_eq!(
                status(&["mcp", &inline]).state,
                McpClientInstallState::Configured
            );
            assert_eq!(
                status(&["mcp", "--identity-slot", &slot]).state,
                McpClientInstallState::Configured
            );
        }
        fs::remove_file(cfg).unwrap();
    }

    #[test]
    fn moved_or_missing_command_needs_an_update_for_all_clients() {
        let dir = std::env::temp_dir().join(format!("mcp-move-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let current = dir.join("current");
        let old = dir.join("old");
        fs::write(&current, []).unwrap();
        for target in McpClientTarget::ALL {
            let cfg = dir.join(target.id());
            let state = || detect_client_at_path(target, &cfg, &current, None).state;
            fs::write(&cfg, render_snippet(target, &old, None)).unwrap();
            assert!(!detect_client_at_path(target, &cfg, &current, None).needs_identity_slot);
            assert_ne!(state(), McpClientInstallState::Configured);
            fs::write(&old, []).unwrap();
            assert_ne!(state(), McpClientInstallState::Configured);
            install_client_config_at_path_with_root(
                target,
                &cfg,
                Some(&dir),
                &current,
                None,
                false,
            )
            .unwrap();
            assert_eq!(state(), McpClientInstallState::Configured);
            fs::remove_file(&old).unwrap();
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn codex_toml_preserves_arrays_comments_subtables_security_settings_and_crlf() {
        let dir = std::env::temp_dir().join(format!("dotools-mcp-toml-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("config.toml");
        let initial = concat!(
            "model = \"gpt-5\"\r\n",
            "\r\n",
            "[projects.\"/Users/me/repo#1\"]\r\n",
            "trust_level = \"trusted\"\r\n",
            "\r\n",
            "[mcp_servers.\"dotools.prod\"]\r\n",
            "command = \"/usr/local/bin/other\"\r\n",
            "\r\n",
            "[mcp_servers.dotools]\r\n",
            "# keep command\r\ncommand = \"/old/dotools\" # binary\r\n",
            "# keep args\r\nargs = [\"mcp\"] # flags\r\n",
            "enabled = false\r\n",
            "disabled_tools = [\"run_plugin\"]\r\n",
            "\r\n",
            "[[skills.config]]\r\n",
            "path = \"/demo/SKILL.md\"\r\n",
            "enabled = false\r\n",
            "\r\n",
            "[mcp_servers.dotools.env]\r\n",
            "DOTOOLS_MCP_READ_ONLY = \"1\"\r\n",
        );
        fs::write(&cfg, initial).unwrap();

        let bin = Path::new("/Applications/DoTools.app/Contents/MacOS/dotools");
        let out = install_client_config_at_path_with_root(
            McpClientTarget::Codex,
            &cfg,
            Some(&dir),
            bin,
            None,
            false,
        )
        .unwrap();
        assert!(out.changed);
        assert!(out.installed);
        assert!(out.backup_path.is_some());

        let updated = fs::read_to_string(&cfg).unwrap();
        assert!(
            updated.contains("\r\n"),
            "CRLF line endings must be preserved"
        );
        assert!(
            updated.contains("[[skills.config]]"),
            "array-of-tables must survive"
        );
        assert!(updated.contains("path = \"/demo/SKILL.md\""));
        assert!(updated.contains("[projects.\"/Users/me/repo#1\"]"));
        assert!(updated.contains("[mcp_servers.\"dotools.prod\"]"));
        // User-managed security settings must be preserved on update!
        assert!(updated.contains("enabled = false"));
        assert!(updated.contains("disabled_tools = [\"run_plugin\"]"));
        assert!(updated.contains("DOTOOLS_MCP_READ_ONLY = \"1\""));
        assert!(updated.contains("/Applications/DoTools.app/Contents/MacOS/dotools"));
        for note in ["# keep command", "# binary", "# keep args", "# flags"] {
            assert!(updated.contains(note), "{note}");
        }

        // Uninstall must remove BOTH [mcp_servers.dotools] AND noncontiguous [mcp_servers.dotools.env],
        // while keeping [[skills.config]], [projects."...#1"], and [mcp_servers."dotools.prod"] intact!
        let removed = uninstall_client_config_at_path_with_root(
            McpClientTarget::Codex,
            &cfg,
            Some(&dir),
            bin,
            None,
            false,
            McpRemovalOptions::default(),
        )
        .unwrap();
        assert!(removed.changed);
        assert!(!removed.installed);
        assert_ne!(out.backup_path, removed.backup_path);
        assert_eq!(
            fs::read_to_string(out.backup_path.unwrap()).unwrap(),
            initial
        );
        assert_eq!(
            fs::read_to_string(removed.backup_path.unwrap()).unwrap(),
            updated
        );
        let after = fs::read_to_string(&cfg).unwrap();
        assert!(!after.contains("DOTOOLS_MCP_READ_ONLY"));
        assert!(after.contains("[[skills.config]]"));
        assert!(after.contains("[projects.\"/Users/me/repo#1\"]"));
        assert!(after.contains("[mcp_servers.\"dotools.prod\"]"));
        assert_eq!(
            detect_client_at_path(McpClientTarget::Codex, &cfg, bin, None).state,
            McpClientInstallState::InstalledNotConfigured
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_dotted_keys_and_orphan_env_subtable_handled_cleanly() {
        let dir = std::env::temp_dir().join(format!("dotools-mcp-dotted-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("config.toml");

        // Dotted key input must update in place without duplicate table errors
        fs::write(&cfg, "mcp_servers.dotools.command = \"old\"\n").unwrap();
        let bin = Path::new("/opt/dotools");
        let custom_dir = dir.join("custom-profile");
        let out = install_client_config_at_path_with_root(
            McpClientTarget::Codex,
            &cfg,
            Some(&dir),
            bin,
            Some(&custom_dir),
            false,
        )
        .unwrap();
        assert!(out.installed);
        let content = fs::read_to_string(&cfg).unwrap();
        let parsed: DocumentMut = content.parse().expect("must remain valid TOML");
        let dotools = parsed["mcp_servers"]["dotools"].as_table_like().unwrap();
        assert_eq!(
            dotools.get("command").and_then(Item::as_str),
            Some("/opt/dotools")
        );
        let args_arr: Vec<&str> = dotools
            .get("args")
            .and_then(Item::as_array)
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        let expected_profile = crate::normalize_path_absolute(&custom_dir)
            .to_string_lossy()
            .into_owned();
        assert_eq!(args_arr[0], "--data-dir");
        assert_eq!(args_arr[1], expected_profile);

        // Orphan env subtable alone (without command) must NOT be reported as Configured
        fs::write(&cfg, "[mcp_servers.dotools.env]\nFOO = \"bar\"\n").unwrap();
        assert_eq!(
            detect_client_at_path(McpClientTarget::Codex, &cfg, bin, None).state,
            McpClientInstallState::InstalledNotConfigured
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_clients_preserve_user_fields_and_fail_closed_on_invalid_json() {
        let dir = std::env::temp_dir().join(format!("dotools-mcp-json-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("mcp.json");

        // `dotools: null` must NOT be reported as Configured and must fail closed on install
        fs::write(&cfg, r#"{"mcpServers":{"dotools":null}}"#).unwrap();
        let bin = Path::new("/usr/local/bin/dotools");
        assert_eq!(
            detect_client_at_path(McpClientTarget::Cursor, &cfg, bin, None).state,
            McpClientInstallState::InstalledNotConfigured
        );
        assert_eq!(
            install_client_config_at_path_with_root(
                McpClientTarget::Cursor,
                &cfg,
                Some(&dir),
                bin,
                None,
                false,
            )
            .unwrap_err()
            .code,
            ErrorCode::ValidationFailed
        );

        // Whitespace-only non-empty JSON must fail closed
        fs::write(&cfg, "   \n  ").unwrap();
        assert_eq!(
            install_client_config_at_path_with_root(
                McpClientTarget::Cursor,
                &cfg,
                Some(&dir),
                bin,
                None,
                false,
            )
            .unwrap_err()
            .code,
            ErrorCode::ValidationFailed
        );

        // Valid config with existing user env & custom fields must preserve them on update
        fs::write(
            &cfg,
            r#"{
  "theme": "dark",
  "mcpServers": {
    "other": { "command": "npx", "args": ["foo"] },
    "dotools": {
      "command": "/old/dotools",
      "args": ["mcp"],
      "env": { "DOTOOLS_MCP_READ_ONLY": "1" },
      "disabled": true
    }
  }
}"#,
        )
        .unwrap();

        let res = install_client_config_at_path_with_root(
            McpClientTarget::ClaudeCode,
            &cfg,
            Some(&dir),
            bin,
            None,
            false,
        )
        .unwrap();
        assert!(res.changed);
        let parsed: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        assert_eq!(parsed["theme"], "dark");
        assert_eq!(parsed["mcpServers"]["other"]["command"], "npx");
        assert_eq!(parsed["mcpServers"]["dotools"]["type"], "stdio");
        assert_eq!(
            parsed["mcpServers"]["dotools"]["command"],
            "/usr/local/bin/dotools"
        );
        assert_eq!(
            parsed["mcpServers"]["dotools"]["env"]["DOTOOLS_MCP_READ_ONLY"],
            "1"
        );
        assert_eq!(parsed["mcpServers"]["dotools"]["disabled"], true);

        // Dry run on nonexistent file reports installed = false and leaves disk untouched
        let fresh = dir.join("fresh.json");
        let dry = install_client_config_at_path_with_root(
            McpClientTarget::Cursor,
            &fresh,
            Some(&dir),
            bin,
            None,
            true,
        )
        .unwrap();
        assert!(dry.changed);
        assert!(!dry.installed);
        assert!(!fresh.exists());

        // An existing backup belongs to the user and survives recreation of a deleted config.
        let orphan_cfg = dir.join("orphan.json");
        fs::write(backup_path_for(&orphan_cfg), r#"{"mcpServers":{}}"#).unwrap();
        install_client_config_at_path_with_root(
            McpClientTarget::Cursor,
            &orphan_cfg,
            Some(&dir),
            bin,
            None,
            false,
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(backup_path_for(&orphan_cfg)).unwrap(),
            r#"{"mcpServers":{}}"#
        );
        assert!(orphan_cfg.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn external_writes_are_preserved_on_stale_replacement_or_creation() {
        let dir = std::env::temp_dir().join(format!("mcp-race-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("config.toml");
        fs::write(&cfg, b"external = 1").unwrap();
        for existed in [true, false] {
            let error =
                write_config_atomically(&cfg, Some(&dir), existed, b"", b"ours = 2").unwrap_err();
            assert_eq!(error.code, ErrorCode::RevisionConflict);
            assert_eq!(fs::read(&cfg).unwrap(), b"external = 1");
            assert!(!backup_path_for(&cfg).exists());
        }
        let mut attempts = 0;
        retry_config_edit(|| {
            let current = fs::read(&cfg).unwrap();
            if attempts == 0 {
                fs::write(&cfg, b"external = 3").unwrap();
            }
            attempts += 1;
            let merged = [current.as_slice(), b"\nours = 2"].concat();
            write_config_atomically(&cfg, Some(&dir), true, &current, &merged)
        })
        .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(fs::read(&cfg).unwrap(), b"external = 3\nours = 2");
        assert_eq!(fs::read(backup_path_for(&cfg)).unwrap(), b"external = 3");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn unix_symlink_parent_backup_rejection_and_permission_preservation() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = std::env::temp_dir().join(format!("dotools-mcp-sec-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let bin = Path::new("/usr/local/bin/dotools");

        // 1. Preserve 0600 permissions across atomic replacement
        let priv_cfg = dir.join("claude.json");
        fs::write(&priv_cfg, "{}").unwrap();
        fs::set_permissions(&priv_cfg, fs::Permissions::from_mode(0o600)).unwrap();
        install_client_config_at_path_with_root(
            McpClientTarget::ClaudeCode,
            &priv_cfg,
            Some(&dir),
            bin,
            None,
            false,
        )
        .unwrap();
        let mode = fs::metadata(&priv_cfg).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "private 0600 config mode must be preserved");
        let bak_mode = fs::metadata(backup_path_for(&priv_cfg))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(bak_mode, 0o600, "backup must preserve 0600 mode");

        // 2. Reject symlinked parent directory
        let real_sub = dir.join("real");
        fs::create_dir_all(&real_sub).unwrap();
        let link_sub = dir.join("link_dir");
        symlink(&real_sub, &link_sub).unwrap();
        let err_parent = install_client_config_at_path_with_root(
            McpClientTarget::Cursor,
            &link_sub.join("mcp.json"),
            Some(&dir),
            bin,
            None,
            false,
        )
        .unwrap_err();
        assert_eq!(err_parent.code, ErrorCode::PermissionDenied);

        // 3. Reject symlinked .dotools.bak destination
        let victim = dir.join("victim.txt");
        fs::write(&victim, "keep-me").unwrap();
        let guarded = dir.join("guarded.json");
        fs::write(&guarded, "{}").unwrap();
        symlink(&victim, backup_path_for(&guarded)).unwrap();
        let err_bak = install_client_config_at_path_with_root(
            McpClientTarget::Cursor,
            &guarded,
            Some(&dir),
            bin,
            None,
            false,
        )
        .unwrap_err();
        assert_eq!(err_bak.code, ErrorCode::PermissionDenied);
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep-me");

        // 4. `normalize_path_absolute` must NOT collapse `..` lexically across symlinks
        let team_root = dir.join("team");
        let team_proj = team_root.join("project");
        fs::create_dir_all(&team_proj).unwrap();
        let home_fake = dir.join("home_fake");
        fs::create_dir_all(&home_fake).unwrap();
        let link = home_fake.join("link");
        symlink(&team_proj, &link).unwrap();
        let resolved = crate::normalize_path_absolute(&link.join("..").join(".dotools"));
        assert_eq!(
            resolved,
            fs::canonicalize(&team_root).unwrap().join(".dotools"),
            "symlink/.. must resolve through symlink target, not lexical parent"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_codex_home_has_a_nonempty_trusted_parent() {
        let path = McpClientTarget::Codex.config_path_with_env(
            Path::new("dummy"),
            None,
            Some(Path::new(".codex")),
        );
        let cwd = crate::normalize_path_absolute(Path::new("."));
        assert_eq!(path, cwd.join(".codex/config.toml"));
        assert_eq!(McpClientTarget::Codex.trusted_base_root(&path), Some(cwd));
    }

    #[test]
    fn codex_home_override_and_http_transport_conflict_and_relative_profile_paths() {
        let home = Path::new("/Users/tester");
        let custom = Path::new("/opt/my-codex");
        assert_eq!(
            McpClientTarget::Codex.config_path_with_env(home, None, Some(custom)),
            PathBuf::from("/opt/my-codex/config.toml")
        );

        // Existing HTTP `url` or non-stdio `type` in Codex config must fail closed
        let err = upsert_codex_toml(
            "[mcp_servers.dotools]\nurl = \"https://example.invalid/mcp\"\n",
            Path::new("/opt/dotools"),
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed);

        let err_type = upsert_codex_toml(
            "[mcp_servers.dotools]\ntype = \"http\"\n",
            Path::new("/opt/dotools"),
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(err_type.code, ErrorCode::ValidationFailed);

        // Existing HTTP `url` or non-string `type` in JSON config must also fail closed
        let err_json = upsert_json_config(
            McpClientTarget::ClaudeCode,
            r#"{"mcpServers":{"dotools":{"type":"http","url":"https://example.invalid/mcp"}}}"#,
            true,
            Path::new("/opt/dotools"),
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(err_json.code, ErrorCode::ValidationFailed);

        let err_json_num_type = upsert_json_config(
            McpClientTarget::Cursor,
            r#"{"mcpServers":{"dotools":{"type":123}}}"#,
            true,
            Path::new("/opt/dotools"),
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(err_json_num_type.code, ErrorCode::ValidationFailed);

        // Relative custom_data_dir must be resolved to a clean absolute path without `/./`
        let args = build_mcp_args(McpClientTarget::Codex, Some(Path::new("./rel-profile")));
        assert_eq!(args[0], "--data-dir");
        assert!(
            Path::new(&args[1]).is_absolute() && !args[1].contains("/./"),
            "generated --data-dir must be normalized absolute: {}",
            args[1]
        );

        // Lock key must stay identical before and after parent directory creation
        let root = std::env::temp_dir().join(format!("dotools-lockkey-{}", Uuid::new_v4()));
        let nested = root.join("sub").join("mcp.json");
        let before = canonical_lock_key(&nested);
        fs::create_dir_all(nested.parent().unwrap()).unwrap();
        let after = canonical_lock_key(&nested);
        assert_eq!(before, after);
        let _ = fs::remove_dir_all(&root);
    }
}
