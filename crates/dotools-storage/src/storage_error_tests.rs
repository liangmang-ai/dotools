use crate::plugins::storage_err;
use rusqlite::{Error, ffi};
use std::error::Error as _;

#[test]
fn sqlite_errors_keep_their_source_and_retry_policy() {
    for (code, kind, retryable) in [
        (ffi::SQLITE_BUSY, "busy", true),
        (ffi::SQLITE_LOCKED, "busy", true),
        (ffi::SQLITE_FULL, "disk_full", false),
        (ffi::SQLITE_CORRUPT, "corrupt", false),
        (ffi::SQLITE_NOTADB, "corrupt", false),
    ] {
        let error = storage_err(Error::SqliteFailure(
            ffi::Error::new(code),
            Some("private_marker".into()),
        ));
        let original = error.source().unwrap().source().unwrap();
        assert!(original.downcast_ref::<Error>().is_some());
        let wire = serde_json::to_value(&error).unwrap();
        assert_eq!(wire["storage_kind"], kind);
        assert_eq!(wire["retryable"], retryable);
        uuid::Uuid::parse_str(wire["error_id"].as_str().unwrap()).unwrap();
        assert!(!wire.to_string().contains("private_marker"));
        assert!(!format!("{error:?}").contains("private_marker"));
        let round_trip: dotools_protocol::DomainError = serde_json::from_value(wire).unwrap();
        assert_eq!(round_trip, error);
    }
}

#[test]
fn a_real_writer_lock_and_invalid_database_are_distinguishable() {
    use crate::Storage;
    use dotools_protocol::StorageErrorKind;
    use rusqlite::Connection;
    use std::{fs, time::Duration};
    let dir = std::env::temp_dir().join(format!("dotools-error-{}", uuid::Uuid::new_v4()));
    let store = Storage::open(&dir).unwrap();
    let blocker = Connection::open(&store.paths.db_path).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    store
        .lock_conn()
        .unwrap()
        .busy_timeout(Duration::ZERO)
        .unwrap();
    let err = store.record_mcp_connection("client", "test").unwrap_err();
    let diagnostic = err.storage.unwrap();
    assert!(diagnostic.retryable);
    assert_eq!(diagnostic.storage_kind, StorageErrorKind::Busy);
    blocker.execute_batch("ROLLBACK").unwrap();
    store.record_mcp_connection("client", "test").unwrap();
    drop(blocker);
    drop(store);
    fs::write(dir.join("data.db"), b"invalid test data").unwrap();
    let error = Storage::open(&dir).err().unwrap();
    assert_eq!(
        error.storage.unwrap().storage_kind,
        StorageErrorKind::Corrupt
    );
    fs::remove_dir_all(dir).unwrap();
}
