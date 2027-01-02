use super::Request;
use dotools_protocol::{DomainError, DomainResult, ErrorCode, IpcPayload};
use dotools_storage::PluginStore;

impl Request<'_> {
    pub(super) fn get_operation(&self, operation_id: String) -> DomainResult<IpcPayload> {
        let op = self
            .service
            .storage
            .get_operation(&operation_id)?
            .ok_or_else(|| {
                DomainError::new(
                    ErrorCode::NotFound,
                    format!("operation `{operation_id}` not found"),
                )
            })?;
        if op.client_id != self.client {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "cannot inspect another client's operation",
            ));
        }
        Ok(IpcPayload::Operation { operation: op })
    }

    pub(super) fn list_pending_operations(&self) -> DomainResult<IpcPayload> {
        let operations = self
            .service
            .storage
            .list_pending_operations(Some(self.client))?;
        Ok(IpcPayload::Operations { operations })
    }

    pub(super) fn cancel_operation(&self, operation_id: String) -> DomainResult<IpcPayload> {
        let updated = self
            .service
            .storage
            .cancel_operation(&operation_id, self.client)?;
        if let Ok(mut map) = self.service.active_cancellations.lock()
            && let Some(tx) = map.remove(&operation_id)
        {
            let _ = tx.send(true);
        }
        Ok(IpcPayload::Operation { operation: updated })
    }
}
