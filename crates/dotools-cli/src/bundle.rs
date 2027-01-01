//! Version 1 bundles contain only a canonical manifest and the single built
//! entry point named by it. Never recursively archive a working directory.
//! The returned SHA-256 covers the exact UTF-8 bundle bytes, including code.
use super::{io_error, read_bounded, read_manifest};
use dotools_protocol::{
    DomainError, DomainResult, ErrorCode, MAX_PLUGIN_JSON_BYTES, PluginManifest, PluginRuntime,
    canonical_manifest_json_and_hash, parse_strict_plugin_bytes, sha256_hex,
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::Write,
    path::{Component, Path, PathBuf},
};

fn invalid(message: &str) -> DomainError {
    DomainError::new(ErrorCode::ValidationFailed, message)
}

fn entry_path(dir: &Path, entry: &str) -> DomainResult<PathBuf> {
    let mut path = dir.to_owned();
    for part in Path::new(entry).components() {
        let Component::Normal(name) = part else {
            return Err(invalid("Entry must be relative to the plugin directory"));
        };
        path.push(name);
        if path.symlink_metadata().map_err(io_error)?.is_symlink() {
            return Err(invalid("Refusing to pack a linked entry point"));
        }
    }
    Ok(path)
}

fn encode(manifest: &PluginManifest, source: Option<&str>) -> DomainResult<Vec<u8>> {
    let (canonical, hash) = canonical_manifest_json_and_hash(manifest)?;
    parse_strict_plugin_bytes(canonical.as_bytes())?;
    let mut files = json!({});
    match (manifest.runtime, &manifest.entry, source) {
        (PluginRuntime::Declarative, _, None) => (),
        (PluginRuntime::Js, Some(entry), Some(js)) if !js.trim().is_empty() => {
            if js.len() > MAX_PLUGIN_JSON_BYTES {
                return Err(DomainError::new(
                    ErrorCode::PayloadTooLarge,
                    "JS entry exceeds the worker limit",
                ));
            }
            files[entry] = json!(js);
        }
        (PluginRuntime::Stdio, _, _) => {
            return Err(DomainError::new(
                ErrorCode::PlatformUnsupported,
                "L3 executable bundles are not supported",
            ));
        }
        _ => return Err(invalid("Expected one nonempty UTF-8 JS entry point")),
    }
    let bundle = json!({
        "files":files, "format_version":1, "manifest_json":canonical, "manifest_sha256":hash
    });
    serde_json::to_vec_pretty(&bundle)
        .map_err(|_| DomainError::new(ErrorCode::Internal, "Cannot encode bundle"))
}

/// Verify both the complete file digest and the canonical internal form.
/// This checks integrity against a supplied digest, not publisher identity.
pub fn verify_bundle(bytes: &[u8], expected_sha256: &str) -> DomainResult<PluginManifest> {
    if sha256_hex(bytes) != expected_sha256 {
        return Err(invalid("Bundle SHA-256 mismatch"));
    }
    let bundle: Value =
        serde_json::from_slice(bytes).map_err(|_| invalid("Invalid bundle JSON"))?;
    let raw = bundle["manifest_json"]
        .as_str()
        .ok_or_else(|| invalid("Missing manifest_json"))?;
    let manifest = parse_strict_plugin_bytes(raw.as_bytes())?;
    let source = manifest
        .entry
        .as_ref()
        .and_then(|entry| bundle["files"][entry].as_str());
    if encode(&manifest, source)? != bytes {
        return Err(invalid("Noncanonical bundle or incorrect manifest digest"));
    }
    Ok(manifest)
}

pub fn pack(dir: &Path, out: &Path) -> DomainResult<String> {
    let dir = dir.canonicalize().map_err(io_error)?;
    let manifest_path = entry_path(&dir, "plugin.json")?;
    let (manifest, _) = read_manifest(&manifest_path)?;
    let mut inputs = vec![manifest_path, dir.join("README.md")];
    let source = if manifest.runtime == PluginRuntime::Js {
        let path = entry_path(
            &dir,
            manifest
                .entry
                .as_deref()
                .ok_or_else(|| invalid("Missing JS entry"))?,
        )?;
        let data = read_bounded(&path)?;
        inputs.push(path);
        Some(
            String::from_utf8(data)
                .map_err(|_| DomainError::new(ErrorCode::InvalidUtf8, "Invalid UTF-8 JS entry"))?,
        )
    } else {
        None
    };
    if let Ok(dest) = out.canonicalize()
        && inputs.contains(&dest)
    {
        return Err(invalid("Bundle output would replace a project input"));
    }
    let bytes = encode(&manifest, source.as_deref())?;
    let hash = sha256_hex(&bytes);
    // Flush and close the temporary file before publishing the new output.
    let tmp = out.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = File::create_new(&tmp).map_err(io_error)?;
    let written = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = written.and_then(|()| fs::rename(&tmp, out)) {
        let _ = fs::remove_file(&tmp);
        return Err(io_error(err));
    }
    Ok(hash)
}
