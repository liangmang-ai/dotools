use super::*;
use clap::Parser;
use dotools_protocol::{TestPluginResult, TestPluginTarget};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Project(PathBuf);
impl Project {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "dotools-cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Parser)]
enum Root {
    #[command(subcommand)]
    Plugin(PluginCommand),
}

#[test]
fn clap_mounts_under_plugin_and_requires_out() {
    let Root::Plugin(cmd) = Root::try_parse_from(["dotools", "plugin", "init", "demo"]).unwrap();
    assert!(matches!(
        cmd,
        PluginCommand::Init {
            kind: PluginKind::Shortcut,
            ..
        }
    ));
    let Root::Plugin(cmd) =
        Root::try_parse_from(["dotools", "plugin", "init", "demo", "--kind", "js"]).unwrap();
    assert!(matches!(
        cmd,
        PluginCommand::Init {
            kind: PluginKind::Js,
            ..
        }
    ));
    for name in ["validate", "dev"] {
        Root::try_parse_from(["dotools", "plugin", name, "demo"]).unwrap();
    }
    assert!(Root::try_parse_from(["dotools", "plugin", "pack", "demo"]).is_err());
    Root::try_parse_from(["dotools", "plugin", "pack", "demo", "--out", "bundle.json"]).unwrap();
}

#[test]
fn launch_policy_offline_validation_warns_without_reading_the_document() {
    let project = Project::new();
    let path = init(&project.0.join("files"), PluginKind::Shortcut).unwrap();
    let mut m = json!(validate(&path).unwrap());
    m["permissions"] = json!([{"kind":"open_path","allowed_roots":[project.0]}]);
    for (name, blocked) in [("sample.docm", true), ("sample.pdf", false)] {
        m["action"] = json!({"type":"open_path","path":project.0.join(name)});
        fs::write(&path, m.to_string()).unwrap();
        let warnings = validate(&path).unwrap().runtime_warnings();
        assert_eq!(warnings.iter().any(|w| w.contains("file type")), blocked);
        assert!(!warnings.join(" ").contains("sample"));
    }
}

#[test]
fn all_templates_pass_the_host_validator_and_round_trip() {
    let project = Project::new();
    for (kind, name) in [
        (PluginKind::Shortcut, "我的插件"),
        (PluginKind::Workflow, "Multi Step"),
        (PluginKind::Js, "J"),
    ] {
        let dir = project.0.join(name);
        let path = init(&dir, kind).unwrap();
        let manifest = parse_strict_plugin_bytes(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(manifest, validate(&path).unwrap());
        assert_eq!(manifest, validate(&dir).unwrap());
        assert!(dir.join("README.md").is_file());
        match kind {
            PluginKind::Shortcut => assert!(manifest.action.is_some()),
            PluginKind::Workflow => assert_eq!(manifest.workflow.unwrap().steps.len(), 2),
            PluginKind::Js => assert!(
                fs::read_to_string(dir.join(manifest.entry.unwrap()))
                    .unwrap()
                    .contains("function main(input)")
            ),
        }
    }
}

#[test]
fn offline_validation_includes_preflight_and_never_claims_a_host_dry_run() {
    let project = Project::new();
    let path = init(&project.0, PluginKind::Js).unwrap();
    let report = validation_report(&validate(&path).unwrap());
    assert_eq!(report["valid"], true);
    assert!(report["warnings"].to_string().contains("JS"));
    let p = &report["preflight"];
    assert_eq!(p["activatable"], false);
    assert_eq!(p["host_checked"], false);
    assert_eq!(p["simulated"], false);
    assert_eq!(p["reason_codes"][0], "js_disabled");
    assert_eq!(p["triggers"][0]["available"], false);
}

#[test]
fn populated_project_preflight_names_the_conflict_and_gives_recovery_steps() {
    for kind in [PluginKind::Shortcut, PluginKind::Workflow, PluginKind::Js] {
        let project = Project::new();
        let path = init(&project.0, kind).unwrap();
        let before = fs::read(&path).unwrap();
        let error = init(&project.0, kind).unwrap_err();
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(
            error.message.contains("README.md") && error.message.contains("plugin validate"),
            "{error}"
        );
        assert_eq!(diagnostic(&error)["issues"][0]["code"], "file_exists");
        assert!(validate(&project.0).is_ok());
    }
}

#[test]
fn init_never_overwrites_or_leaves_partial_project() {
    let p = Project::new();
    let path = p.0.join("plugin.json");
    fs::write(&path, b"existing").unwrap();
    assert!(init(&p.0, PluginKind::Js).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "existing");
    assert!(!p.0.join("main.js").exists());
    assert!(!p.0.join("README.md").exists());
}

#[test]
fn validation_preserves_duplicate_and_permission_diagnostics() {
    let p = Project::new();
    let path = init(&p.0, PluginKind::Shortcut).unwrap();
    let mut manifest = json!(validate(&path).unwrap());
    manifest["permissions"] = json!([]);
    fs::write(&path, manifest.to_string()).unwrap();
    let error = validate(&path).unwrap_err();
    assert_eq!(error.code, ErrorCode::ValidationFailed);
    let issue = &diagnostic(&error)["issues"][0];
    assert_eq!(issue["code"], "undeclared_permission");
    assert!(issue["json_path"].as_str().unwrap().starts_with("$.action"));
    assert!(!issue["suggestion"].as_str().unwrap().is_empty());
    fs::write(&path, br#"{"action":{"url":"a","url":"b"}}"#).unwrap();
    let error = validate(&path).unwrap_err();
    assert_eq!(error.code, ErrorCode::DuplicateKey);
    assert_eq!(diagnostic(&error)["issues"][0]["code"], "duplicate_key");
    for (bytes, code) in [
        (vec![0xff], ErrorCode::InvalidUtf8),
        (
            vec![b' '; MAX_PLUGIN_JSON_BYTES + 1],
            ErrorCode::PayloadTooLarge,
        ),
    ] {
        fs::write(&path, bytes).unwrap();
        let error = validate(&path).unwrap_err();
        assert_eq!(error.code, code);
        assert_eq!(diagnostic(&error)["issues"][0]["json_path"], "$");
    }
}

#[test]
fn pack_is_deterministic_verifiable_and_excludes_unlisted_files() {
    let p = Project::new();
    let out = p.0.join("bundle.json");
    let path = init(&p.0, PluginKind::Js).unwrap();
    fs::write(p.0.join(".env"), "do-not-pack").unwrap();
    let digest = pack(&p.0, &out).unwrap();
    let bytes = fs::read(&out).unwrap();
    assert_eq!(digest, sha256_hex(&bytes));
    assert_eq!(
        verify_bundle(&bytes, &digest).unwrap(),
        validate(&path).unwrap()
    );
    assert!(!String::from_utf8_lossy(&bytes).contains("do-not-pack"));
    assert_eq!(pack(&p.0, &out).unwrap(), digest);
    let mut bundle: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(bundle["files"]["main.js"], MAIN_JS);
    assert_eq!(
        bundle["manifest_sha256"],
        sha256_hex(bundle["manifest_json"].as_str().unwrap().as_bytes())
    );
    bundle["manifest_sha256"] = json!("tampered");
    let bad = serde_json::to_vec_pretty(&bundle).unwrap();
    assert!(verify_bundle(&bad, &digest).is_err());
    assert!(verify_bundle(&bad, &sha256_hex(&bad)).is_err());
    fs::write(
        p.0.join("main.js"),
        "function main(input) { return input; }",
    )
    .unwrap();
    assert_ne!(pack(&p.0, &out).unwrap(), digest);
    assert!(pack(&p.0, &path).is_err());
    assert!(pack(&p.0, &p.0.join("main.js")).is_err());
}

#[test]
fn pack_canonicalizes_l1_and_preserves_last_output_on_failure() {
    let p = Project::new();
    let path = init(&p.0, PluginKind::Workflow).unwrap();
    let out = p.0.join("bundle.json");
    let digest = pack(&p.0, &out).unwrap();
    fs::write(
        &path,
        serde_json::to_vec(&validate(&path).unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(pack(&p.0, &out).unwrap(), digest);
    fs::write(&path, r#"{"id":"a","id":"b"}"#).unwrap();
    assert_eq!(pack(&p.0, &out).unwrap_err().code, ErrorCode::DuplicateKey);
    verify_bundle(&fs::read(out).unwrap(), &digest).unwrap();
}

#[cfg(unix)]
#[test]
fn pack_rejects_symlinked_js_and_missing_entry() {
    let p = Project::new();
    init(&p.0, PluginKind::Js).unwrap();
    let path = p.0.join("main.js");
    let out = p.0.join("bundle.json");
    fs::remove_file(&path).unwrap();
    assert_eq!(pack(&p.0, &out).unwrap_err().code, ErrorCode::NotFound);
    std::os::unix::fs::symlink("README.md", path).unwrap();
    assert_eq!(
        pack(&p.0, &out).unwrap_err().code,
        ErrorCode::ValidationFailed
    );
    assert!(!out.exists());
}

#[tokio::test]
async fn dev_sync_only_sends_the_validated_candidate_and_propagates_host_errors() {
    let p = Project::new();
    let path = init(&p.0, PluginKind::Shortcut).unwrap();
    let raw = format!(" {}\n", fs::read_to_string(&path).unwrap());
    fs::write(&path, &raw).unwrap();
    let result = sync_once(&p.0, async |command| {
        let target = TestPluginTarget::CandidateJson {
            manifest_json: raw.clone(),
        };
        assert_eq!(
            command,
            IpcCommand::TestPlugin {
                target,
                mock_input: None
            }
        );
        let result: TestPluginResult = serde_json::from_value(json!({
            "valid":true, "dry_run":true, "detected_permissions":[], "requires_approval":false
        }))
        .unwrap();
        Ok(IpcPayload::TestResult { result })
    })
    .await
    .unwrap();
    assert!(result.valid && result.dry_run);
    let err = sync_once(&p.0, async |_| {
        Err(DomainError::new(ErrorCode::HostNotRunning, "offline"))
    })
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::HostNotRunning);
    fs::write(&path, r#"{"id":1,"id":2}"#).unwrap();
    let err = sync_once(&p.0, async |_| panic!("invalid inputs stay local"))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::DuplicateKey);
}

#[tokio::test]
async fn developer_watch_survives_editor_rename_and_invalid_intermediate_save() {
    let project = Project::new();
    let path = init(&project.0, PluginKind::Shortcut).unwrap();
    let initial = fs::read_to_string(&path).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let watch = dev(&project.0, async |command| {
        let IpcCommand::TestPlugin {
            target: TestPluginTarget::CandidateJson { manifest_json },
            ..
        } = command
        else {
            panic!()
        };
        tx.send(manifest_json).unwrap();
        Err(DomainError::new(ErrorCode::HostNotRunning, "offline"))
    });
    let edit = async {
        assert_eq!(rx.recv().await.unwrap(), initial);
        fs::write(&path, "{").unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(550)).await;
        let next = format!("{initial}\n");
        let temp = project.0.join("save.tmp");
        fs::write(&temp, &next).unwrap();
        fs::rename(temp, &path).unwrap();
        assert_eq!(rx.recv().await.unwrap(), next);
    };
    tokio::select! {
        result = watch => panic!("watch stopped: {result:?}"),
        () = edit => (),
        () = tokio::time::sleep(std::time::Duration::from_secs(6)) => panic!("no rescan after rename"),
    }
}
