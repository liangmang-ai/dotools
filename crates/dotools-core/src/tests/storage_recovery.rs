use super::*;

fn start(storage: Storage) -> Arc<AppService> {
    AppService::with_backends(
        storage,
        false,
        Arc::new(TestActions::default()),
        Arc::new(TestNotifier::default()),
        Arc::new(TestClipboard::default()),
    )
    .unwrap()
}

#[tokio::test]
async fn corrupt_display_rows_are_isolated_without_granting_access() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(dir.path()).unwrap();
    storage.record_mcp_connection("valid", "client").unwrap();
    storage
        .record_mcp_connection("bad-access", "client")
        .unwrap();
    let db = rusqlite::Connection::open(&storage.paths().db_path).unwrap();
    db.execute_batch(r#"
        INSERT INTO history_entries (item_id, kind, title, target_json, last_used_at)
        VALUES ('ok', '"application"', 'Notes', '{"target_kind":"application","app_id":"notes","path":"Notes"}', '2026-01-01T00:00:00Z'),
               ('bad', '"future"', 'private-marker', 'invalid', '2026-01-02T00:00:00Z');
        INSERT INTO plugins (id, name, kind, runtime, origin, status, active_revision, latest_revision,
                             content_hash, approved_permissions_json, created_at, updated_at)
        VALUES ('ok', 'valid', '"shortcut"', '"declarative"', '"user_manual"', '"disabled"', 1, 1, 'h', '[]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
               ('bad', 'private-marker', '"shortcut"', '"declarative"', '"user_manual"', '"future"', 1, 1, 'h', '[]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
        UPDATE mcp_clients SET grants_json='private-marker' WHERE client_id='bad-access';
    "#).unwrap();
    drop(db);
    drop(storage);
    let service = start(Storage::open(dir.path()).unwrap());
    let history = service.list_recent_history_ui(1).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].title, "Notes");
    let plugins = service.list_shortcuts_ui(false).unwrap();
    assert_eq!(plugins.len(), 1);
    assert_eq!(plugins[0].id, "ok");
    let grants = service.list_mcp_client_access_ui().unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].grants.client_id, "valid");
    assert!(
        service
            .storage
            .get_or_create_client_grants("bad-access")
            .is_err()
    );
    assert!(service.plugin_record_ui("bad").is_err());
    let report = serde_json::to_value(service.diagnostics_report().await.unwrap()).unwrap();
    assert_eq!(report["storage_degraded"], true);
    assert!(!report.to_string().contains("private-marker"));
}

#[tokio::test]
async fn failed_initial_index_query_does_not_prevent_diagnostics_or_hide_sql_errors() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(dir.path()).unwrap();
    rusqlite::Connection::open(&storage.paths().db_path)
        .unwrap()
        .execute_batch("DROP TABLE history_entries")
        .unwrap();
    let service = start(storage);
    assert!(service.list_recent_history_ui(5).is_err());
    let report = serde_json::to_value(service.diagnostics_report().await.unwrap()).unwrap();
    assert_eq!(report["storage_degraded"], true);
}

#[test]
fn unreadable_plugins_reserve_one_slot_but_do_not_block_creation() {
    use dotools_plugin::MutationContext;
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(dir.path()).unwrap();
    let db = rusqlite::Connection::open(&storage.paths().db_path).unwrap();
    let service = start(storage);
    let manifest = |id: &str| {
        serde_json::json!({
        "schema_version":1,"api_version":1,"version":"1.0.0","id":id,"name":id,
        "kind":"shortcut","runtime":"declarative","triggers":[{"type":"keyword","keywords":[id]}],
        "permissions":[{"kind":"open_url","schemes":["https"]}],
        "action":{"type":"open_url","url":"https://example.org"}
    }).to_string()
    };
    service
        .create_local_shortcut_ui(&manifest("broken"))
        .unwrap();
    db.execute("UPDATE plugins SET status='bad' WHERE id='broken'", [])
        .unwrap();
    service
        .create_local_shortcut_ui(&manifest("other"))
        .unwrap();
    let create = |id: &str| {
        service.plugins.create_plugin(
            MutationContext {
                client_id: "agent",
                idempotency_key: None,
            },
            &manifest(id),
            false,
        )
    };
    for i in 0..31 {
        create(&format!("checked{i}")).unwrap();
    }
    assert_eq!(
        create("extra").unwrap_err().code,
        dotools_protocol::ErrorCode::QuotaExceeded
    );
    assert!(service.plugin_record_ui("broken").is_err());
    assert_eq!(service.unreadable_shortcuts_ui().unwrap(), ["broken"]);
    assert!(service.discard_shortcut_ui("other").is_err());
    db.execute("UPDATE plugins SET locked=1 WHERE id='broken'", [])
        .unwrap();
    assert!(service.discard_shortcut_ui("broken").is_err());
    db.execute("UPDATE plugins SET locked=0 WHERE id='broken'", [])
        .unwrap();
    service.discard_shortcut_ui("broken").unwrap();
    assert!(service.unreadable_shortcuts_ui().unwrap().is_empty());
    create("extra").unwrap();
    assert!(
        service
            .create_local_shortcut_ui(&manifest("broken"))
            .is_err()
    );
    drop(service);
    let reopened = start(Storage::open(dir.path()).unwrap());
    assert!(reopened.unreadable_shortcuts_ui().unwrap().is_empty());
    assert!(reopened.plugin_record_ui("other").is_ok());
}

#[test]
fn recent_results_preserve_launch_order_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(dir.path()).unwrap();
    let db = rusqlite::Connection::open(&storage.paths().db_path).unwrap();
    db.execute_batch(r#"
        INSERT INTO history_entries (item_id, kind, title, target_json, use_count, last_used_at)
        VALUES ('recent', '"file"', 'Report', '{"target_kind":"file","path":"/new/Report"}', 1, strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
               ('older', '"file"', 'Report', '{"target_kind":"file","path":"/old/Report"}', 1, strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-1 year'));
    "#).unwrap();
    drop(storage);
    let service = start(Storage::open(dir.path()).unwrap());
    for query in ["", "Report"] {
        let items = service.search_local(query, 10).unwrap();
        assert_eq!(
            items.iter().map(|v| v.id.0.as_str()).collect::<Vec<_>>(),
            ["recent", "older"]
        );
    }
    assert_eq!(
        service
            .home_grid_snapshot_ui(10)
            .unwrap()
            .iter()
            .map(|item| item.id.0.as_str())
            .collect::<Vec<_>>(),
        ["recent", "older"]
    );
}

#[test]
fn damaged_current_revisions_do_not_block_other_shortcuts_or_hide_valid_history() {
    use dotools_plugin::MutationContext;
    use dotools_storage::PluginStore;
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(dir.path()).unwrap();
    let db = rusqlite::Connection::open(&storage.paths().db_path).unwrap();
    let service = start(storage);
    let manifest = |id: &str| {
        serde_json::json!({
        "schema_version":1,"api_version":1,"version":"1.0","id":id,"name":id,
        "kind":"shortcut","runtime":"declarative","triggers":[{"type":"keyword","keywords":[id]}],
        "permissions":[{"kind":"open_url","schemes":["https"]}],
        "action":{"type":"open_url","url":"https://example.org"}
    }).to_string()
    };
    for id in ["broken", "bad-time", "bad-state", "bad-hash", "old-history"] {
        service.create_local_shortcut_ui(&manifest(id)).unwrap();
    }
    let current = service.plugin_record_ui("old-history").unwrap();
    service
        .manage_shortcut_ui(&current, crate::ShortcutChange::Toggle(false))
        .unwrap();
    db.execute_batch("
        UPDATE plugin_revisions SET manifest_json='bad' WHERE plugin_id IN ('broken','old-history') AND revision=1;
        UPDATE plugin_revisions SET created_at='bad' WHERE plugin_id='bad-time';
        UPDATE plugin_revisions SET revision_status='bad' WHERE plugin_id='bad-state';
        UPDATE plugin_revisions SET content_hash='bad' WHERE plugin_id='bad-hash';
    ").unwrap();

    service
        .create_local_shortcut_ui(&manifest("manual"))
        .unwrap();
    service
        .plugins
        .create_plugin(MutationContext::new("client"), &manifest("agent"), false)
        .unwrap();
    let mut damaged = service.unreadable_shortcuts_ui().unwrap();
    damaged.sort();
    assert_eq!(damaged, ["bad-hash", "bad-state", "bad-time", "broken"]);
    assert_eq!(
        service.storage.plugin_inventory().unwrap().occupied_slots(),
        5
    );
    assert!(
        service
            .list_shortcuts_ui(false)
            .unwrap()
            .iter()
            .any(|r| r.id == "old-history")
    );
    assert!(service.plugins.execution_snapshot("broken").is_err());
    assert!(service.discard_shortcut_ui("old-history").is_err());

    db.execute(
        "UPDATE plugin_revisions SET revision_status=NULL WHERE plugin_id='bad-state'",
        [],
    )
    .unwrap();
    assert!(service.discard_shortcut_ui("bad-state").is_err());
    db.execute("UPDATE plugins SET locked=1 WHERE id='broken'", [])
        .unwrap();
    assert!(service.discard_shortcut_ui("broken").is_err());
    db.execute("UPDATE plugins SET locked=0 WHERE id='broken'", [])
        .unwrap();
    service.discard_shortcut_ui("broken").unwrap();
    assert!(service.plugin_record_ui("broken").is_err());
    assert_eq!(
        service.storage.plugin_inventory().unwrap().occupied_slots(),
        3
    );
    let retained: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM plugin_revisions WHERE plugin_id='broken'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(retained, 1);
    db.execute_batch("ALTER TABLE plugin_revisions RENAME TO unrelated")
        .unwrap();
    assert!(service.unreadable_shortcuts_ui().is_err());
    assert!(
        service
            .create_local_shortcut_ui(&manifest("blocked"))
            .is_err()
    );
}
