//! Cross-platform one-click MCP client discovery, snippet generation, and atomic config installer.
//! Supports Codex, Claude Desktop, Cursor, and Claude Code on macOS and Windows.

use dotools_protocol::{DomainError, DomainResult, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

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
    pub fn config_path(self) -> Option<PathBuf> {
        let home = dirs::home_dir()?;
        let config_dir = dirs::config_dir();
        Some(self.config_path_with_roots(&home, config_dir.as_deref()))
    }

    pub fn config_path_with_roots(self, home: &Path, config_dir: Option<&Path>) -> PathBuf {
        match self {
            Self::Codex => home.join(".codex").join("config.toml"),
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpClientInstallState {
    /// Config file exists and already contains a `dotools` MCP server entry.
    Configured,
    /// Client directory or config file is present on disk, but `dotools` is not configured yet.
    InstalledNotConfigured,
    /// Neither config file nor parent client directory was detected.
    NotDetected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpClientStatus {
    pub target: McpClientTarget,
    pub display_name: String,
    pub config_path: String,
    pub binary_path: String,
    pub state: McpClientInstallState,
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
    Ok(fs::canonicalize(&exe).unwrap_or(exe))
}

/// Escapes a string as a TOML basic string (`"..."`), safely handling Windows backslashes.
fn toml_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Renders a copy-ready TOML / JSON configuration snippet for the given AI client.
pub fn render_snippet(target: McpClientTarget, binary_path: &Path) -> String {
    let cmd = binary_path.to_string_lossy();
    let client_name = target.client_name();
    match target {
        McpClientTarget::Codex => format!(
            "[mcp_servers.dotools]\ncommand = {}\nargs = [\"mcp\", \"--client-name\", {}, \"--auto-wake\"]\n",
            toml_escape(&cmd),
            toml_escape(client_name),
        ),
        McpClientTarget::ClaudeDesktop | McpClientTarget::Cursor => {
            let obj = json!({
                "mcpServers": {
                    "dotools": {
                        "command": cmd.as_ref(),
                        "args": ["mcp", "--client-name", client_name, "--auto-wake"]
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
                        "command": cmd.as_ref(),
                        "args": ["mcp", "--client-name", client_name, "--auto-wake"]
                    }
                }
            });
            serde_json::to_string_pretty(&obj).unwrap_or_default()
        }
    }
}

/// Inspects all supported AI clients on the current machine.
pub fn detect_all_clients(binary_path: &Path) -> Vec<McpClientStatus> {
    McpClientTarget::ALL
        .into_iter()
        .filter_map(|target| {
            let path = target.config_path()?;
            Some(detect_client_at(target, &path, binary_path))
        })
        .collect()
}

pub fn detect_client_at(
    target: McpClientTarget,
    config_path: &Path,
    binary_path: &Path,
) -> McpClientStatus {
    let state = if config_path.is_file() {
        let configured = fs::read_to_string(config_path)
            .ok()
            .is_some_and(|raw| has_dotools_entry(target, &raw));
        if configured {
            McpClientInstallState::Configured
        } else {
            McpClientInstallState::InstalledNotConfigured
        }
    } else if target != McpClientTarget::ClaudeCode
        && config_path.parent().is_some_and(Path::is_dir)
    {
        McpClientInstallState::InstalledNotConfigured
    } else {
        McpClientInstallState::NotDetected
    };

    McpClientStatus {
        target,
        display_name: target.display_name().to_string(),
        config_path: config_path.to_string_lossy().to_string(),
        binary_path: binary_path.to_string_lossy().to_string(),
        state,
        snippet: render_snippet(target, binary_path),
    }
}

fn has_dotools_entry(target: McpClientTarget, raw: &str) -> bool {
    if target.is_toml() {
        find_toml_section_bounds(raw).is_some()
    } else {
        serde_json::from_str::<Value>(raw)
            .ok()
            .and_then(|v| v.get("mcpServers")?.get("dotools").cloned())
            .is_some()
    }
}

/// Returns `(start_line_idx, end_line_idx_exclusive)` covering `[mcp_servers.dotools]`
/// and any immediate subtables like `[mcp_servers.dotools.env]`.
fn find_toml_section_bounds(raw: &str) -> Option<(usize, usize)> {
    let lines: Vec<&str> = raw.lines().collect();
    let mut start = None;
    for (idx, line) in lines.iter().enumerate() {
        let header = parse_toml_table_header(line);
        if let Some(name) = header {
            if is_dotools_mcp_table(&name) {
                if start.is_none() {
                    start = Some(idx);
                }
            } else if start.is_some() {
                return Some((start.unwrap(), idx));
            }
        }
    }
    start.map(|s| (s, lines.len()))
}

fn parse_toml_table_header(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if !trimmed.starts_with('[') || trimmed.starts_with("[[") {
        return None;
    }
    let without_comment = trimmed.split('#').next().unwrap_or("").trim();
    if without_comment.starts_with('[') && without_comment.ends_with(']') {
        let inner = &without_comment[1..without_comment.len() - 1];
        Some(inner.trim().to_string())
    } else {
        None
    }
}

fn is_dotools_mcp_table(header: &str) -> bool {
    let parts: Vec<String> = header
        .split('.')
        .map(|seg| seg.trim().trim_matches('"').trim_matches('\'').to_string())
        .collect();
    parts.len() >= 2 && parts[0] == "mcp_servers" && parts[1] == "dotools"
}

fn upsert_toml_config(existing: &str, block: &str) -> (String, bool) {
    let block_trimmed = block.trim_end_matches('\n');
    if let Some((start, end)) = find_toml_section_bounds(existing) {
        let lines: Vec<&str> = existing.lines().collect();
        let mut out_lines: Vec<String> = Vec::with_capacity(lines.len() + 4);
        for line in &lines[..start] {
            out_lines.push((*line).to_string());
        }
        for line in block_trimmed.lines() {
            out_lines.push(line.to_string());
        }
        if end < lines.len() && !lines[end].trim().is_empty() {
            out_lines.push(String::new());
        }
        for line in &lines[end..] {
            out_lines.push((*line).to_string());
        }
        let mut result = out_lines.join("\n");
        result.push('\n');
        let changed = result != existing;
        (result, changed)
    } else {
        let mut result = existing.to_string();
        if !result.is_empty() && !result.ends_with('\n') {
            result.push('\n');
        }
        if !result.trim().is_empty() && !result.ends_with("\n\n") {
            result.push('\n');
        }
        result.push_str(block_trimmed);
        result.push('\n');
        (result, true)
    }
}

fn remove_toml_config(existing: &str) -> (String, bool) {
    let Some((start, end)) = find_toml_section_bounds(existing) else {
        return (existing.to_string(), false);
    };
    let lines: Vec<&str> = existing.lines().collect();
    let mut out_lines: Vec<&str> = Vec::with_capacity(lines.len());
    out_lines.extend_from_slice(&lines[..start]);
    while out_lines.last().is_some_and(|l| l.trim().is_empty()) && end >= lines.len() {
        out_lines.pop();
    }
    out_lines.extend_from_slice(&lines[end..]);
    let mut result = out_lines.join("\n");
    if !result.is_empty() {
        result.push('\n');
    }
    (result, true)
}

fn upsert_json_config(
    target: McpClientTarget,
    existing: &str,
    binary_path: &Path,
) -> DomainResult<(String, bool)> {
    let mut root = if existing.trim().is_empty() {
        Value::Object(Map::new())
    } else {
        serde_json::from_str::<Value>(existing).map_err(|e| {
            DomainError::new(
                ErrorCode::ValidationFailed,
                format!(
                    "existing {} config is not valid JSON (refusing to overwrite): {e}",
                    target.display_name()
                ),
            )
        })?
    };

    let obj = root.as_object_mut().ok_or_else(|| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            format!(
                "existing {} config root must be a JSON object",
                target.display_name()
            ),
        )
    })?;

    let servers_val = obj
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let servers = servers_val.as_object_mut().ok_or_else(|| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            format!(
                "`mcpServers` in {} config is not a JSON object",
                target.display_name()
            ),
        )
    })?;

    let cmd = binary_path.to_string_lossy().to_string();
    let client_name = target.client_name();
    let entry = match target {
        McpClientTarget::ClaudeCode => json!({
            "type": "stdio",
            "command": cmd,
            "args": ["mcp", "--client-name", client_name, "--auto-wake"]
        }),
        _ => json!({
            "command": cmd,
            "args": ["mcp", "--client-name", client_name, "--auto-wake"]
        }),
    };

    let changed = servers.get("dotools") != Some(&entry);
    servers.insert("dotools".to_string(), entry);
    let mut rendered = serde_json::to_string_pretty(&root)
        .map_err(|e| DomainError::new(ErrorCode::Internal, format!("failed encoding JSON: {e}")))?;
    rendered.push('\n');
    Ok((rendered, changed))
}

fn remove_json_config(target: McpClientTarget, existing: &str) -> DomainResult<(String, bool)> {
    if existing.trim().is_empty() {
        return Ok((existing.to_string(), false));
    }
    let mut root: Value = serde_json::from_str(existing).map_err(|e| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            format!(
                "existing {} config is not valid JSON (refusing to modify): {e}",
                target.display_name()
            ),
        )
    })?;
    let Some(obj) = root.as_object_mut() else {
        return Ok((existing.to_string(), false));
    };
    let Some(servers) = obj.get_mut("mcpServers").and_then(Value::as_object_mut) else {
        return Ok((existing.to_string(), false));
    };
    if servers.remove("dotools").is_none() {
        return Ok((existing.to_string(), false));
    }
    let mut rendered = serde_json::to_string_pretty(&root)
        .map_err(|e| DomainError::new(ErrorCode::Internal, format!("failed encoding JSON: {e}")))?;
    rendered.push('\n');
    Ok((rendered, true))
}

/// Installs (or updates) DoTools MCP entry for `target` at its default user config path.
pub fn install_client_config(
    target: McpClientTarget,
    binary_path: &Path,
    dry_run: bool,
) -> DomainResult<McpInstallOutcome> {
    let config_path = target.config_path().ok_or_else(|| {
        DomainError::new(
            ErrorCode::StorageError,
            format!(
                "cannot resolve home/config directory for {}",
                target.display_name()
            ),
        )
    })?;
    install_client_config_at(target, &config_path, binary_path, dry_run)
}

/// Installs (or updates) DoTools MCP entry at an explicit `config_path` (atomic write + `.bak` backup).
pub fn install_client_config_at(
    target: McpClientTarget,
    config_path: &Path,
    binary_path: &Path,
    dry_run: bool,
) -> DomainResult<McpInstallOutcome> {
    reject_symlink_target(config_path)?;
    let existing = if config_path.exists() {
        fs::read_to_string(config_path).map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("failed reading `{}`: {e}", config_path.display()),
            )
        })?
    } else {
        String::new()
    };

    let snippet = render_snippet(target, binary_path);
    let (next_contents, changed) = if target.is_toml() {
        upsert_toml_config(&existing, &snippet)
    } else {
        upsert_json_config(target, &existing, binary_path)?
    };

    let backup_path = if !dry_run && changed {
        write_atomic_with_backup(config_path, &next_contents, !existing.is_empty())?
    } else {
        None
    };

    Ok(McpInstallOutcome {
        target,
        config_path: config_path.to_string_lossy().to_string(),
        binary_path: binary_path.to_string_lossy().to_string(),
        backup_path: backup_path.map(|p| p.to_string_lossy().to_string()),
        dry_run,
        changed,
        installed: true,
        snippet,
    })
}

/// Removes ONLY the `dotools` MCP entry from `target`'s default user config path.
pub fn uninstall_client_config(
    target: McpClientTarget,
    binary_path: &Path,
    dry_run: bool,
) -> DomainResult<McpInstallOutcome> {
    let config_path = target.config_path().ok_or_else(|| {
        DomainError::new(
            ErrorCode::StorageError,
            format!(
                "cannot resolve home/config directory for {}",
                target.display_name()
            ),
        )
    })?;
    uninstall_client_config_at(target, &config_path, binary_path, dry_run)
}

pub fn uninstall_client_config_at(
    target: McpClientTarget,
    config_path: &Path,
    binary_path: &Path,
    dry_run: bool,
) -> DomainResult<McpInstallOutcome> {
    let snippet = render_snippet(target, binary_path);
    if !config_path.exists() {
        return Ok(McpInstallOutcome {
            target,
            config_path: config_path.to_string_lossy().to_string(),
            binary_path: binary_path.to_string_lossy().to_string(),
            backup_path: None,
            dry_run,
            changed: false,
            installed: false,
            snippet,
        });
    }
    reject_symlink_target(config_path)?;
    let existing = fs::read_to_string(config_path).map_err(|e| {
        DomainError::new(
            ErrorCode::StorageError,
            format!("failed reading `{}`: {e}", config_path.display()),
        )
    })?;

    let (next_contents, changed) = if target.is_toml() {
        remove_toml_config(&existing)
    } else {
        remove_json_config(target, &existing)?
    };

    let backup_path = if !dry_run && changed {
        write_atomic_with_backup(config_path, &next_contents, true)?
    } else {
        None
    };

    Ok(McpInstallOutcome {
        target,
        config_path: config_path.to_string_lossy().to_string(),
        binary_path: binary_path.to_string_lossy().to_string(),
        backup_path: backup_path.map(|p| p.to_string_lossy().to_string()),
        dry_run,
        changed,
        installed: false,
        snippet,
    })
}

fn reject_symlink_target(path: &Path) -> DomainResult<()> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            format!(
                "refusing to write MCP config through symlink `{}`",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn write_atomic_with_backup(
    target: &Path,
    contents: &str,
    make_backup: bool,
) -> DomainResult<Option<PathBuf>> {
    let parent = target.parent().ok_or_else(|| {
        DomainError::new(
            ErrorCode::StorageError,
            "config path has no parent directory",
        )
    })?;
    fs::create_dir_all(parent).map_err(|e| {
        DomainError::new(
            ErrorCode::StorageError,
            format!("failed creating config dir `{}`: {e}", parent.display()),
        )
    })?;

    let backup_path = if make_backup && target.is_file() {
        let bak = PathBuf::from(format!("{}.dotools.bak", target.display()));
        fs::copy(target, &bak).map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("failed creating backup `{}`: {e}", bak.display()),
            )
        })?;
        Some(bak)
    } else {
        None
    };

    let tmp_name = format!(
        ".{}.dotools.{}.tmp",
        target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("config"),
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);
    let _ = fs::remove_file(&tmp_path);
    let mut file = File::create_new(&tmp_path).map_err(|e| {
        DomainError::new(
            ErrorCode::StorageError,
            format!("failed creating temp config `{}`: {e}", tmp_path.display()),
        )
    })?;
    if let Err(e) = file
        .write_all(contents.as_bytes())
        .and_then(|()| file.sync_all())
    {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(DomainError::new(
            ErrorCode::StorageError,
            format!("failed writing temp config: {e}"),
        ));
    }
    drop(file);

    #[cfg(windows)]
    if target.exists() {
        let _ = fs::remove_file(target);
    }
    if let Err(e) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(DomainError::new(
            ErrorCode::StorageError,
            format!("failed replacing config `{}`: {e}", target.display()),
        ));
    }
    Ok(backup_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn temp_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("dotools-mcp-setup-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn codex_toml_install_update_preserves_existing_sections_and_uninstalls_cleanly() {
        let dir = temp_dir("codex");
        let cfg = dir.join("config.toml");
        let initial = "model = \"gpt-5\"\n\n[mcp_servers.other]\ncommand = \"other-bin\"\n";
        fs::write(&cfg, initial).unwrap();

        let bin = Path::new(r"C:\Users\Alice\DoTools\dotools.exe");
        let out = install_client_config_at(McpClientTarget::Codex, &cfg, bin, false).unwrap();
        assert!(out.changed);
        assert!(out.backup_path.is_some());

        let written = fs::read_to_string(&cfg).unwrap();
        assert!(written.contains("model = \"gpt-5\""));
        assert!(written.contains("[mcp_servers.other]"));
        assert!(written.contains("[mcp_servers.dotools]"));
        assert!(written.contains(r#"command = "C:\\Users\\Alice\\DoTools\\dotools.exe""#));
        assert_eq!(
            detect_client_at(McpClientTarget::Codex, &cfg, bin).state,
            McpClientInstallState::Configured
        );

        // Idempotent second install reports changed == false
        let out2 = install_client_config_at(McpClientTarget::Codex, &cfg, bin, false).unwrap();
        assert!(!out2.changed);

        // Uninstall removes only dotools section
        let rem = uninstall_client_config_at(McpClientTarget::Codex, &cfg, bin, false).unwrap();
        assert!(rem.changed);
        let after = fs::read_to_string(&cfg).unwrap();
        assert!(!after.contains("[mcp_servers.dotools]"));
        assert!(after.contains("[mcp_servers.other]"));
        assert!(after.contains("model = \"gpt-5\""));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn json_clients_preserve_existing_servers_and_fail_closed_on_corrupt_json() {
        let dir = temp_dir("json");
        let cfg = dir.join("mcp.json");
        fs::write(
            &cfg,
            r#"{"theme":"dark","mcpServers":{"existing":{"command":"foo","args":[]}}}"#,
        )
        .unwrap();

        let bin = Path::new("/Applications/DoTools.app/Contents/MacOS/dotools");
        // Dry-run does not modify file
        let dry = install_client_config_at(McpClientTarget::Cursor, &cfg, bin, true).unwrap();
        assert!(dry.dry_run && dry.changed && dry.backup_path.is_none());
        assert!(!fs::read_to_string(&cfg).unwrap().contains("dotools"));

        // Real install merges cleanly
        let out = install_client_config_at(McpClientTarget::Cursor, &cfg, bin, false).unwrap();
        assert!(out.changed);
        let parsed: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        assert_eq!(parsed["theme"], "dark");
        assert_eq!(parsed["mcpServers"]["existing"]["command"], "foo");
        assert_eq!(
            parsed["mcpServers"]["dotools"]["command"],
            "/Applications/DoTools.app/Contents/MacOS/dotools"
        );

        // Uninstall leaves existing intact
        let rem = uninstall_client_config_at(McpClientTarget::Cursor, &cfg, bin, false).unwrap();
        assert!(rem.changed);
        let after: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        assert!(after["mcpServers"].get("dotools").is_none());
        assert_eq!(after["mcpServers"]["existing"]["command"], "foo");

        // Corrupt JSON fails closed without clobbering file
        fs::write(&cfg, "{not valid json").unwrap();
        let err = install_client_config_at(McpClientTarget::Cursor, &cfg, bin, false).unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed);
        assert_eq!(fs::read_to_string(&cfg).unwrap(), "{not valid json");

        fs::remove_dir_all(dir).unwrap();
    }
}
