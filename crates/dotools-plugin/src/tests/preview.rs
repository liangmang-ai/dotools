use super::*;

async fn preview(m: Value) -> TestPluginResult {
    host()
        .manager
        .test_plugin(
            A.client_id,
            TestPluginTarget::CandidateJson {
                manifest_json: m.to_string(),
            },
            None,
        )
        .await
        .unwrap()
}

fn delay_workflow() -> Value {
    let mut m = shortcut("example.steps", "steps");
    m.as_object_mut().unwrap().remove("action");
    m["workflow"] = json!({"max_duration_ms": 100, "steps":[
        {"id":"first","action":{"type":"delay","duration_ms":60}},
        {"id":"second","action":{"type":"delay","duration_ms":20}}
    ]});
    m
}

#[tokio::test]
async fn preflight_reports_mixed_trigger_support_without_dispatching_actions() {
    let mut m = shortcut("example.trigger", "test");
    m["permissions"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"clipboard_read"}));
    m["triggers"] = json!([
        {"type":"keyword","keywords":["kkw8427"]},
        {"type":"prefix","keywords":["kkp8427"]},
        {"type":"regex","pattern":"^rx8427$"},
        {"type":"hotkey","accelerator":"Ctrl+Shift+F10"},
        {"type":"clipboard","content_types":["text"]}
    ]);
    let result = preview(m).await;
    assert!(
        result.valid && result.dry_run && result.warnings.len() >= 3,
        "{result:?}"
    );
    let p = &json!(result)["preflight"];
    assert_eq!(p["activatable"], true);
    assert_eq!(p["simulated"], true);
    assert_eq!(p["host_checked"], true);
    for (index, kind) in ["keyword", "prefix", "regex", "hotkey", "clipboard"]
        .into_iter()
        .enumerate()
    {
        let trigger = &p["triggers"][index];
        assert_eq!(trigger["index"], index);
        assert_eq!(trigger["kind"], kind);
        assert_eq!(trigger["available"], index < 2);
        if index >= 2 {
            assert_eq!(trigger["reason_code"], format!("{kind}_unsupported"));
            assert!(trigger["next_step"].as_str().unwrap().contains("keyword"));
        }
    }
}

#[tokio::test]
async fn preflight_distinguishes_a_valid_js_manifest_from_host_activation() {
    let manifest_json =
        include_str!("../../../../examples/plugins/temperature-converter/plugin.json");
    let h = host();
    let result = h
        .manager
        .test_plugin(
            A.client_id,
            TestPluginTarget::CandidateJson {
                manifest_json: manifest_json.into(),
            },
            Some("25"),
        )
        .await
        .unwrap();
    assert!(result.valid && result.dry_run && result.step_traces.is_empty());
    assert!(result.warnings.iter().any(|warning| warning.contains("JS")));
    let p = &json!(result)["preflight"];
    assert_eq!(p["activatable"], false);
    assert_eq!(p["simulated"], false);
    assert_eq!(p["triggers"][0]["available"], false);
    assert_eq!(p["triggers"][0]["reason_code"], "js_disabled");
    assert!(
        p["next_steps"]
            .to_string()
            .contains("dotools-plugin-worker")
    );
    assert_eq!(
        h.manager
            .create_plugin(A, manifest_json, false)
            .unwrap_err()
            .code,
        ErrorCode::PlatformUnsupported
    );
}

#[tokio::test]
async fn preflight_marks_invalid_and_conflicting_candidates_unavailable() {
    let bad = preview(json!({"id":"malformed"})).await;
    assert!(!bad.preflight.activatable && !bad.preflight.simulated);
    assert!(
        bad.preflight
            .reason_codes
            .contains(&PreflightReason::ManifestInvalid)
    );
    let h = host();
    h.manager.create_plugin(A, &low(), false).unwrap();
    let candidate = shortcut("second.repo", "dt");
    let result = h
        .manager
        .test_plugin(
            A.client_id,
            TestPluginTarget::CandidateJson {
                manifest_json: candidate.to_string(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(!result.valid && !result.preflight.activatable);
    assert_eq!(
        result.preflight.triggers[0].reason_code,
        Some(PreflightReason::KeywordConflict)
    );
    assert!(result.preflight.triggers[0].supported && !result.preflight.triggers[0].available);
}

#[tokio::test]
async fn preview_rejects_impossible_delays_and_unsafe_paths() {
    let mut m = delay_workflow();
    assert!(preview(m.clone()).await.valid);
    m["workflow"]["steps"][0]["timeout_ms"] = json!(20);
    assert!(!preview(m).await.valid);
    let mut m = delay_workflow();
    m["workflow"]["max_duration_ms"] = json!(70);
    assert!(!preview(m).await.valid);
    for id in ["a..b", "abc."] {
        assert!(!preview(shortcut(id, "dt")).await.valid);
    }
    for root in ["docs", "~/docs", "C:docs"] {
        let mut m = shortcut("example.docs", "dt");
        m["action"] = json!({"type":"open_path","path":format!("{root}/a.txt")});
        m["permissions"] = json!([{"kind":"open_path","allowed_roots":[root]}]);
        assert!(!preview(m).await.valid);
    }
}

#[tokio::test]
async fn preview_marks_unsimulated_failure_branch_without_charging_its_delay() {
    let mut m = delay_workflow();
    m["workflow"]["max_duration_ms"] = json!(70);
    m["workflow"]["steps"][0]["on_error"] = json!("skip");
    m["workflow"]["steps"][1]["when"] = json!({"kind":"step_failed","step_id":"first"});
    let result = preview(m).await;
    assert!(result.valid, "{:?}", result.issues);
    assert!(result.warnings.iter().any(|s| s.contains("step_failed")));
    assert!(
        result.step_traces[1]
            .warnings
            .iter()
            .any(|s| s.contains("step_failed"))
    );
}

#[tokio::test]
async fn foreign_path_preview_warns_about_the_target_platform_without_leaking_paths() {
    let mut m = shortcut("example.docs", "docs");
    for (root, expected) in [
        (r"C:\private-folder", "Windows"),
        (r"\\server\private-folder", "Windows"),
        ("/Users/private-folder", "macOS"),
    ] {
        let action = json!({"type":"open_path","path":format!("{root}/doc.txt")});
        m["action"] = action.clone();
        m["permissions"] = json!([{"kind":"open_path","allowed_roots":[root]}]);
        for workflow in [false, true] {
            let mut candidate = m.clone();
            if workflow {
                candidate.as_object_mut().unwrap().remove("action");
                candidate["workflow"] = json!({"steps":[{"id":"view","action":action}]});
            }
            if root.starts_with(r"\\") {
                // Exercise UNC detection without resolving a remote share.
                let m = parse_strict_plugin_str(&candidate.to_string()).unwrap();
                assert_eq!(
                    m.runtime_warnings().join(" ").contains("Windows"),
                    !cfg!(windows)
                );
                continue;
            }
            let result = preview(candidate).await;
            let warnings = result.warnings.join(" ");
            assert_eq!(
                warnings.contains(expected),
                cfg!(windows) != (expected == "Windows"),
                "{result:?}"
            );
            assert!(!warnings.contains("private-folder"));
        }
    }
}
