//! Identifiers: the validated `AgentId`, one UUID newtype per id, and the id/clock sources.

use std::fmt;
use std::str::FromStr;

use sha2::{Digest, Sha256};

use crate::error::DomainError;

/// Agent identifier, `^[a-z0-9][a-z0-9-]{0,62}$` (SPEC §10.2.1).
/// Serialized as a string and validated on deserialize.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(try_from = "String", into = "String")]
pub struct AgentId(String);

impl AgentId {
    pub const MAX_LEN: usize = 63;

    pub fn parse(s: &str) -> Result<Self, DomainError> {
        let bytes = s.as_bytes();
        let valid_len = !bytes.is_empty() && bytes.len() <= Self::MAX_LEN;
        let valid_first = bytes
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        let valid_rest = bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
        if valid_len && valid_first && valid_rest {
            Ok(Self(s.to_owned()))
        } else {
            Err(DomainError::InvalidAgentId(s.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AgentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for AgentId {
    type Error = DomainError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<AgentId> for String {
    fn from(value: AgentId) -> Self {
        value.0
    }
}

/// Source of fresh UUIDv7 values. Injected so the reducer stays pure.
pub trait IdSource: Send + Sync {
    fn uuid_v7(&self) -> uuid::Uuid;
}

/// Source of wall-clock milliseconds since the Unix epoch.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
}

/// Production id source: `Uuid::now_v7()`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemIds;

impl IdSource for SystemIds {
    fn uuid_v7(&self) -> uuid::Uuid {
        uuid::Uuid::now_v7()
    }
}

/// Production clock: `SystemTime::now()`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        let elapsed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
    }
}

/// Parses the canonical form (lowercase, hyphenated) and nothing else.
fn parse_canonical_uuid(s: &str) -> Result<uuid::Uuid, DomainError> {
    let parsed = uuid::Uuid::try_parse(s).map_err(|_| DomainError::InvalidId(s.to_owned()))?;
    if parsed.hyphenated().to_string() == s {
        Ok(parsed)
    } else {
        Err(DomainError::InvalidId(s.to_owned()))
    }
}

macro_rules! uuid_id {
    ($($(#[$meta:meta])* $name:ident),+ $(,)?) => {$(
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(pub uuid::Uuid);

        impl $name {
            /// A fresh id from the injected source.
            pub fn generate(ids: &dyn IdSource) -> Self {
                Self(ids.uuid_v7())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0.hyphenated(), f)
            }
        }

        impl FromStr for $name {
            type Err = DomainError;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                parse_canonical_uuid(s).map(Self)
            }
        }

        impl TryFrom<String> for $name {
            type Error = DomainError;
            fn try_from(value: String) -> Result<Self, Self::Error> {
                value.parse()
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.to_string()
            }
        }
    )+};
}

uuid_id!(
    /// A session, stable from creation to the end.
    SessionId,
    /// One turn of a session.
    TurnId,
    /// One durable journal event.
    EventId,
    /// One storage operation (bridge, import). Also derivable from a digest.
    OpId,
    /// One tool call (idempotent per turn).
    CallId,
    /// One cancellable unit of effect work (decision, preimage capture, tool call).
    RunId,
    /// One daemon boot.
    InstanceId,
    /// One plan (shared by its revisions).
    PlanId,
    /// One approval grant.
    GrantId,
    /// One admitted inbox message.
    MessageId,
);

impl OpId {
    /// Stable id derived from a hex digest: UUIDv8 from the first 16 bytes of
    /// sha256(lowercase digest). Hex case does not change the id; lowercase input hashes
    /// exactly as before the normalization.
    pub fn from_digest(digest_hex: &str) -> Self {
        let hash = Sha256::digest(digest_hex.to_ascii_lowercase().as_bytes());
        let mut buf = [0u8; 16];
        buf.copy_from_slice(&hash[..16]);
        Self(uuid::Uuid::new_v8(buf))
    }
}
