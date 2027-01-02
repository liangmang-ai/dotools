//! Native file reference maintenance.
use super::*;
use dotools_protocol::ItemId;

/// One independently removable file or folder reference in Recent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileReference {
    /// Stable local item identity.
    pub id: ItemId,
    /// Original, unabridged local filesystem location.
    pub path: String,
}

impl AppService {
    /// Read the local file inventory on a worker, without scanning any contents.
    pub fn file_references_ui(&self) -> DomainResult<Vec<FileReference>> {
        let mut rows = vec![];
        for row in self.storage.list_recent_history(usize::MAX)? {
            let path = match row.target {
                ItemTarget::Directory { path } | ItemTarget::File { path } => path,
                _ => continue,
            };
            if row.item_id.0 == format!("path:{path}")
                && dotools_platform::apps::confirmed_missing_local_path(Path::new(&path))
            {
                rows.push(FileReference {
                    id: row.item_id,
                    path,
                });
            }
        }
        Ok(rows)
    }

    /// Remove only the selected reference. Never remove any filesystem data.
    pub fn clean_file_reference_ui(&self, row: &FileReference) -> DomainResult<()> {
        if row.id.0 != format!("path:{}", row.path)
            || !dotools_platform::apps::confirmed_missing_local_path(Path::new(&row.path))
        {
            return Err(DomainError::new(
                ErrorCode::RevisionConflict,
                "file reference changed",
            ));
        }
        self.storage.remove_history_entry(&row.id.0)?;
        self.refresh_index_from_storage()
    }
}
