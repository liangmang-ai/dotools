use super::Request;
use dotools_protocol::{DomainError, DomainResult, ErrorCode, IpcPayload, ItemKind, ItemTarget};

impl Request<'_> {
    pub(super) fn search_items(
        &self,
        query: String,
        limit: Option<usize>,
    ) -> DomainResult<IpcPayload> {
        // Prevent empty-query history leakage when allow_history_read is false (PRD §12.2)
        if query.trim().is_empty() && !self.grants.allow_history_read {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "empty search returns recent history which requires `allow_history_read` grant",
            ));
        }
        let mut items = self.service.search_filtered(
            &query,
            limit.unwrap_or(20),
            self.grants.allow_history_read,
            |kind| match kind {
                ItemKind::Application => self.grants.allow_search_apps,
                ItemKind::File | ItemKind::Directory => self.grants.allow_search_files,
                ItemKind::Clipboard => self.grants.allow_clipboard_read,
                ItemKind::Reminder => self.grants.allow_reminders_summary_read,
                _ => true,
            },
        )?;
        // Local users can still activate native shortcuts with embedded arguments.
        // Do not advertise those links as usable catalog IDs to AI clients.
        items.retain(|item| match &item.target {
            ItemTarget::Application { app_id, path }
                if cfg!(windows) && path.to_ascii_lowercase().ends_with(".lnk") =>
            {
                self.service.plugins.app_catalog().lookup(app_id).is_ok()
            }
            _ => true,
        });
        Ok(IpcPayload::SearchResults { items })
    }

    pub(super) fn list_recent_history(&self, limit: Option<usize>) -> DomainResult<IpcPayload> {
        if !self.grants.allow_history_read {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "client is not authorized to read recent history",
            ));
        }
        let entries = self
            .service
            .storage
            .list_recent_history(limit.unwrap_or(20))?;
        Ok(IpcPayload::History { entries })
    }

    pub(super) fn list_pinned_items(&self) -> DomainResult<IpcPayload> {
        if !self.grants.allow_history_read {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "client is not authorized to read pinned items",
            ));
        }
        let items = self.service.storage.list_pinned_items()?;
        Ok(IpcPayload::Pinned { items })
    }
}
