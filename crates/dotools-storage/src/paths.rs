use dotools_protocol::{DomainError, DomainResult, ErrorCode};
use std::fs;
use std::path::{Path, PathBuf};

/// Strict separation of portable definitions vs local-only runtime state (PRD §13.2).
/// Never sync `data.db` (SQLite WAL), `clipboard_images/`, `cache/`, or local target bindings via cloud drives.
#[derive(Debug, Clone)]
pub struct DataPaths {
    pub root: PathBuf,
    pub db_path: PathBuf,
    pub revisions_dir: PathBuf,
    pub candidates_dir: PathBuf,
    pub portable_plugins_dir: PathBuf,
    pub clipboard_images_dir: PathBuf,
    pub trash_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl DataPaths {
    pub fn from_root(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref().to_path_buf();
        Self {
            db_path: root.join("data.db"),
            revisions_dir: root.join("store").join("revisions"),
            candidates_dir: root.join("store").join("candidates"),
            portable_plugins_dir: root.join("plugins"),
            clipboard_images_dir: root.join("clipboard_images"),
            trash_dir: root.join(".trash"),
            logs_dir: root.join("logs"),
            backups_dir: root.join("backups"),
            cache_dir: root.join("cache"),
            root,
        }
    }

    pub fn ensure_dirs(&self) -> DomainResult<()> {
        for dir in [
            &self.root,
            &self.revisions_dir,
            &self.candidates_dir,
            &self.portable_plugins_dir,
            &self.clipboard_images_dir,
            &self.trash_dir,
            &self.logs_dir,
            &self.backups_dir,
            &self.cache_dir,
        ] {
            fs::create_dir_all(dir).map_err(|e| {
                DomainError::new(
                    ErrorCode::StorageError,
                    format!("failed to create directory `{}`: {e}", dir.display()),
                )
            })?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for private_dir in [&self.root, &self.clipboard_images_dir, &self.backups_dir] {
                fs::set_permissions(private_dir, fs::Permissions::from_mode(0o700)).map_err(
                    |e| {
                        DomainError::new(
                            ErrorCode::StorageError,
                            format!(
                                "failed setting 0700 permissions on `{}`: {e}",
                                private_dir.display()
                            ),
                        )
                    },
                )?;
            }
        }
        Ok(())
    }

    pub fn revision_file(&self, plugin_id: &str, revision: u64) -> PathBuf {
        self.revisions_dir
            .join(plugin_id)
            .join(format!("rev_{revision}"))
            .join("plugin.json")
    }

    pub fn candidate_file(&self, operation_id: &str) -> PathBuf {
        self.candidates_dir
            .join(format!("{operation_id}.plugin.json"))
    }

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
