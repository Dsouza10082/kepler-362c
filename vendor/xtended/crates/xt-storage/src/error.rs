//! Storage errors: the SPEC §10.4.3 classes plus domain-level kinds (index §4.4).

use tacdb::ConnectionError;
use tacdb::hello::StartupCode;
use tacdb::launch::LaunchError;
use xt_domain::ports::StoreError;

/// Diagnostic code of a duplicate found on a unique key (spec-mãe §11.4).
pub const STORAGE_KEY_CONFLICT: &str = "storage_key_conflict";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// Retryable admission errors (`DB_BUSY`, `BUSY_TIMEOUT`, ...).
    Contention,
    /// `RESOURCE_LIMIT`, `LIMIT_EXCEEDED`, `WRITE_TX_TIMEOUT`.
    Budget,
    /// `COMMIT_PENDING`, `COMMIT_UNKNOWN`: the outcome is decided by `op_id`.
    Uncertain,
    /// The bridge is gone or refuses work; the actor reopens it.
    HandleLost,
    /// A catalog query was refused by the engine (a bug, never retried).
    CatalogBug,
    Index,
    Data,
    /// `LOCKED`, `INSECURE_PERMISSIONS`, `UNSAFE_PATH`, `READ_ONLY`.
    File,
    /// A create-only operation found its unique key with other content.
    DuplicateKey,
    /// Two nodes share a unique key, or an `op_id` came back with another digest.
    KeyConflict,
    /// Optimistic concurrency: `expected_revision` or `expected_seq` differ.
    RevisionConflict,
    NotFound,
    Validation,
    /// The bridge is not available (reopening, missing binary, wrong checksum).
    Unavailable,
    Io,
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("{kind:?} ({code:?}): {message}")]
pub struct StorageError {
    pub kind: ErrorKind,
    pub code: Option<String>,
    pub message: String,
    pub commit_token: Option<[u8; 16]>,
}

impl StorageError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            code: None,
            message: message.into(),
            commit_token: None,
        }
    }

    pub fn with_code(kind: ErrorKind, code: &str, message: impl Into<String>) -> Self {
        Self {
            kind,
            code: Some(code.to_owned()),
            message: message.into(),
            commit_token: None,
        }
    }

    /// The `storage_key_conflict` error for one blocked key.
    pub fn key_conflict(key: &str, message: impl Into<String>) -> Self {
        Self::with_code(
            ErrorKind::KeyConflict,
            STORAGE_KEY_CONFLICT,
            format!("{key}: {}", message.into()),
        )
    }

    /// True when the actor must close and reopen the bridge.
    pub fn loses_handle(&self) -> bool {
        matches!(self.kind, ErrorKind::HandleLost | ErrorKind::Uncertain)
    }
}

impl From<StorageError> for StoreError {
    fn from(error: StorageError) -> Self {
        let message = error.message;
        match error.kind {
            ErrorKind::Unavailable | ErrorKind::HandleLost | ErrorKind::Contention => {
                StoreError::Unavailable
            }
            // A blocked key or an uncertain commit puts only that operation in Recovering.
            ErrorKind::Uncertain | ErrorKind::KeyConflict | ErrorKind::Data => {
                StoreError::Recovering(message)
            }
            ErrorKind::DuplicateKey => StoreError::DuplicateKey(message),
            ErrorKind::RevisionConflict => StoreError::Conflict(message),
            ErrorKind::NotFound => StoreError::NotFound,
            ErrorKind::Validation => StoreError::Invalid(message),
            ErrorKind::Budget
            | ErrorKind::CatalogBug
            | ErrorKind::Index
            | ErrorKind::File
            | ErrorKind::Io => StoreError::Io(message),
        }
    }
}

/// Maps a bridge error code to its SPEC §10.4.3 class.
pub fn kind_for_code(code: &str) -> ErrorKind {
    match code {
        "DB_BUSY"
        | "BUSY_TIMEOUT"
        | "WRITER_QUEUE_FULL"
        | "TOO_MANY_TRANSACTIONS"
        | "COMMIT_QUEUE_FULL"
        | "WAL_LIMIT"
        | "SNAPSHOT_EXPIRED" => ErrorKind::Contention,
        "RESOURCE_LIMIT" | "LIMIT_EXCEEDED" | "WRITE_TX_TIMEOUT" => ErrorKind::Budget,
        "COMMIT_PENDING" | "COMMIT_UNKNOWN" => ErrorKind::Uncertain,
        "RECOVERY_REQUIRED" => ErrorKind::HandleLost,
        "QUERY_LEX"
        | "QUERY_PARSE"
        | "QUERY_SEMANTIC"
        | "QUERY_UNSUPPORTED"
        | "PARAM_MISSING"
        | "PARAM_TYPE"
        | "TYPE_MISMATCH"
        | "QUERY_WRITE_REQUIRES_EXEC" => ErrorKind::CatalogBug,
        "INDEX_NOT_FOUND" | "INDEX_BUILDING" | "INDEX_BUILD_FAILED" | "INDEX_INVALID" => {
            ErrorKind::Index
        }
        "CORRUPT" | "INDEX_INCONSISTENT" => ErrorKind::Data,
        "LOCKED" | "INSECURE_PERMISSIONS" | "UNSAFE_PATH" | "READ_ONLY" => ErrorKind::File,
        "UNIQUE_VIOLATION" => ErrorKind::DuplicateKey,
        "NOT_FOUND" => ErrorKind::NotFound,
        _ => ErrorKind::Io,
    }
}

fn startup_code(code: &StartupCode) -> String {
    match code {
        StartupCode::Locked => "LOCKED".to_owned(),
        StartupCode::Corrupt => "CORRUPT".to_owned(),
        StartupCode::UnsafePath => "UNSAFE_PATH".to_owned(),
        StartupCode::RecoveryRequired => "RECOVERY_REQUIRED".to_owned(),
        StartupCode::UnsupportedFormat => "UNSUPPORTED_FORMAT".to_owned(),
        StartupCode::InvalidArgument => "INVALID_ARGUMENT".to_owned(),
        StartupCode::VersionIncompatible => "VERSION_INCOMPATIBLE".to_owned(),
        StartupCode::Io => "IO".to_owned(),
        StartupCode::NoSpace => "NO_SPACE".to_owned(),
        StartupCode::ResourceLimit => "RESOURCE_LIMIT".to_owned(),
        StartupCode::Canceled => "CANCELED".to_owned(),
        StartupCode::Deadline => "DEADLINE".to_owned(),
        StartupCode::ReadOnly => "READ_ONLY".to_owned(),
        StartupCode::Closed => "CLOSED".to_owned(),
        StartupCode::Unknown(code) => code.clone(),
    }
}

/// Converts an SDK error into a [`StorageError`] with the SPEC §10.4.3 class.
/// Public so that every module that talks to a bridge (plan 04's `image_db`
/// included) uses the same classification.
pub fn from_sdk(context: &str, error: ConnectionError) -> StorageError {
    let (code, detail, token) = match &error {
        ConnectionError::DataRequest(failure) => (
            Some(failure.failure.code.clone()),
            Some(failure.failure.message.clone()),
            failure.token,
        ),
        ConnectionError::TransactionRequest(failure) => (
            Some(failure.failure.code.clone()),
            Some(failure.failure.message.clone()),
            failure.token,
        ),
        ConnectionError::Request(failure) | ConnectionError::FatalRequest(failure) => (
            Some(failure.code.clone()),
            Some(failure.message.clone()),
            None,
        ),
        ConnectionError::Rejected(rejection) => (
            Some(startup_code(&rejection.code)),
            Some(rejection.message.clone()),
            None,
        ),
        ConnectionError::Launch(LaunchError::DigestMismatch) => {
            (Some("BRIDGE_CHECKSUM".to_owned()), None, None)
        }
        ConnectionError::Launch(LaunchError::VerifyIo(io))
            if io.kind() == std::io::ErrorKind::NotFound =>
        {
            (Some("BRIDGE_MISSING".to_owned()), None, None)
        }
        _ => (None, None, None),
    };
    let kind = match (&error, code.as_deref()) {
        (ConnectionError::FatalRequest(_), _) => ErrorKind::HandleLost,
        (_, Some("BRIDGE_CHECKSUM" | "BRIDGE_MISSING")) => ErrorKind::Unavailable,
        (ConnectionError::Rejected(_), Some("LOCKED" | "UNSAFE_PATH" | "READ_ONLY")) => {
            ErrorKind::File
        }
        (ConnectionError::Rejected(_), Some("CORRUPT")) => ErrorKind::Data,
        (ConnectionError::Rejected(_), _) => ErrorKind::Unavailable,
        (_, Some(code)) => kind_for_code(code),
        (
            ConnectionError::Launch(_)
            | ConnectionError::Hello(_)
            | ConnectionError::StartupTimeout
            | ConnectionError::ProcessHandles,
            None,
        ) => ErrorKind::Unavailable,
        (ConnectionError::DataResultLimit, None) => ErrorKind::Budget,
        (
            ConnectionError::DataEncode(_)
            | ConnectionError::ParamFragmentsUnavailable
            | ConnectionError::JsonDataRequired
            | ConnectionError::DataProfileUnavailable
            | ConnectionError::InvalidMaintenanceArgument(_),
            None,
        ) => ErrorKind::CatalogBug,
        _ => ErrorKind::HandleLost,
    };
    let message = match detail {
        Some(detail) => format!("{context}: {error}: {detail}"),
        None => format!("{context}: {error}"),
    };
    StorageError {
        kind,
        code,
        message,
        commit_token: token.map(|token| *token.as_bytes()),
    }
}

pub(crate) fn from_ankd_sdk(context: &str, error: ConnectionError) -> StorageError {
    match error {
        ConnectionError::AnkdUnavailable => StorageError::with_code(
            ErrorKind::Unavailable,
            "ANKD_UNSUPPORTED",
            format!("{context}: {error}"),
        ),
        ConnectionError::InvalidAnkdArgument(_) => StorageError::with_code(
            ErrorKind::Validation,
            "INVALID_ARGUMENT",
            format!("{context}: {error}"),
        ),
        ConnectionError::DataEncode(_) => StorageError::with_code(
            ErrorKind::Budget,
            "LIMIT_EXCEEDED",
            format!("{context}: ANKD request exceeds the negotiated frame limit"),
        ),
        error => {
            let mut mapped = from_sdk(context, error);
            mapped.kind = match mapped.code.as_deref() {
                Some("INVALID_ARGUMENT") => ErrorKind::Validation,
                Some("DUPLICATE_KEY") => ErrorKind::KeyConflict,
                Some("CANCELED" | "DEADLINE") => ErrorKind::Unavailable,
                _ => mapped.kind,
            };
            mapped
        }
    }
}
