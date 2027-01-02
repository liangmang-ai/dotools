//! The slot in a client configuration is an opaque reference. Only the OS
//! credential store holds the corresponding local IPC capability.
use super::{DomainError, DomainResult, ErrorCode, SessionCredential, Uuid};
use keyring::{Entry, Error};

pub(super) fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "Cannot access the MCP identity. Unlock the OS credential store and restart the client.",
    )
}

fn read(entry: &Entry) -> DomainResult<Option<SessionCredential>> {
    match entry.get_secret() {
        Ok(secret) => Ok(Some(SessionCredential(
            secret.try_into().map_err(|_| unavailable())?,
        ))),
        Err(Error::NoEntry) => Ok(None),
        Err(_) => Err(unavailable()),
    }
}

pub(super) fn load(
    entry: &Entry,
    slot: Uuid,
    fresh: &SessionCredential,
) -> DomainResult<SessionCredential> {
    if let Some(credential) = read(entry)? {
        return Ok(credential);
    }
    // Two simultaneous first launches must agree on a single key. The empty
    // lock file contains no credentials. Never truncate, read or write it.
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(std::env::temp_dir().join(format!("dotools-mcp-{slot}.lock")))
        .map_err(|_| unavailable())?;
    lock.lock().map_err(|_| unavailable())?;
    if let Some(credential) = read(entry)? {
        return Ok(credential);
    }
    entry.set_secret(&fresh.0).map_err(|_| unavailable())?;
    read(entry)?.ok_or_else(unavailable)
}

#[test]
fn configured_proxy_recovers_only_its_own_credential_and_never_overwrites_bad_data() {
    use keyring::mock::MockCredential;
    let entry = || Entry::new_with_credential(Box::new(MockCredential::default()));
    let first = entry();
    let other = entry();
    let slot = Uuid::new_v4();
    let second_slot = Uuid::new_v4();
    let original = SessionCredential([1; 32]);
    let restarted = SessionCredential([2; 32]);
    assert_eq!(load(&first, slot, &original).unwrap(), original);
    assert_eq!(load(&first, slot, &restarted).unwrap(), original);
    assert_ne!(load(&other, second_slot, &restarted).unwrap(), original);
    first.set_secret(&[3]).unwrap();
    assert!(load(&first, slot, &restarted).is_err());
    assert_eq!(first.get_secret().unwrap(), [3]);
    for id in [slot, second_slot] {
        std::fs::remove_file(std::env::temp_dir().join(format!("dotools-mcp-{id}.lock"))).unwrap();
    }
}
