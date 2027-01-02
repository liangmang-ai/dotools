use super::*;

#[test]
fn manifest_limits_cover_combined_triggers_aliases_and_unicode() {
    let mut value = shortcut("repo", "dt");
    value["triggers"][0]["keywords"] =
        json!((0..12000).map(|i| format!("k{i}")).collect::<Vec<_>>());
    assert!(parse_strict_plugin_str(&value.to_string()).is_err());
    value["triggers"][0]["keywords"] = json!(vec!["x"; 15]);
    value["triggers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"prefix", "keywords":["站".repeat(64)]}));
    assert!(parse_strict_plugin_str(&value.to_string()).is_ok());
    value["metadata"] = json!({"aliases":"one,two"});
    assert!(parse_strict_plugin_str(&value.to_string()).is_err());
    value["metadata"] = json!({});
    value["triggers"][1]["keywords"][0] = json!("站".repeat(65));
    assert!(parse_strict_plugin_str(&value.to_string()).is_err());
}

#[test]
fn automatic_creation_limit_is_client_scoped_and_covers_drafts() {
    let h = host();
    let m = &h.manager;
    for i in 0..32 {
        let name = format!("app{i}");
        m.create_plugin(A, &shortcut(&name, &name).to_string(), false)
            .unwrap();
    }
    let staged = draft(m.create_plugin(A, &low(), true).unwrap());
    assert_eq!(
        m.commit_draft(A, &staged.draft_id, 1).unwrap_err().code,
        ErrorCode::QuotaExceeded
    );
    assert_eq!(
        m.create_plugin(A, &low(), false).unwrap_err().code,
        ErrorCode::QuotaExceeded
    );
    assert_eq!(
        m.create_plugin(A, &high(), false).unwrap_err().code,
        ErrorCode::QuotaExceeded
    );
    mutated(m.delete_plugin(A, "app0", 1).unwrap());
    mutated(
        m.create_plugin(A, &shortcut("another", "another").to_string(), false)
            .unwrap(),
    );
    assert_eq!(
        m.restore_plugin(B, "app0", 2, None).unwrap_err().code,
        ErrorCode::QuotaExceeded
    );
    assert!(matches!(
        m.create_plugin(B, &low(), false).unwrap(),
        IpcPayload::PluginMutated { .. }
    ));
}
