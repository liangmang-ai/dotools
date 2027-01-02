use super::*;

#[test]
fn recreate_locally_uses_next_revision_and_does_not_overwrite_live_items() {
    let h = host();
    let m = &h.manager;
    m.create_plugin(A, &low(), false).unwrap();
    approved(m, m.delete_plugin(A, "repo", 1).unwrap());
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
async fn recreate_from_mcp_requires_approval_bound_to_the_tombstone() {
    let h = host();
    let m = &h.manager;
    m.create_local_shortcut_internal(&low()).unwrap();
    approved(m, m.delete_plugin(A, "repo", 1).unwrap());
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
    assert!(test.valid && test.requires_approval);
    let first = m.create_plugin(B, &candidate, false).unwrap();
    let stale = pending(m.create_plugin(A, &low(), false).unwrap());
    let record = approved(m, first);
    assert_eq!(record.active_revision, 3);
    assert_eq!(record.origin, PluginOrigin::AiCreated);
    assert_eq!(record.created_by_client.as_deref(), Some(B.client_id));
    assert!(
        m.decide_approval_internal(&stale.operation_id, true)
            .is_err()
    );
    assert_eq!(m.get_plugin("repo").unwrap(), record);
}
