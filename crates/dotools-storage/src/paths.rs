use dotools_protocol::DomainResult;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    metadata.is_symlink()
}

#[test]
fn startup_leaves_reserved_directories_alone() {
    let paths = DataPaths::from_root(
        std::env::temp_dir().join(format!("dotools-dirs-{}", uuid::Uuid::new_v4())),
    );
    paths.ensure_dirs().unwrap();
    let reserved = ["plugins", ".trash", "logs", "cache"];
    let created: Vec<_> = reserved
        .iter()
        .filter(|name| paths.root.join(name).exists())
        .collect();
    for name in reserved {
        let dir = paths.root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("marker"), "preserve").unwrap();
    }
    paths.ensure_dirs().unwrap();
    for name in reserved {
        assert_eq!(
            fs::read(paths.root.join(name).join("marker")).unwrap(),
            b"preserve"
        );
    }
    fs::remove_dir_all(&paths.root).unwrap();
    assert!(
        created.is_empty(),
        "unused directories created: {created:?}"
    );
}

/// Strict separation of portable definitions vs local-only runtime state (PRD §13.2).
/// Never sync `data.db` (SQLite WAL), `clipboard_images/`, `cache/`, or local target bindings via cloud drives.
#[derive(Debug, Clone)]
pub struct DataPaths {
    /// Local host data directory.
    pub root: PathBuf,
    /// SQLite database file under the data root.
    pub db_path: PathBuf,
    /// Immutable plugin revision snapshots.
    pub revisions_dir: PathBuf,
    /// Legacy candidate directory, retained only for cleanup.
    pub candidates_dir: PathBuf,
    /// Local image files referenced by clipboard entries.
    pub clipboard_images_dir: PathBuf,
    /// Private database backups.
    pub backups_dir: PathBuf,
}

impl DataPaths {
    /// Computes the data layout without creating files or directories.
    pub fn from_root(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref().to_path_buf();
        Self {
            db_path: root.join("data.db"),
            revisions_dir: root.join("store").join("revisions"),
            candidates_dir: root.join("store").join("candidates"),
            clipboard_images_dir: root.join("clipboard_images"),
            backups_dir: root.join("backups"),
            root,
        }
    }

    /// Creates missing directories and restricts private directory permissions on Unix.
    pub fn ensure_dirs(&self) -> DomainResult<()> {
        for dir in [
            &self.root,
            &self.revisions_dir,
            &self.candidates_dir,
            &self.clipboard_images_dir,
            &self.backups_dir,
        ] {
            fs::create_dir_all(dir)
                .map_err(|e| crate::storage_io_error("create data directory", e))?;
        }
        self.check_backups_dir()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for private_dir in [&self.root, &self.clipboard_images_dir, &self.backups_dir] {
                fs::set_permissions(private_dir, fs::Permissions::from_mode(0o700))
                    .map_err(|e| crate::storage_io_error("secure data directory", e))?;
            }
        }
        Ok(())
    }

    pub(crate) fn check_backups_dir(&self) -> DomainResult<()> {
        if self.backups_dir != self.root.join("backups") {
            return Err(crate::corrupt_record(
                "unexpected migration snapshot directory",
            ));
        }
        for path in [&self.root, &self.backups_dir] {
            let meta = fs::symlink_metadata(path)
                .map_err(|e| crate::storage_io_error("inspect migration snapshot directory", e))?;
            if !meta.is_dir() || is_link(&meta) {
                return Err(crate::corrupt_record("unsafe migration snapshot directory"));
            }
        }
        Ok(())
    }

    /// Returns the snapshot path for a validated plugin ID and revision.
    pub fn revision_file(&self, plugin_id: &str, revision: u64) -> PathBuf {
        self.revisions_dir
            .join(plugin_id)
            .join(format!("rev_{revision}"))
            .join("plugin.json")
    }

    /// Returns the proposed manifest path for a validated operation ID.
    pub fn candidate_file(&self, operation_id: &str) -> PathBuf {
        self.candidates_dir
            .join(format!("{operation_id}.plugin.json"))
    }

    /// Only remove old UUID-named candidate files in the host-owned directory.
    /// Never use the candidate path or operation ID stored in the database.
    pub(crate) fn cleanup_legacy_candidates(&self) {
        if [self.root.join("store"), self.candidates_dir.clone()]
            .iter()
            .any(|dir| {
                !fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir() && !meta.is_symlink())
            })
        {
            return;
        }
        let Ok(entries) = fs::read_dir(&self.candidates_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|name| name.strip_suffix(".plugin.json"))
            else {
                continue;
            };
            if uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
                && entry.file_type().is_ok_and(|kind| kind.is_file())
                && let Err(error) = fs::remove_file(entry.path())
            {
                tracing::warn!("legacy candidate cleanup deferred: {error}");
            }
        }
    }

    /// Recursively sums readable file sizes under the data root, skipping symlinks.
    /// This traversal blocks and can take time for large installations.
    pub fn total_bytes(&self) -> u64 {
        dir_size(&self.root)
    }
}

fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut sum = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_symlink() {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            if meta.is_dir() {
                sum = sum.saturating_add(dir_size(&p));
            } else {
                sum = sum.saturating_add(meta.len());
            }
        }
    }
    sum
}
