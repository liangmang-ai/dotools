use super::*;
use uuid::Uuid;

#[test]
fn inactive_proxy_cleanup_retains_permissions_pairings_and_owned_data() {
    let root = std::env::temp_dir().join(format!("dt-client-{}", Uuid::new_v4()));
    let store = Storage::open(&root).unwrap();
    for id in [
        "mcp-unused",
        "mcp-legacy",
        "mcp-granted",
        "mcp-owner",
        "mcp-linked",
        "mcp-fresh",
        "mcp-draft",
    ] {
        store.record_mcp_connection(id, "test").unwrap();
    }
    store
        .set_mcp_pairing("mcp-linked", "mcp-owner", true)
        .unwrap();
    let mut grants = store.get_or_create_client_grants("mcp-granted").unwrap();
    grants.allow_history_read = true;
    store.save_client_grants(&grants).unwrap();
    let mut conn = store.lock_conn().unwrap();
    conn.execute_batch(r#"
        UPDATE mcp_clients SET last_seen_at='2001-01-01T00:00:00Z' WHERE client_id!='mcp-fresh';
        UPDATE mcp_clients SET last_seen_at=NULL,updated_at='2001-01-01T00:00:00Z' WHERE client_id='mcp-legacy';
        INSERT INTO plugin_drafts(draft_id,plugin_id,status,origin,draft_revision,client_id,
            content_hash,manifest_json,expires_at,created_at,updated_at) VALUES
          ('d','p','"draft"','"ai_created"',1,'mcp-draft','h','{}','2100-01-01T00:00:00Z','2001-01-01T00:00:00Z','2001-01-01T00:00:00Z');
    "#).unwrap();
    prune_history(&mut conn).unwrap();
    let ids = operations::list_mcp_clients(&conn).unwrap();
    assert_eq!(ids.len(), 5);
    assert!(!ids.iter().any(|id| id == "mcp-unused"));
    assert!(!ids.iter().any(|id| id == "mcp-legacy"));
    drop(conn);
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn expired_decisions_and_delivery_history_preserve_unfinished_work_and_retry_budget() {
    let root = std::env::temp_dir().join(format!("dt-prune-{}", Uuid::new_v4()));
    let store = Storage::open(&root).unwrap();
    let mut conn = store.lock_conn().unwrap();
    conn.execute_batch(r#"
        WITH decisions(id,status,decided_at) AS (VALUES
            ('old','"approved"',datetime('now','-181 days')),
            ('legacy','"expired"',NULL),
            ('fresh','"rejected"',datetime('now','-179 days')),
            ('pending','"pending"',NULL),
            ('future','"unknown"','2001-01-01'))
        INSERT INTO approvals(operation_id,plugin_id,client_id,action,action_summary,target_revision,
            content_hash,requested_permissions_json,diff_summary,status,expires_at,created_at,decided_at)
        SELECT id,'sample','actor','"restore_plugin"','',1,'hash','[]','',status,'2001-01-01','2001-01-01',decided_at
        FROM decisions;
        INSERT INTO reminders(id,title,schedule_json,status,missed_policy,revision,created_at,updated_at)
        VALUES ('daily','daily','{"kind":"daily","hour":1,"minute":0,"timezone":"UTC","follow_current_timezone":false}',
            '"enabled"','"deliver_on_wake"',1,'2001-01-01','2001-01-01');
        WITH RECURSIVE days(day) AS (VALUES(1) UNION ALL SELECT day+1 FROM days WHERE day<400)
        INSERT INTO reminder_occurrences(occurrence_id,reminder_id,definition_revision,
            scheduled_for,status,permission_status,updated_at,scheduled_for_ms)
        SELECT 'daily-'||day,'daily',1,'2001-01-01T00:00:00Z','"submitted"','"granted"',
            datetime('2001-01-01','+'||day||' days'),978307200000 FROM days;
        INSERT INTO reminder_occurrences(occurrence_id,reminder_id,definition_revision,
            scheduled_for,status,permission_status,updated_at,scheduled_for_ms) VALUES
            ('due','daily',1,'2001-01-01T00:00:00Z','"scheduled"','"granted"','2001-01-01',978307200000),
            ('future','daily',1,'2001-01-01T00:00:00Z','"new_status"','"granted"','2001-01-01',978307200000),
            ('recent','daily',1,'2001-01-01T00:00:00Z','"failed"','"granted"',datetime('now','-179 days'),978307200000);
    "#).unwrap();
    prune_history(&mut conn).unwrap();
    let ids = |sql| {
        conn.prepare(sql)
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert_eq!(
        ids("SELECT operation_id FROM approvals ORDER BY operation_id"),
        ["fresh", "future", "pending"]
    );
    assert_eq!(
        ids("SELECT occurrence_id FROM reminder_occurrences ORDER BY occurrence_id"),
        ["daily-399", "daily-400", "due", "future", "recent"]
    );
    drop(conn);
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn daily_retention_retries_verified_backups_without_touching_manual_files() {
    let root = std::env::temp_dir().join(format!("dt-backups-{}", Uuid::new_v4()));
    let store = Storage::open(&root).unwrap();
    let backups = &store.paths().backups_dir;
    let version = migrations::LATEST_DB_VERSION;
    let snapshot = backups.join(format!("data_v{version}_{}.db.bak", Uuid::new_v4()));
    let manual = backups.join(format!("data_v{version}_manual.db.bak"));
    store
        .lock_conn()
        .unwrap()
        .execute("VACUUM INTO ?1", [snapshot.to_str().unwrap()])
        .unwrap();
    std::fs::copy(&snapshot, &manual).unwrap();
    let plugin = store.paths().revision_file("unused", 1);
    let notes = plugin.with_file_name("personal-notes.txt");
    std::fs::create_dir_all(plugin.parent().unwrap()).unwrap();
    std::fs::write(&plugin, "{}").unwrap();
    std::fs::write(&notes, "preserve").unwrap();
    let mut redirected = store.paths().clone();
    redirected.revisions_dir = backups.clone();
    let outside = redirected.revision_file("manual", 1);
    std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
    std::fs::write(&outside, "{}").unwrap();
    plugins::cleanup_orphan_snapshots(&store.lock_conn().unwrap(), &redirected).unwrap();
    assert!(outside.is_file());
    store.maintain_history().unwrap();
    assert!(!plugin.exists() && notes.is_file());
    assert!(!snapshot.exists() && manual.is_file());
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn startup_prunes_only_expired_and_unreferenced_history() {
    let root = std::env::temp_dir().join(format!("dt-retain-{}", Uuid::new_v4()));
    let store = Storage::open(&root).unwrap();
    {
        let conn = store.lock_conn().unwrap();
        conn.execute_batch(r#"
        INSERT INTO operations(operation_id,client_id,kind,status,created_at,updated_at) VALUES
          ('done','actor','test','"succeeded"','2001-01-01T00:00:00Z','2001-01-01T00:00:00Z'),
          ('recent','actor','test','"failed"','2001-01-01T00:00:00Z',datetime('now','-29 days')),
          ('live','actor','test','"running"','2001-01-01T00:00:00Z','2001-01-01T00:00:00Z'),
          ('interrupted','actor','test','"cancelling"','2001-01-01T00:00:00Z','2001-01-01T00:00:00Z'),
          ('future','actor','test','"unknown_future_state"','2001-01-01T00:00:00Z','2001-01-01T00:00:00Z'),
          ('pending','actor','test','"pending_approval"','2001-01-01T00:00:00Z','2001-01-01T00:00:00Z');
        INSERT INTO idempotency_records VALUES
          ('actor','old','hash','{}',datetime('now','-31 days')),
          ('actor','current','hash','{}',datetime('now','-29 days'));
        INSERT INTO audit_logs(actor_client_id,action,detail_json,created_at) VALUES
          ('actor','old','{}',datetime('now','-181 days')),
          ('actor','keep','{}',datetime('now','-179 days'));
        INSERT INTO plugin_drafts(draft_id,plugin_id,status,origin,draft_revision,client_id,
            content_hash,manifest_json,expires_at,created_at,updated_at) VALUES
          ('expired','other','"draft"','"ai_created"',1,'actor','hash','{}','2001-01-01T00:00:00Z','2001-01-01T00:00:00Z','2001-01-01T00:00:00Z'),
          ('review','sample','"draft"','"ai_created"',1,'actor','hash','{}','2001-01-01T00:00:00Z','2001-01-01T00:00:00Z','2001-01-01T00:00:00Z'),
          ('fresh','sample','"draft"','"ai_created"',1,'actor','hash','{}','2100-01-01T00:00:00Z','2001-01-01T00:00:00Z','2001-01-01T00:00:00Z');
        INSERT INTO plugins(id,name,kind,runtime,origin,status,active_revision,latest_revision,
            content_hash,approved_permissions_json,created_at,updated_at) VALUES
          ('sample','test','"shortcut"','"declarative"','"ai_created"','"active"',47,47,'new','[]','2001-01-01T00:00:00Z','2001-01-01T00:00:00Z');
        INSERT INTO approvals(operation_id,plugin_id,client_id,action,action_summary,base_revision,
            target_revision,content_hash,requested_permissions_json,diff_summary,status,expires_at,created_at)
          VALUES ('pending','sample','actor','"restore_plugin"','',2,48,'hash','[]','','"pending"','2100-01-01T00:00:00Z','2001-01-01T00:00:00Z');
        "#).unwrap();
        // 24 later status-only revisions reference the original revision 23 file.
        for n in 1..=47 {
            let source = n.min(23);
            let path = store.paths().revision_file("sample", source);
            if source == n {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, b"{}").unwrap();
            }
            conn.execute(
                "INSERT INTO plugin_revisions(plugin_id,revision,content_hash,snapshot_path,manifest_json,created_at) VALUES('sample',?1,?2,?3,'{}','2001-01-01T00:00:00Z')",
                rusqlite::params![
                    n as i64,
                    if source == 23 { "new" } else { "old" },
                    path.to_str()
                ],
            )
            .unwrap();
        }
    }
    drop(store);
    let store = Storage::open(&root).unwrap();
    let plugin = store.get_plugin("sample").unwrap().unwrap();
    assert_eq!(store.previous_content_revision(&plugin).unwrap(), Some(22));
    {
        let conn = store.lock_conn().unwrap();
        let count = |table: &str| {
            conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
        };
        assert_eq!(count("operations"), 5);
        assert!(operations::get_operation(&conn, "done").unwrap().is_none());
        assert_eq!(count("idempotency_records"), 1);
        assert_eq!(count("audit_logs"), 1);
        assert_eq!(count("plugin_drafts"), 2);
        assert_eq!(count("plugin_revisions"), 41);
        for revision in 1..=23 {
            assert_eq!(
                store.paths().revision_file("sample", revision).exists(),
                revision == 2 || revision >= 4
            );
        }
    }
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}
