//! Mount with `#[command(subcommand)] Plugin(dotools_cli::PluginCommand)`
//! in the application's clap enum, then call
//! `dotools_cli::run_plugin_command(cmd, host.sender()).await`. The sender is
//! the adapter from dotools_mcp::HostClient. Only `dev` uses the connection.

mod bundle;
mod dev;

pub use bundle::{pack, verify_bundle};
pub use dev::{dev, sync_once};
/// The launcher's per-user root to pass to `HostClient::new` for CLI development.
pub use dotools_platform::default_data_dir;

use clap::{Subcommand, ValueEnum};
use dotools_protocol::{
    CURRENT_API_VERSION, CURRENT_SCHEMA_VERSION, DomainError, DomainResult, ErrorCode, IpcCommand,
    IpcPayload, MAX_PLUGIN_JSON_BYTES, PluginManifest, ValidationIssue,
    canonical_manifest_json_and_hash, parse_strict_plugin_bytes, sha256_hex,
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub const CRATE_NAME: &str = "dotools-cli";

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PluginKind {
    Shortcut,
    Workflow,
    Js,
}

#[derive(Debug, Subcommand)]
pub enum PluginCommand {
    /// Create a plugin project without overwriting existing files.
    Init {
        dir: PathBuf,
        #[arg(long, value_enum, default_value_t = PluginKind::Shortcut)]
        kind: PluginKind,
    },
    /// Validate a plugin.json file or project directory.
    Validate { path: PathBuf },
    /// Pack a canonical manifest and its entry point, with a SHA-256 digest.
    Pack {
        dir: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Watch plugin.json and dry-run each change in the local host.
    Dev { dir: PathBuf },
}

fn io_error(err: std::io::Error) -> DomainError {
    let code = match err.kind() {
        std::io::ErrorKind::NotFound => ErrorCode::NotFound,
        std::io::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
        _ => ErrorCode::StorageError,
    };
    DomainError::new(code, err.to_string())
}

fn read_bounded(path: &Path) -> DomainResult<Vec<u8>> {
    // Check before open so a named pipe cannot stall a watcher or pack.
    if !path.metadata().map_err(io_error)?.is_file() {
        return Err(DomainError::new(
            ErrorCode::ValidationFailed,
            "Expected a regular file",
        ));
    }
    let mut data = Vec::new();
    File::open(path)
        .map_err(io_error)?
        .take(MAX_PLUGIN_JSON_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .map_err(io_error)?;
    Ok(data)
}

fn read_manifest(path: &Path) -> DomainResult<(PluginManifest, Vec<u8>)> {
    let raw = read_bounded(path)?;
    let manifest = parse_strict_plugin_bytes(&raw)?;
    Ok((manifest, raw))
}

pub fn validate(path: &Path) -> DomainResult<PluginManifest> {
    let path = if path.is_dir() {
        path.join("plugin.json")
    } else {
        path.to_owned()
    };
    read_manifest(&path).map(|(manifest, _)| manifest)
}

fn json_path(pointer: &str) -> String {
    if pointer.starts_with('$') {
        return pointer.to_owned();
    }
    let mut out = String::from("$");
    for part in pointer.split('/').skip(1) {
        let key = part.replace("~1", "/").replace("~0", "~");
        if key.parse::<usize>().is_ok() {
            out.push_str(&format!("[{key}]"));
        } else if !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            out.push('.');
            out.push_str(&key);
        } else {
            out.push_str(&format!("[{}]", json!(key)));
        }
    }
    out
}

/// Retain the original protocol error and pointer. Add a human-readable JSON
/// path, including for byte/encoding failures that precede schema validation.
pub fn diagnostic(error: &DomainError) -> Value {
    let mut error = error.clone();
    if error.issues.is_empty() {
        let hint = match error.code {
            ErrorCode::InvalidUtf8 => "Save the manifest as UTF-8.",
            ErrorCode::DepthExceeded => "Reduce nested objects and arrays.",
            ErrorCode::PayloadTooLarge => "Reduce the manifest or entry file to the size limit.",
            ErrorCode::HostNotRunning => "Start DoTools and retry.",
            _ => "Check the input path, file permissions and plugin schema.",
        };
        error.issues.push(ValidationIssue::new(
            "$",
            error.code.to_jsonrpc_code().to_string(),
            &error.message,
            Some(hint.into()),
        ));
    }
    let mut output = json!(error);
    for (i, issue) in error.issues.iter().enumerate() {
        output["issues"][i]["json_path"] = Value::String(json_path(&issue.path));
        if issue.suggestion.is_none() {
            output["issues"][i]["suggestion"] =
                json!("Check the field against dotools://schema/plugin.");
        }
    }
    output
}

fn project_id(dir: &Path) -> String {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let mut id = String::new();
    for c in name.chars().take(64) {
        if c.is_ascii_alphanumeric() {
            id.push(c.to_ascii_lowercase());
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
    }
    let id = id.trim_end_matches('-');
    if id.len() < 2 {
        format!("plugin-{}", &sha256_hex(name.as_bytes())[..10])
    } else {
        id.to_owned()
    }
}

fn template(id: &str, kind: PluginKind) -> DomainResult<String> {
    let mut m = json!({
        "schema_version":CURRENT_SCHEMA_VERSION, "api_version":CURRENT_API_VERSION,
        "id":id, "name":id, "version":"1.0.0",
        "runtime":"declarative", "triggers":[{"type":"keyword","keywords":[id]}]
    });
    match kind {
        PluginKind::Shortcut => {
            m["kind"] = json!("shortcut");
            m["permissions"] = json!([{"kind":"open_url","schemes":["https"]}]);
            m["action"] = json!({"type":"open_url","url":"https://example.com/"});
        }
        PluginKind::Workflow => {
            m["kind"] = json!("workflow");
            m["permissions"] = json!([{"kind":"open_url","schemes":["https"]}]);
            m["workflow"] = json!({"steps":[
                {"id":"open-docs","action":{"type":"open_url","url":"https://github.com/liangmang-ai/dotools"}},
                {"id":"handover","action":{"type":"prompt_handover","message":format!("Opened target for {id}; continue manually.")}}
            ]});
        }
        PluginKind::Js => {
            m["kind"] = json!("plugin");
            m["runtime"] = json!("js");
            m["entry"] = json!("main.js");
        }
    }
    let manifest = parse_strict_plugin_bytes(m.to_string().as_bytes())?;
    let (canonical, _) = canonical_manifest_json_and_hash(&manifest)?;
    parse_strict_plugin_bytes(canonical.as_bytes())?;
    Ok(canonical)
}

const MAIN_JS: &str = r#"function main(input) {
    return { view: "detail", title: "Hello from DoTools", body: input || "Type a message" };
}
"#;

pub fn init(dir: &Path, kind: PluginKind) -> DomainResult<PathBuf> {
    fs::create_dir_all(dir).map_err(io_error)?;
    let id = project_id(&dir.canonicalize().map_err(io_error)?);
    let manifest = template(&id, kind)?;
    let mut readme = format!(
        "# {id}\n\nEdit `plugin.json` to customize the keyword and permissions.\n\n\
        - `dotools plugin validate .` checks the manifest.\n\
        - `dotools plugin dev .` watches the manifest and asks the host for a dry run.\n\
        - `dotools plugin pack . --out ../{id}.bundle.json` creates a portable bundle.\n"
    );
    if kind == PluginKind::Js {
        readme.push_str("\nEdit `main.js`. The isolated worker calls synchronous `main(input)` and expects a ViewSpec. Bundle dependencies into this file. The development dry run checks the manifest without executing JavaScript.\n");
    }
    let mut files = vec![("README.md", readme.as_str())];
    if kind == PluginKind::Js {
        files.push(("main.js", MAIN_JS));
    }
    files.push(("plugin.json", &manifest));
    let mut created = Vec::new();
    for (name, contents) in files {
        let path = dir.join(name);
        let write = File::create_new(&path).and_then(|mut file| {
            created.push(path);
            file.write_all(contents.as_bytes())
        });
        if let Err(error) = write {
            for path in created {
                let _ = fs::remove_file(path);
            }
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                let message = format!(
                    "{name} already exists. Use a new directory or run dotools plugin validate on the existing project."
                );
                return Err(DomainError::validation(
                    message,
                    vec![ValidationIssue::new(
                        "$",
                        "file_exists",
                        format!("Cannot overwrite {name}"),
                        Some(
                            "Choose an empty directory or run dotools plugin validate DIR.".into(),
                        ),
                    )],
                ));
            }
            return Err(io_error(error));
        }
    }
    Ok(dir.join("plugin.json"))
}

/// Prints a single JSON result or diagnostic for one-shot commands. The caller
/// can map the returned error to a nonzero process exit status.
pub async fn run_plugin_command(
    command: PluginCommand,
    send: impl AsyncFn(IpcCommand) -> DomainResult<IpcPayload>,
) -> DomainResult<()> {
    let result = match command {
        PluginCommand::Init { dir, kind } => init(&dir, kind).map(|path| json!({"created":path})),
        PluginCommand::Validate { path } => validate(&path).map(|m| validation_report(&m)),
        PluginCommand::Pack { dir, out } => {
            pack(&dir, &out).map(|hash| json!({"out":out,"sha256":hash}))
        }
        PluginCommand::Dev { dir } => dev(&dir, send).await.map(|()| json!({"watching":false})),
    };
    match result {
        Ok(value) => {
            println!("{value}");
            Ok(())
        }
        Err(error) => {
            eprintln!("{}", diagnostic(&error));
            Err(error)
        }
    }
}

fn validation_report(m: &PluginManifest) -> Value {
    json!({"valid":true,"id":m.id,"version":m.version,"warnings":m.runtime_warnings(),"preflight":m.preflight()})
}

#[cfg(test)]
mod tests;
