use dotools_protocol::{DomainError, ErrorCode, StorageDiagnostic, StorageErrorKind as Kind};
use rusqlite::{Error as SqlError, ErrorCode as SqlCode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{io, sync::Arc};

// Only isolate malformed values. SQL, I/O and transaction errors always propagate.
pub(crate) fn readable<T>(
    row: rusqlite::Result<T>,
    table: &'static str,
) -> dotools_protocol::DomainResult<Option<T>> {
    match row {
        Ok(value) => Ok(Some(value)),
        Err(
            SqlError::FromSqlConversionFailure(..)
            | SqlError::InvalidColumnType(..)
            | SqlError::IntegralValueOutOfRange(..)
            | SqlError::Utf8Error(..),
        ) => {
            tracing::warn!(table, "skipping corrupt row");
            Ok(None)
        }
        Err(error) => Err(crate::plugins::storage_err(error)),
    }
}

// Only display queries supply the flag. Mutations, quota and authorization
// checks must still fail on corrupt records instead of assuming their absence.
pub(crate) fn display_rows<'a, T: 'a>(
    rows: impl Iterator<Item = rusqlite::Result<T>> + 'a,
    table: &'static str,
    skipped: Option<&'a AtomicBool>,
) -> impl Iterator<Item = dotools_protocol::DomainResult<T>> + 'a {
    rows.filter_map(move |row| {
        let Some(flag) = skipped else {
            return Some(row.map_err(crate::plugins::storage_err));
        };
        let result = readable(row, table).transpose();
        if result.is_none() {
            flag.store(true, Ordering::Relaxed);
        }
        result
    })
}

fn failure(
    kind: Kind,
    context: &str,
    native_code: Option<i32>,
    cause: Option<Arc<dyn std::error::Error + Send + Sync>>,
) -> DomainError {
    let mut diagnostic = StorageDiagnostic::new(kind, uuid::Uuid::new_v4().to_string());
    // Only use internal context labels and numeric error codes in logs. Even
    // the error's Display implementation can contain SQL or file contents.
    tracing::error!(
        error_id = %diagnostic.error_id,
        storage_kind = ?kind,
        ?native_code,
        context,
        "storage operation failed"
    );
    diagnostic.cause = cause;
    let mut error = DomainError::new(ErrorCode::StorageError, kind.message());
    error.storage = Some(Box::new(diagnostic));
    error
}

pub(crate) fn sqlite(context: &str, error: SqlError) -> DomainError {
    let kind = match error.sqlite_error_code() {
        Some(SqlCode::DatabaseBusy | SqlCode::DatabaseLocked) => Kind::Busy,
        Some(SqlCode::DiskFull) => Kind::DiskFull,
        Some(SqlCode::DatabaseCorrupt | SqlCode::NotADatabase) => Kind::Corrupt,
        Some(SqlCode::ReadOnly | SqlCode::PermissionDenied) => Kind::ReadOnly,
        Some(SqlCode::SystemIoFailure | SqlCode::CannotOpen) => Kind::Io,
        _ => match &error {
            SqlError::FromSqlConversionFailure(..)
            | SqlError::IntegralValueOutOfRange(..)
            | SqlError::InvalidColumnType(..)
            | SqlError::Utf8Error(..) => Kind::Corrupt,
            _ => Kind::Other,
        },
    };
    let code = error.sqlite_error().map(|e| e.extended_code.get());
    failure(kind, context, code, Some(Arc::new(error)))
}

/// Pass only a fixed operation label. File paths stay inside the original source.
pub fn io(context: &'static str, error: io::Error) -> DomainError {
    let kind = match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Kind::DiskFull,
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => Kind::ReadOnly,
        io::ErrorKind::ResourceBusy | io::ErrorKind::WouldBlock => Kind::Busy,
        _ => Kind::Io,
    };
    failure(kind, context, error.raw_os_error(), Some(Arc::new(error)))
}

/// Converts a stored JSON decoding failure to a storage error with its original source.
pub fn json(error: serde_json::Error) -> DomainError {
    failure(
        Kind::Corrupt,
        "decode stored JSON",
        None,
        Some(Arc::new(error)),
    )
}

/// A local consistency check failed without an underlying OS or SQLite error.
pub fn corrupt_record(context: &'static str) -> DomainError {
    failure(Kind::Corrupt, context, None, None)
}
