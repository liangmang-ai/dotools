//! The slot in a client configuration is an opaque reference. Only the OS
//! credential store holds the corresponding local IPC capability.
use super::{DomainError, DomainResult, ErrorCode, McpClientTarget, Uuid};
use dotools_protocol::SessionCredential;
#[cfg(any(windows, target_os = "macos"))]
use keyring::{Entry, Error};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::watch;

const VAULT_TIMEOUT: Duration = Duration::from_secs(8);

fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::CredentialUnavailable,
        "Cannot access the MCP identity. Unlock the system credential store, allow access for the verified DoTools app and restart the AI client.",
    )
}

// System prompts and the first-use lock can block indefinitely. A dedicated
// thread lets the proxy exit even if the OS does not dismiss the prompt.
type Lookup<T> = watch::Receiver<Option<DomainResult<T>>>;

fn start<T: Send + Sync + 'static>(
    work: impl FnOnce() -> DomainResult<T> + Send + 'static,
) -> Lookup<T> {
    let (tx, rx) = watch::channel(None);
    // If spawn fails, dropping tx wakes all waiters with a closed channel.
    let _ = std::thread::Builder::new()
        .name("mcp-vault".into())
        .spawn(move || {
            tx.send_replace(Some(work()));
        });
    rx
}

async fn wait<T: Clone>(mut lookup: Lookup<T>, duration: Duration) -> DomainResult<T> {
    let response = tokio::time::timeout(duration, lookup.wait_for(Option::is_some))
        .await
        .map_err(|_| DomainError::new(
            ErrorCode::CredentialUnavailable,
            "MCP credential prompt timed out. Check the system prompt and retry. No host action ran.",
        ))?
        .map_err(|_| unavailable())?;
    response.clone().ok_or_else(unavailable)?
}

/// One lazy vault lookup per configured proxy, shared across cloned clients.
/// A canceled or timed-out caller cannot start a second authorization prompt.
#[derive(Clone)]
pub struct ConfiguredIdentity {
    slot: Uuid,
    lookup: Arc<OnceLock<Lookup<SessionCredential>>>,
}

impl std::fmt::Debug for ConfiguredIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConfiguredIdentity([redacted])")
    }
}

impl ConfiguredIdentity {
    pub fn new(slot: Uuid) -> Self {
        Self {
            slot,
            lookup: Arc::default(),
        }
    }

    pub async fn resolve(&self, fresh: &SessionCredential) -> DomainResult<SessionCredential> {
        let lookup = self.lookup.get_or_init(|| {
            let slot = self.slot;
            let fresh = fresh.clone();
            start(move || load_slot(slot, &fresh))
        });
        wait(lookup.clone(), VAULT_TIMEOUT).await
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn entry(slot: Uuid) -> DomainResult<Entry> {
    Entry::new("ai.liangmang.dotools.mcp", &slot.to_string()).map_err(|_| unavailable())
}

#[cfg(any(windows, target_os = "macos"))]
fn load_slot(slot: Uuid, fresh: &SessionCredential) -> DomainResult<SessionCredential> {
    load(&entry(slot)?, slot, fresh)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn load_slot(_: Uuid, _: &SessionCredential) -> DomainResult<SessionCredential> {
    Err(DomainError::new(
        ErrorCode::PlatformUnsupported,
        "MCP identity slots require Windows or macOS",
    ))
}

/// Explicit UI check. Never provision a new identity or return secret bytes.
pub async fn check(target: McpClientTarget) -> DomainResult<bool> {
    wait(start(move || check_slot(target)), VAULT_TIMEOUT).await
}

#[cfg(any(windows, target_os = "macos"))]
fn check_slot(target: McpClientTarget) -> DomainResult<bool> {
    // A pending OS prompt can outlive the UI timeout.
    static CHECK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = CHECK.try_lock().map_err(|_| unavailable())?;
    let path = target.config_path().ok_or_else(unavailable)?;
    let root = target.trusted_base_root(&path);
    super::validate_safe_config_path(&path, root.as_deref())?;
    let raw = std::fs::read_to_string(&path).map_err(|_| unavailable())?;
    let configured = super::configured_entry(target, &raw).ok_or_else(unavailable)?;
    if super::inspect_install_state(
        target,
        &path,
        &super::resolve_dotools_binary()?,
        Some(&configured),
    ) != super::McpClientInstallState::Configured
    {
        return Err(unavailable());
    }
    let slot = configured.slot.ok_or_else(unavailable)?;
    Ok(read(&entry(slot)?)?.is_some())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn check_slot(_: McpClientTarget) -> DomainResult<bool> {
    Err(DomainError::new(
        ErrorCode::PlatformUnsupported,
        "MCP identity slots require Windows or macOS",
    ))
}

#[cfg(any(windows, target_os = "macos"))]
fn read(entry: &Entry) -> DomainResult<Option<SessionCredential>> {
    match entry.get_secret() {
        Ok(secret) => Ok(Some(SessionCredential(
            secret.try_into().map_err(|_| unavailable())?,
        ))),
        Err(Error::NoEntry) => Ok(None),
        Err(_) => Err(unavailable()),
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn slot_lock(slot: Uuid) -> DomainResult<std::fs::File> {
    // Two simultaneous first launches must agree on a single key. The empty
    // lock file contains no credentials. Never truncate, read or write it.
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(std::env::temp_dir().join(format!("dotools-mcp-{slot}.lock")))
        .map_err(|_| unavailable())?;
    Ok(lock)
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn forget(slot: Uuid) -> DomainResult<()> {
    let lock = slot_lock(slot)?;
    lock.try_lock().map_err(|_| unavailable())?;
    erase(&entry(slot)?)
}

#[cfg(any(windows, target_os = "macos"))]
fn erase(entry: &Entry) -> DomainResult<()> {
    match entry.delete_credential() {
        Ok(()) | Err(Error::NoEntry) => Ok(()),
        Err(_) => Err(unavailable()),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn forget(_: Uuid) -> DomainResult<()> {
    Err(DomainError::new(
        ErrorCode::PlatformUnsupported,
        "MCP identity slots require Windows or macOS",
    ))
}

#[cfg(any(windows, target_os = "macos"))]
fn load(entry: &Entry, slot: Uuid, fresh: &SessionCredential) -> DomainResult<SessionCredential> {
    if let Some(credential) = read(entry)? {
        return Ok(credential);
    }
    let lock = slot_lock(slot)?;
    lock.lock().map_err(|_| unavailable())?;
    if let Some(credential) = read(entry)? {
        return Ok(credential);
    }
    entry.set_secret(&fresh.0).map_err(|_| unavailable())?;
    read(entry)?.ok_or_else(unavailable)
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn configured_proxy_recovers_only_its_own_credential_and_never_overwrites_bad_data() {
    use keyring::mock::MockCredential;
    let entry = || Entry::new_with_credential(Box::new(MockCredential::default()));
    let first = entry();
    assert!(read(&first).unwrap().is_none());
    assert!(matches!(first.get_secret(), Err(Error::NoEntry)));
    let other = entry();
    let slot = Uuid::new_v4();
    let second_slot = Uuid::new_v4();
    let original = SessionCredential([1; 32]);
    let restarted = SessionCredential([2; 32]);
    assert_eq!(load(&first, slot, &original).unwrap(), original);
    assert_eq!(load(&first, slot, &restarted).unwrap(), original);
    assert_ne!(load(&other, second_slot, &restarted).unwrap(), original);
    erase(&first).unwrap();
    assert!(read(&first).unwrap().is_none());
    assert_eq!(read(&other).unwrap().unwrap(), restarted);
    erase(&first).unwrap();
    first.set_secret(&[3]).unwrap();
    assert!(load(&first, slot, &restarted).is_err());
    assert_eq!(first.get_secret().unwrap(), [3]);
    for id in [slot, second_slot] {
        std::fs::remove_file(std::env::temp_dir().join(format!("dotools-mcp-{id}.lock"))).unwrap();
    }
}

#[tokio::test]
async fn delayed_prompt_times_out_without_losing_the_in_flight_result() {
    let (release, gate) = std::sync::mpsc::channel();
    let lookup = start(move || {
        gate.recv().unwrap();
        Ok(true)
    });
    let err = wait(lookup.clone(), Duration::from_millis(10))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::CredentialUnavailable);
    assert!(err.message.contains("timed out"));
    release.send(()).unwrap();
    assert!(wait(lookup, Duration::from_secs(2)).await.unwrap());
}
