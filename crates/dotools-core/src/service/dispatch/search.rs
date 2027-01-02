use super::Request;
use dotools_protocol::{DomainError, DomainResult, ErrorCode, IpcPayload, ItemKind, ItemTarget};

fn shortcut_id(target: &ItemTarget) -> Option<&str> {
    match target {
        ItemTarget::Application { app_id, path }
            if cfg!(windows) && path.to_ascii_lowercase().ends_with(".lnk") =>
        {
            Some(app_id)
        }
        _ => None,
    }
}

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
        // Opt-in diagnostics count only permitted candidates. Neither user
        // input nor paths, IDs, names or ungranted rows enter these events.
        let matching = tracing::enabled!(target: "dotools_mcp_search", tracing::Level::DEBUG)
            .then(std::time::Instant::now);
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
        let matched = matching.map(|start| start.elapsed());
        let checking = matching.map(|_| std::time::Instant::now());
        let candidates = items.len();
        let mut checked = 0;
        // Preserve fresh validation for every shortcut (including its bound
        // executable and argument policy), but initialize COM only once per
        // batch. Avoid paying for a shell apartment for non-shortcut results.
        if items.iter().any(|item| shortcut_id(&item.target).is_some()) {
            dotools_platform::apps::with_shortcut_batch(|| {
                items.retain(|item| {
                    let Some(id) = shortcut_id(&item.target) else {
                        return true;
                    };
                    checked += 1;
                    self.service.plugins.app_catalog().lookup(id).is_ok()
                });
            });
        }
        if let (Some(matched), Some(start)) = (matched, checking) {
            tracing::debug!(target: "dotools_mcp_search",
                match_ns = matched.as_nanos() as u64,
                shortcut_ns = start.elapsed().as_nanos() as u64,
                candidates, checked, blocked = candidates - items.len());
        }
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
