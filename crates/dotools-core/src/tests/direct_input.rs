use super::*;

#[tokio::test]
async fn direct_input_is_local_only_and_rechecks_the_visible_destination() {
    let (service, actions, _) = make_service(false);
    let query = "https://github.com/liangmang-ai/dotools?private=1";
    let (mut result, guard) = service.search_launcher_ui(query, 10).unwrap();
    assert!(!guard);
    assert_eq!(result.items.len(), 1);
    let item = result.items.remove(0);
    assert!(item.subtitle.as_deref().unwrap().contains("github.com"));
    assert!(!item.subtitle.as_deref().unwrap().contains("private"));
    assert!(actions.opened_urls.lock().unwrap().is_empty());
    assert!(service.search_local(query, 10).unwrap().is_empty());
    let payload = service
        .dispatch_ipc_command(
            "reader",
            &RequestMeta {
                request_id: "local-only".into(),
                idempotency_key: None,
                timeout_ms: None,
            },
            IpcCommand::SearchItems {
                query: query.into(),
                limit: Some(10),
            },
        )
        .await
        .unwrap();
    assert!(matches!(payload, IpcPayload::SearchResults { items } if items.is_empty()));
    assert!(
        service
            .activate_ui_item(&item, "https://example.org", false)
            .await
            .is_err()
    );
    assert!(actions.opened_urls.lock().unwrap().is_empty());
    service.activate_ui_item(&item, query, false).await.unwrap();
    assert_eq!(*actions.opened_urls.lock().unwrap(), [query]);
    assert!(service.list_recent_history_ui(20).unwrap().is_empty());
    for rejected in [
        "http://example.org",
        "github.com/test",
        "https://user@host.example",
        "https://user:password@host.example",
        "https:///not-a-host",
        "https://a\\b",
        "file:///example",
        "ms-settings:sound",
        "https://a\u{202e}example.com",
    ] {
        assert!(
            service
                .search_launcher_ui(rejected, 10)
                .unwrap()
                .0
                .items
                .is_empty(),
            "{rejected}"
        );
    }
    for query in ["jsq", "12*34", "=12*34"] {
        assert_eq!(
            service.search_launcher_ui(query, 10).unwrap().0.items,
            service.search_local(query, 10).unwrap()
        );
    }
}

#[cfg(windows)]
#[tokio::test]
async fn direct_input_windows_pages_and_local_directory_are_explicit() {
    let (service, actions, _) = make_service(false);
    for (query, uri) in [
        ("蓝牙", "ms-settings:bluetooth"),
        ("bluetooth", "ms-settings:bluetooth"),
        ("夜间模式", "ms-settings:nightlight"),
        ("夜间灯光", "ms-settings:nightlight"),
        ("声音", "ms-settings:sound"),
        ("sound", "ms-settings:sound"),
    ] {
        let item = service
            .search_launcher_ui(query, 10)
            .unwrap()
            .0
            .items
            .remove(0);
        assert!(service.search_local(query, 10).unwrap().is_empty());
        service.activate_ui_item(&item, query, false).await.unwrap();
        assert_eq!(actions.opened_urls.lock().unwrap().pop().unwrap(), uri);
    }
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("星橙项目 财务 & 预算");
    std::fs::create_dir(&folder).unwrap();
    let quoted = format!("\"{}\"", folder.display());
    let item = service
        .search_launcher_ui(&quoted, 10)
        .unwrap()
        .0
        .items
        .remove(0);
    assert_eq!(item.kind, dotools_protocol::ItemKind::Directory);
    service
        .activate_ui_item(&item, &quoted, false)
        .await
        .unwrap();
    std::fs::remove_dir(&folder).unwrap();
    assert!(
        service
            .activate_ui_item(&item, &quoted, false)
            .await
            .is_err()
    );
    assert!(
        service
            .search_launcher_ui(&quoted, 10)
            .unwrap()
            .0
            .items
            .is_empty()
    );
    assert!(service.list_recent_history_ui(20).unwrap().is_empty());
}

#[cfg(windows)]
#[test]
fn direct_input_never_resolves_network_and_device_paths() {
    use crate::builtins::DirectHint;
    let (service, _, _) = make_service(false);
    for path in [
        r"\\host\folder",
        r"\\?\C:\Windows",
        r"\\.\PIPE\example",
        r"C:\..\Windows",
        r#"C:\Windows""#,
    ] {
        let result = service.search_launcher_ui(path, 10).unwrap().0;
        assert!(result.items.is_empty());
        assert_eq!(result.direct_hint, Some(DirectHint::LocalDirectory));
    }
    assert_eq!(
        service
            .search_launcher_ui("example.org", 10)
            .unwrap()
            .0
            .direct_hint,
        Some(DirectHint::Https)
    );
}

#[cfg(windows)]
#[test]
fn direct_input_precedes_fuzzy_files_without_reordering_them() {
    let (service, _, _) = make_service(false);
    let docs = service.storage.paths().root.join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    for n in 0..12 {
        std::fs::write(docs.join(format!("sound-effect-{n}.txt")), []).unwrap();
    }
    service.scan_user_directory(&docs).unwrap();
    let old = service.search_local("sound", 9).unwrap();
    assert_eq!(old.len(), 9);
    let (result, _) = service.search_launcher_ui("sound", 9).unwrap();
    assert_eq!(result.items[0].id.0, "builtin:direct:sound");
    assert_eq!(&result.items[1..], &old[..8]);
    assert_eq!(service.search_local("sound", 9).unwrap(), old);
    assert!(
        service
            .search_launcher_ui("sound", 0)
            .unwrap()
            .0
            .items
            .is_empty()
    );
}

#[cfg(windows)]
#[test]
fn direct_input_never_replaces_an_app_or_explicit_alias_when_slots_are_limited() {
    use dotools_protocol::ItemKind;
    let (service, _, _) = make_service(false);
    let docs = service.storage.paths().root.join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let alias = crate::service::FileAlias {
        name: "蓝牙".into(),
        path: docs.to_str().unwrap().to_owned(),
    };
    service
        .change_file_alias_ui(None, Some(alias.clone()))
        .unwrap();
    let first = |limit| service.search_launcher_ui("蓝牙", limit).unwrap().0.items;
    assert_eq!(first(1)[0].badge.as_deref(), Some("file-alias"));
    assert_eq!(first(2)[1].id.0, "builtin:direct:bluetooth");
    service.change_file_alias_ui(Some(&alias), None).unwrap();

    service
        .index_discovered_apps(&[dotools_platform::DiscoveredApp {
            app_id: "app:bluetooth".into(),
            name: "蓝牙".into(),
            localized_name: None,
            path: r"C:\Synthetic\Bluetooth.exe".into(),
            icon: None,
        }])
        .unwrap();
    assert_eq!(first(1)[0].kind, ItemKind::Application);
    let items = first(2);
    assert_eq!(items[0].kind, ItemKind::Application);
    assert_eq!(items[1].id.0, "builtin:direct:bluetooth");
}

#[cfg(windows)]
#[test]
fn direct_input_keeps_bluetooth_settings_ahead_of_a_matching_document() {
    let (service, _, _) = make_service(false);
    let docs = service.storage.paths().root.join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("蓝牙设备.txt"), []).unwrap();
    service.scan_user_directory(&docs).unwrap();
    let result = service.search_launcher_ui("蓝牙", 2).unwrap().0;
    assert_eq!(result.items[0].id.0, "builtin:direct:bluetooth");
    assert_eq!(result.items[1].title, "蓝牙设备.txt");
}
