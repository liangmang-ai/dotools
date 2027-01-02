//! Explicit local aliases are separate from public catalog bindings and history.
use super::*;
use dotools_protocol::ItemId;
use serde::{Deserialize, Serialize};

const KEY: &str = "launcher.file-aliases";

/// A user-defined local name for an existing file or directory.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileAlias {
    /// Case-insensitive, exact launcher keyword.
    pub name: String,
    /// Absolute local path supplied by the user.
    pub path: String,
}

pub(super) struct AliasTable(RwLock<Option<Vec<FileAlias>>>);

fn unavailable() -> DomainError {
    DomainError::new(ErrorCode::StorageError, "file aliases unavailable")
}

fn invalid() -> DomainError {
    DomainError::new(ErrorCode::ValidationFailed, "invalid file alias")
}

impl AliasTable {
    pub(super) fn load(storage: &Storage) -> Self {
        let entries = match storage.get_host_setting(KEY) {
            Ok(Some(json)) => serde_json::from_str(&json).ok(),
            Ok(None) => Some(Vec::new()),
            Err(_) => None,
        };
        Self(RwLock::new(entries))
    }

    pub(super) fn find(&self, query: &str) -> Option<FileAlias> {
        let entries = self.0.read().ok()?;
        let entries = entries.as_ref().filter(|rows| !rows.is_empty())?;
        let key = query.trim().to_lowercase();
        entries
            .iter()
            .find(|entry| entry.name.to_lowercase() == key)
            .cloned()
    }
}

// Recheck the selected entry itself. Ordinary indexed files can be on a
// network volume or below system links (such as /var on macOS).
fn target_kind(path: &Path) -> DomainResult<ItemKind> {
    let metadata = path.symlink_metadata().map_err(|e| {
        DomainError::new(
            match e.kind() {
                std::io::ErrorKind::NotFound => ErrorCode::NotFound,
                std::io::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
                _ => ErrorCode::ValidationFailed,
            },
            "cannot access file target",
        )
    })?;
    if metadata.is_dir() {
        Ok(ItemKind::Directory)
    } else if metadata.is_file() {
        Ok(ItemKind::File)
    } else {
        Err(DomainError::new(
            ErrorCode::RevisionConflict,
            "file type changed",
        ))
    }
}

impl FileAlias {
    fn validate(&self) -> DomainResult<ItemKind> {
        let path = Path::new(&self.path);
        if self.name.is_empty()
            || self.name.chars().count() > 64
            || self.name.contains(['/', '\\', ':'])
            || self.name.starts_with('=')
            || !path.is_absolute()
            || path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
            || self
                .path
                .chars()
                .chain(self.name.chars())
                .any(dotools_protocol::is_unsafe_display_char)
        {
            return Err(invalid());
        }
        #[cfg(windows)]
        if !dotools_platform::apps::is_regular_local_path(path) {
            if dotools_platform::apps::confirmed_missing_local_path(path) {
                return Err(DomainError::new(
                    ErrorCode::NotFound,
                    "alias target missing",
                ));
            }
            return Err(invalid());
        }
        let kind = target_kind(path)?;
        if kind == ItemKind::File {
            dotools_platform::apps::validate_document_path(&self.path)?;
        }
        // macOS opens an application bundle by launching it. A directory
        // alias must not be used to bind an application.
        #[cfg(target_os = "macos")]
        if kind == ItemKind::Directory
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        {
            return Err(invalid());
        }
        Ok(kind)
    }

    pub(super) fn item(&self) -> DomainResult<SearchItem> {
        let kind = self.validate()?;
        let path = &self.path;
        let target = if kind == ItemKind::Directory {
            ItemTarget::Directory { path: path.clone() }
        } else {
            ItemTarget::File { path: path.clone() }
        };
        Ok(SearchItem {
            id: ItemId::new(format!("path:{path}")),
            kind,
            target,
            title: Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(path)
                .to_owned(),
            subtitle: Some(path.clone()),
            shortcut_label: None,
            launch_preview: None,
            launch_manifest_digest: None,
            source_hint: None,
            icon: None,
            badge: Some("file-alias".to_string()),
            stale: false,
            primary_action: ActionSpec::OpenPath { path: path.clone() },
            secondary_actions: vec![],
        })
    }
}

impl AppService {
    /// Read the saved aliases, including entries whose original targets have disappeared.
    pub fn file_aliases_ui(&self) -> DomainResult<Vec<FileAlias>> {
        self.file_aliases
            .0
            .read()
            .map_err(|_| unavailable())?
            .clone()
            .ok_or_else(unavailable)
    }

    /// Create, replace or remove an exact local mapping. The edited row must
    /// still match its displayed snapshot. Never overwrite an unreadable setting.
    pub fn change_file_alias_ui(
        &self,
        old: Option<&FileAlias>,
        mut next: Option<FileAlias>,
    ) -> DomainResult<()> {
        if let Some(entry) = &mut next {
            entry.name = entry.name.trim().to_owned();
            let path = entry.path.trim();
            entry.path = path
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .unwrap_or(path)
                .to_owned();
            entry.validate()?;
        }
        let mut guard = self.file_aliases.0.write().map_err(|_| unavailable())?;
        let mut rows = guard.clone().ok_or_else(unavailable)?;
        if let Some(previous) = old {
            let index = rows
                .iter()
                .position(|r| r == previous)
                .ok_or_else(|| DomainError::new(ErrorCode::RevisionConflict, "alias changed"))?;
            rows.remove(index);
        }
        if let Some(entry) = next {
            let key = entry.name.to_lowercase();
            if rows.iter().any(|r| r.name.to_lowercase() == key) {
                return Err(DomainError::new(
                    ErrorCode::RevisionConflict,
                    "alias already in use",
                ));
            }
            rows.push(entry);
        }
        self.storage.set_host_setting(
            KEY,
            &serde_json::to_string(&rows).map_err(|_| unavailable())?,
        )?;
        *guard = Some(rows);
        drop(guard);
        self.index_changes.send_modify(|n| *n = n.wrapping_add(1));
        Ok(())
    }

    pub(super) fn include_file_alias(
        &self,
        query: &str,
        items: &mut Vec<SearchItem>,
        limit: usize,
    ) {
        if limit == 0 {
            return;
        }
        let Some(alias) = self.file_aliases.find(query) else {
            return;
        };
        let is_path =
            |other: &SearchItem| matches!(other.kind, ItemKind::Directory | ItemKind::File);
        let Ok(item) = alias.item() else {
            // A missing exact mapping must not let Enter open a lookalike.
            items.retain(|other| !is_path(other));
            return;
        };
        // Replace even an indexed hit so activation rechecks the mapping.
        // Keep commands, shortcuts and installed applications ahead of files.
        items.retain(|other| other.target != item.target);
        let at = items.iter().position(is_path).unwrap_or(items.len());
        items.insert(at, item);
        items.truncate(limit);
    }

    // Recent rows have no alias text. Keep the stronger local checks
    // while the path is mapped, and always verify the rendered file type.
    pub(super) fn check_open_path(
        &self,
        item: &SearchItem,
        input: &str,
        path: &str,
    ) -> DomainResult<()> {
        if item.badge.as_deref() == Some("file-alias") {
            return self.check_file_alias(item, input);
        }
        let alias = self
            .file_aliases
            .0
            .read()
            .map_err(|_| unavailable())?
            .as_ref()
            .and_then(|entries| entries.iter().find(|entry| entry.path == path))
            .cloned();
        let kind = match alias {
            Some(alias) => alias.validate()?,
            None => target_kind(Path::new(path))?,
        };
        if item.kind != kind {
            return Err(DomainError::new(
                ErrorCode::RevisionConflict,
                "file type changed",
            ));
        }
        Ok(())
    }

    // Menus have a selected path but no input text. Check that this exact
    // local destination is still mapped, then validate it again like Enter.
    pub(super) fn check_menu_alias(&self, item: &SearchItem, path: &str) -> DomainResult<()> {
        if item.badge.as_deref() == Some("file-alias") {
            let name = self
                .file_aliases
                .0
                .read()
                .map_err(|_| unavailable())?
                .as_ref()
                .ok_or_else(unavailable)?
                .iter()
                .find(|entry| entry.path == path)
                .map(|entry| entry.name.clone())
                .ok_or_else(|| DomainError::new(ErrorCode::RevisionConflict, "alias changed"))?;
            self.check_file_alias(item, &name)?;
        }
        Ok(())
    }

    pub(super) fn check_file_alias(&self, item: &SearchItem, input: &str) -> DomainResult<()> {
        if item.badge.as_deref() == Some("file-alias") {
            let changed = || DomainError::new(ErrorCode::RevisionConflict, "alias changed");
            let current = self.file_aliases.find(input).ok_or_else(changed)?.item()?;
            if item.target != current.target
                || item.primary_action != current.primary_action
                || item.kind != current.kind
            {
                return Err(changed());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn indexed_alias() -> (Arc<AppService>, FileAlias) {
        let (service, _, _) = crate::tests::make_service(false);
        let docs = service.storage.paths().root.join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let target = docs.join("budget2027.txt");
        std::fs::write(&target, []).unwrap();
        std::fs::write(docs.join("budget.txt"), []).unwrap();
        service.scan_user_directory(&docs).unwrap();
        let alias = FileAlias {
            name: "budget".into(),
            path: target.to_str().unwrap().into(),
        };
        service
            .change_file_alias_ui(None, Some(alias.clone()))
            .unwrap();
        (service, alias)
    }

    #[test]
    fn exact_file_alias_promotes_the_indexed_target_only_in_the_launcher() {
        let (service, alias) = indexed_alias();
        let local = service.search_local("budget", 10).unwrap();
        assert_eq!(local.len(), 2);
        assert_eq!(local[0].title, "budget.txt");
        for limit in [1, 2, 10] {
            let items = service.search_launcher_ui("budget", limit).unwrap().0.items;
            assert_eq!(items.len(), limit.min(2));
            assert_eq!(items[0], alias.item().unwrap());
        }
        assert_eq!(service.search_local("budget", 10).unwrap(), local);
        service
            .index_discovered_apps(&[DiscoveredApp {
                app_id: "app:budget".into(),
                name: "Budget".into(),
                localized_name: None,
                path: "/private/Budget.app".into(),
                icon: None,
            }])
            .unwrap();
        let items = service.search_launcher_ui("budget", 10).unwrap().0.items;
        assert_eq!(items[0].kind, ItemKind::Application);
        assert_eq!(items[1], alias.item().unwrap());
    }

    #[test]
    fn exact_file_alias_never_falls_back_to_another_file_if_missing() {
        let (service, alias) = indexed_alias();
        std::fs::remove_file(&alias.path).unwrap();
        assert!(
            service
                .search_launcher_ui("budget", 10)
                .unwrap()
                .0
                .items
                .is_empty()
        );
        assert!(
            !service
                .search_launcher_ui("budge", 10)
                .unwrap()
                .0
                .items
                .is_empty()
        );
    }

    #[test]
    fn alias_changes_survive_restart_and_never_overwrite_a_stale_or_invalid_mapping() {
        let data = tempfile::tempdir().unwrap();
        let docs = tempfile::tempdir().unwrap();
        let original = FileAlias {
            name: "FinanceNote".into(),
            path: docs.path().to_str().unwrap().to_owned(),
        };
        let service = AppService::open_default(data.path(), true).unwrap();
        service
            .change_file_alias_ui(None, Some(original.clone()))
            .unwrap();
        drop(service);
        let service = AppService::open_default(data.path(), true).unwrap();
        let competing = docs.path().join("matching");
        std::fs::create_dir(&competing).unwrap();
        std::fs::write(competing.join("financenote-preview.txt"), []).unwrap();
        service.scan_user_directory(&competing).unwrap();
        let item = service
            .search_launcher_ui("financenote", 1)
            .unwrap()
            .0
            .items
            .remove(0);
        assert_eq!(item.kind, ItemKind::Directory);
        assert_eq!(
            service.search_local("FinanceNote", 1).unwrap()[0].kind,
            ItemKind::File
        );
        let mut next = original.clone();
        next.name = "financenote".to_owned();
        assert_eq!(
            service
                .change_file_alias_ui(None, Some(next.clone()))
                .unwrap_err()
                .code,
            ErrorCode::RevisionConflict
        );
        let unsupported = docs.path().join("x.exe");
        std::fs::write(&unsupported, []).unwrap();
        next.path = unsupported.to_string_lossy().into_owned();
        assert!(
            service
                .change_file_alias_ui(Some(&original), Some(next.clone()))
                .is_err()
        );
        assert_eq!(
            service.file_aliases_ui().unwrap(),
            std::slice::from_ref(&original)
        );
        let note = docs.path().join("付 款.txt");
        std::fs::write(&note, []).unwrap();
        next.path = note.to_string_lossy().into_owned();
        service
            .change_file_alias_ui(Some(&original), Some(next.clone()))
            .unwrap();
        assert!(service.change_file_alias_ui(Some(&original), None).is_err());
        assert!(service.check_file_alias(&item, "FinanceNote").is_err());
        assert_eq!(service.file_aliases_ui().unwrap(), [next]);
        service.storage.set_host_setting(KEY, "{").unwrap();
        drop(service);
        let service = AppService::open_default(data.path(), true).unwrap();
        assert!(service.file_aliases_ui().is_err());
        assert!(service.change_file_alias_ui(None, Some(original)).is_err());
        assert_eq!(
            service.storage.get_host_setting(KEY).unwrap().as_deref(),
            Some("{")
        );
    }
    #[tokio::test]
    async fn recent_alias_rechecks_kind_and_handles_missing_paths_like_the_index() {
        let (service, _, _) = crate::tests::make_service(false);
        let path = service.storage.paths().root.join("docs.txt");
        std::fs::create_dir(&path).unwrap();
        let alias = FileAlias {
            name: "folder".into(),
            path: path.to_string_lossy().into_owned(),
        };
        service
            .change_file_alias_ui(None, Some(alias.clone()))
            .unwrap();
        service
            .activate_ui_item(&alias.item().unwrap(), &alias.name, false)
            .await
            .unwrap();
        let recent = service.home_grid_snapshot_ui(1).unwrap().remove(0);
        assert_eq!(recent.kind, ItemKind::Directory);
        assert!(recent.badge.is_none());
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, []).unwrap();
        assert_eq!(
            service
                .activate_ui_item(&recent, "", false)
                .await
                .unwrap_err()
                .code,
            ErrorCode::RevisionConflict
        );
        assert_eq!(service.list_recent_history_ui(1).unwrap()[0].use_count, 1);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            service
                .activate_ui_item(&recent, "", false)
                .await
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
        assert!(service.list_recent_history_ui(1).unwrap()[0].stale);
        std::fs::create_dir(&path).unwrap();
        service.activate_ui_item(&recent, "", false).await.unwrap();
        let restored = service.list_recent_history_ui(1).unwrap().remove(0);
        assert_eq!(restored.use_count, 2);
        assert!(!restored.stale);
    }

    #[tokio::test]
    async fn recent_alias_rejects_a_directory_after_the_file_mapping_is_removed() {
        let (service, alias) = indexed_alias();
        service
            .activate_ui_item(&alias.item().unwrap(), &alias.name, false)
            .await
            .unwrap();
        service.change_file_alias_ui(Some(&alias), None).unwrap();
        let recent = service.home_grid_snapshot_ui(1).unwrap().remove(0);
        assert_eq!(recent.kind, ItemKind::File);
        std::fs::remove_file(&alias.path).unwrap();
        std::fs::create_dir(&alias.path).unwrap();
        assert_eq!(
            service
                .activate_ui_item(&recent, "", false)
                .await
                .unwrap_err()
                .code,
            ErrorCode::RevisionConflict
        );
        assert_eq!(service.list_recent_history_ui(1).unwrap()[0].use_count, 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn directory_alias_rejects_application_bundles() {
        let folder = tempfile::tempdir().unwrap();
        let bundle = folder.path().join("Fake.APP");
        std::fs::create_dir(&bundle).unwrap();
        let alias = FileAlias {
            name: "bundle".into(),
            path: bundle.to_string_lossy().into_owned(),
        };
        assert!(alias.validate().is_err());
    }
}
