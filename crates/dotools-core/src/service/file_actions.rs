//! Explicit native file-menu actions. Never accept a command line, arguments,
//! plugin IDs or an IPC payload in this path.
use super::*;

/// A context-menu action explicitly selected by the local user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileAction {
    /// Copy the exact absolute path as plain text.
    CopyPath,
    /// Select the item in its containing folder.
    Reveal,
    /// Ask the system to present the application chooser for a file.
    OpenWith,
}

impl AppService {
    /// Apply a native menu action to the selected file or directory only.
    pub fn file_action_ui(&self, item: &SearchItem, action: FileAction) -> DomainResult<()> {
        let invalid = || {
            DomainError::new(
                ErrorCode::ValidationFailed,
                "expected a local file or directory",
            )
        };
        let path = match (&item.target, item.kind) {
            (ItemTarget::File { path }, ItemKind::File) => path,
            (ItemTarget::Directory { path }, ItemKind::Directory)
                if action != FileAction::OpenWith =>
            {
                path
            }
            _ => return Err(invalid()),
        };
        if path.contains('\0')
            || !Path::new(path).is_absolute()
            || !matches!(&item.primary_action, ActionSpec::OpenPath {path: p} if p == path)
        {
            return Err(invalid());
        }
        if action == FileAction::CopyPath {
            return self.copy_text_to_clipboard_ui(path);
        }
        self.check_menu_alias(item, path)?;
        let inaccessible = |error: std::io::Error| {
            let code = match error.kind() {
                std::io::ErrorKind::NotFound => ErrorCode::NotFound,
                std::io::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
                std::io::ErrorKind::InvalidInput => ErrorCode::ValidationFailed,
                _ => ErrorCode::Internal,
            };
            DomainError::new(code, "cannot access file")
        };
        #[cfg(windows)]
        if item.badge.as_deref() == Some("direct-directory") {
            dotools_platform::apps::check_local_directory(Path::new(path)).map_err(inaccessible)?;
        }
        // Check parent directories too. Even a normal indexed file may
        // now live under a junction, or its drive may have been remapped.
        #[cfg(windows)]
        if !dotools_platform::apps::is_regular_local_path(Path::new(path)) {
            return Err(invalid());
        }
        let metadata = std::fs::symlink_metadata(path).map_err(inaccessible)?;
        let valid_type = match (item.badge.as_deref(), action) {
            // An explicit paste carries no prior file type and permits only
            // copying and revealing, never choosing an application.
            (Some("pasted-path"), FileAction::Reveal) => metadata.is_file() || metadata.is_dir(),
            (Some("pasted-path"), _) => false,
            _ if item.kind == ItemKind::File => metadata.is_file(),
            _ => metadata.is_dir(),
        };
        if !valid_type {
            return Err(DomainError::new(
                ErrorCode::RevisionConflict,
                "file type changed",
            ));
        }
        match action {
            FileAction::Reveal => self.platform_actions.reveal_path(path),
            FileAction::OpenWith => self.platform_actions.choose_application(path),
            FileAction::CopyPath => unreachable!(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn file_menu_reapplies_direct_directory_policy_before_reading_metadata() {
        let (service, _, _) = crate::tests::make_service(false);
        let dir = service.storage.paths().root.join("docs");
        std::fs::create_dir_all(&dir).unwrap();
        let mut item = direct_input::candidate(dir.to_str().unwrap())
            .unwrap()
            .unwrap();
        let path = dir.join("..").to_str().unwrap().to_owned();
        item.target = ItemTarget::Directory { path: path.clone() };
        item.primary_action = ActionSpec::OpenPath { path };
        assert_eq!(
            service
                .file_action_ui(&item, FileAction::Reveal)
                .unwrap_err()
                .code,
            ErrorCode::ValidationFailed
        );
    }

    #[test]
    fn file_menu_rechecks_the_alias_before_revealing_or_choosing_an_application() {
        let (service, _, _) = crate::tests::make_service(false);
        let file = service.storage.paths().root.join("notes.txt");
        std::fs::write(&file, []).unwrap();
        let alias = FileAlias {
            name: "MyNotes".into(),
            path: file.to_str().unwrap().into(),
        };
        service
            .change_file_alias_ui(None, Some(alias.clone()))
            .unwrap();
        let item = alias.item().unwrap();
        let error = |action| service.file_action_ui(&item, action).unwrap_err().code;
        // The stub returns PermissionDenied for native actions. A stale
        // menu selection must be rejected before reaching that backend.
        assert_eq!(error(FileAction::Reveal), ErrorCode::PermissionDenied);
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert_eq!(error(FileAction::Reveal), ErrorCode::RevisionConflict);
        std::fs::remove_dir(&file).unwrap();
        std::fs::write(&file, []).unwrap();
        service.change_file_alias_ui(Some(&alias), None).unwrap();
        assert_eq!(error(FileAction::OpenWith), ErrorCode::RevisionConflict);
    }
}
