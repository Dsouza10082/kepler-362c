//! Errors raised by domain validation.

/// Validation and integrity errors of the domain types.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DomainError {
    #[error("invalid agent id: {0}")]
    InvalidAgentId(String),
    #[error("invalid knowledge key: {0}")]
    InvalidKey(String),
    #[error("invalid knowledge kind: {0}")]
    InvalidKind(String),
    #[error("invalid meta for {kind}: {reason}")]
    InvalidMeta { kind: String, reason: String },
    #[error("content too large: {bytes} bytes")]
    ContentTooLarge { bytes: u64 },
    #[error("key part contains U+001F")]
    UnitSeparator,
    #[error("invalid origin: {0}")]
    InvalidOrigin(String),
    #[error("invalid id: {0}")]
    InvalidId(String),
    #[error("integrity mismatch: {0}")]
    Integrity(String),
    #[error("value cannot be canonicalized: {0}")]
    NotCanonical(String),
}
