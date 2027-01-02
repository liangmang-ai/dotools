use super::*;

#[test]
fn recreate_locally_uses_next_revision_and_does_not_overwrite_live_items() {
    let h = host();
    let m = &h.manager;
    m.create_plugin(A, &low(), false).unwrap();
    mutated(m.delete_plugin(A, "repo", 1).unwrap());
    let record = m.create_local_shortcut_internal(&low()).unwrap();
    assert_eq!(record.active_revision, 3);
    assert_eq!(record.origin, PluginOrigin::UserManual);
    assert_eq!(
        m.create_local_shortcut_internal(&low()).unwrap_err().code,
        ErrorCode::RevisionConflict
    );
    assert!(h.store.get_plugin_revision("repo", 1).unwrap().is_some());
}

#[tokio::test]
async fn recreate_from_mcp_advances_the_tombstone_revision() {
    let h = host();
    let m = &h.manager;
    m.create_plugin(A, &low(), false).unwrap();
    mutated(m.delete_plugin(A, "repo", 1).unwrap());
    let candidate = shortcut("repo", "new").to_string();
    let test = m
        .test_plugin(
            B.client_id,
            TestPluginTarget::CandidateJson {
                manifest_json: candidate.clone(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(test.valid && !test.requires_approval);
    let first = m.create_plugin(B, &candidate, false).unwrap();
    let record = mutated(first);
    assert_eq!(record.active_revision, 3);
    assert_eq!(record.origin, PluginOrigin::AiCreated);
    assert_eq!(record.created_by_client.as_deref(), Some(B.client_id));
    assert_eq!(
        m.create_plugin(A, &low(), false).unwrap_err().code,
        ErrorCode::RevisionConflict
    );
    assert_eq!(m.get_plugin("repo").unwrap(), record);
}

#[test]
fn manual_items_require_a_separate_write_grant() {
    let h = host();
    let m = &h.manager;
    let initial = m.create_local_shortcut_internal(&low()).unwrap();
    let change = || m.update_plugin(A, "repo", &shortcut("repo", "new").to_string(), 1, None);
    assert_eq!(change().unwrap_err().code, ErrorCode::PermissionDenied);
    assert_eq!(
        m.toggle_plugin(A, "repo", false, 1).unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        m.delete_plugin(B, "repo", 1).unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        m.restore_plugin(A, "repo", 1, Some(1)).unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(m.get_plugin("repo").unwrap(), initial);
    let mut grants = h.store.get_or_create_client_grants(A.client_id).unwrap();
    grants.allow_manual_plugin_write = true;
    h.store.save_client_grants(&grants).unwrap();
    assert_eq!(
        m.update_plugin(A, "repo", &high(), 1, None)
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );
    let changed = mutated(change().unwrap());
    assert_eq!(changed.origin, PluginOrigin::UserManual);
    assert!(changed.modified_by_ai);
    assert_eq!(m.take_new_shortcut_internal().unwrap(), changed);
    assert_eq!(
        m.delete_plugin(B, "repo", 2).unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    m.undo_ai_change_internal("repo", 2).unwrap();
    let restored = m.get_plugin("repo").unwrap();
    assert_eq!(restored.content_hash, initial.content_hash);
    assert!(!restored.modified_by_ai);
    mutated(m.toggle_plugin(A, "repo", false, 3).unwrap());
    mutated(m.delete_plugin(A, "repo", 4).unwrap());
    assert!(m.create_plugin(B, &low(), false).is_err());
    assert!(m.undo_ai_change_internal("repo", 4).is_err());
    m.undo_ai_change_internal("repo", 5).unwrap();
    assert_eq!(m.get_plugin("repo").unwrap().status, PluginStatus::Disabled);
    grants.allow_manual_plugin_write = false;
    h.store.save_client_grants(&grants).unwrap();
    assert_eq!(
        m.toggle_plugin(A, "repo", true, 6).unwrap_err().code,
        ErrorCode::PermissionDenied
    );
}
