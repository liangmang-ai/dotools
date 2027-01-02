use super::Request;
use dotools_protocol::{DomainError, DomainResult, ErrorCode, IpcPayload};
use uuid::Uuid;

impl Request<'_> {
    pub(super) fn clipboard_read(&self, limit: Option<usize>) -> DomainResult<IpcPayload> {
        if !self.grants.allow_clipboard_read {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "client is not authorized to read clipboard history",
            ));
        }
        const MAX_IPC_CLIPBOARD_LIMIT: usize = 50;
        const MAX_IPC_CLIPBOARD_BYTES: usize = 512 * 1024;
        const MAX_ENTRY_PREVIEW_BYTES: usize = 16 * 1024;
        let bounded_limit = limit.unwrap_or(20).min(MAX_IPC_CLIPBOARD_LIMIT);
        let raw_entries = self.service.storage.list_clipboard(None, bounded_limit)?;
        let mut total_bytes = 0usize;
        let mut entries = Vec::with_capacity(raw_entries.len());
        for mut entry in raw_entries {
            if let Some(ref mut text) = entry.text_content
                && text.len() > MAX_ENTRY_PREVIEW_BYTES
            {
                let mut cut = MAX_ENTRY_PREVIEW_BYTES;
                while !text.is_char_boundary(cut) {
                    cut -= 1;
                }
                text.truncate(cut);
                text.push('…');
            }
            let entry_bytes = serde_json::to_vec(&entry)
                .map_or(MAX_ENTRY_PREVIEW_BYTES, |v| v.len())
                .saturating_add(1);
            if !entries.is_empty()
                && total_bytes.saturating_add(entry_bytes) > MAX_IPC_CLIPBOARD_BYTES
            {
                break;
            }
            total_bytes = total_bytes.saturating_add(entry_bytes);
            entries.push(entry);
        }
        Ok(IpcPayload::ClipboardEntries { entries })
    }

    pub(super) fn clipboard_write(&self, text: String) -> DomainResult<IpcPayload> {
        if !self.grants.allow_clipboard_write {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "client is not authorized to write clipboard",
            ));
        }
        let id = Uuid::new_v4().to_string();
        self.service.storage.append_audit_log(
            self.client,
            "clipboard_write",
            Some(&id),
            &serde_json::json!({}),
        )?;
        let written = self.service.clipboard.write_text(&text);
        self.service.audit_receipt(
            self.client,
            "clipboard_write_result",
            &id,
            if written.is_ok() { "ok" } else { "failed" },
        );
        written?;
        Ok(IpcPayload::ClipboardWritten)
    }
}
