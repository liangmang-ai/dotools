//! Only rotate copies we recorded when writing this client configuration.
//! Never enumerate the client's directory or accept paths from the ledger.
use super::*;

const FORMAT: &str = "dotools-mcp-v1";
const RECENT_LIMIT: usize = 3;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CopyRecord {
    id: Uuid,
    digest: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    format: String,
    original: Option<String>,
    recent: Vec<CopyRecord>,
}

pub(super) fn ledger_path(config: &Path) -> PathBuf {
    let mut path = config.to_path_buf();
    path.as_mut_os_string().push(".dotools-state.json");
    path
}

fn backup(config: &Path, id: Option<Uuid>) -> PathBuf {
    let mut path = backup_path_for(config);
    if let Some(id) = id {
        path.as_mut_os_string().push(format!(".{id}"));
    }
    path
}

fn failure() -> DomainError {
    DomainError::new(
        ErrorCode::StorageError,
        "Cannot verify or maintain DoTools backup history",
    )
}

pub(super) struct Installation {
    config: PathBuf,
    previous: Option<Vec<u8>>,
    ledger: Ledger,
}

impl Installation {
    pub(super) fn read(config: &Path) -> DomainResult<Self> {
        let path = ledger_path(config);
        let (ledger, previous) = match reject_symlink_or_reparse(&path)? {
            Some(meta) if meta.is_file() && meta.len() <= 64 * 1024 => {
                let raw = fs::read(&path).map_err(|_| failure())?;
                let ledger: Ledger = serde_json::from_slice(&raw).map_err(|_| failure())?;
                if ledger.format != FORMAT
                    || ledger.recent.iter().any(|record| {
                        record.id.get_version_num() != 4
                            || record.id.get_variant() != uuid::Variant::RFC4122
                    })
                {
                    return Err(failure());
                }
                (ledger, Some(raw))
            }
            Some(_) => return Err(failure()),
            None => (
                Ledger {
                    format: FORMAT.into(),
                    original: None,
                    recent: Vec::new(),
                },
                None,
            ),
        };
        Ok(Self {
            config: config.to_path_buf(),
            previous,
            ledger,
        })
    }

    pub(super) fn exists(&self) -> bool {
        self.previous.is_some()
    }

    pub(super) fn save(&mut self) -> DomainResult<()> {
        let bytes = serde_json::to_vec(&self.ledger).map_err(|_| failure())?;
        if self.previous.as_ref() != Some(&bytes) {
            let path = ledger_path(&self.config);
            write_and_replace_atomically(&path, self.previous.as_deref(), None, &bytes, None)?;
            self.previous = Some(bytes);
        }
        Ok(())
    }

    // Record the intended name and content before publishing a potentially
    // sensitive backup. An interrupted replacement can leave a missing record.
    pub(super) fn reserve(&mut self, bytes: &[u8]) -> DomainResult<PathBuf> {
        let digest = sha256_hex(bytes);
        let original = backup(&self.config, None);
        let path = if reject_symlink_or_reparse(&original)?.is_none() {
            self.ledger.original = Some(digest);
            original
        } else {
            let id = Uuid::new_v4();
            let path = backup(&self.config, Some(id));
            check_snapshot(&path, None)?;
            self.ledger.recent.push(CopyRecord { id, digest });
            path
        };
        self.save()?;
        Ok(path)
    }

    pub(super) fn prune(&mut self, purge: bool) -> DomainResult<()> {
        if purge && let Some(digest) = self.ledger.original.take() {
            remove_matching(&backup(&self.config, None), &digest)?;
        }
        // Missing entries from an interrupted write do not count as copies.
        self.ledger.recent.retain(|record| {
            !matches!(fs::symlink_metadata(backup(&self.config, Some(record.id))),
                Err(err) if err.kind() == ErrorKind::NotFound)
        });
        let keep = if purge { 0 } else { RECENT_LIMIT };
        let expired = self.ledger.recent.len().saturating_sub(keep);
        for record in self.ledger.recent.drain(..expired) {
            remove_matching(&backup(&self.config, Some(record.id)), &record.digest)?;
        }
        self.save()
    }
}

fn remove_matching(path: &Path, digest: &str) -> DomainResult<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(failure()),
    };
    if !metadata.is_file() || is_symlink_or_reparse(&metadata) {
        return Ok(());
    }
    let bytes = fs::read(path).map_err(|_| failure())?;
    if sha256_hex(&bytes) == digest {
        check_snapshot(path, Some(&bytes))?;
        fs::remove_file(path).map_err(|_| failure())?;
    }
    Ok(())
}

#[test]
fn a_preexisting_original_and_unrelated_ledger_are_never_claimed() {
    let dir = std::env::temp_dir().join(format!("mcp-manual-{}", Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    let config = dir.join("config.toml");
    let path = ledger_path(&config);
    let original = backup_path_for(&config);
    fs::write(&original, b"manual").unwrap();
    fs::write(&path, b"unrelated").unwrap();
    assert!(Installation::read(&config).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"unrelated");
    fs::remove_file(&path).unwrap();
    let mut installation = Installation::read(&config).unwrap();
    let next = installation.reserve(b"new").unwrap();
    fs::write(&next, b"new").unwrap();
    installation.prune(true).unwrap();
    assert!(!next.exists());
    assert_eq!(fs::read(&original).unwrap(), b"manual");
    fs::remove_file(&path).unwrap();
    fs::remove_file(&original).unwrap();
    fs::remove_dir(dir).unwrap();
}
