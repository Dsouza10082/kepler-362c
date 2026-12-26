//! The pinned tacdb bridge (index §4.4).

use std::ffi::OsString;
use std::path::PathBuf;

use crate::error::{ErrorKind, StorageError};

/// The bridge binary and its pinned SHA-256 (spec-mãe §11.1 item 1).
#[derive(Debug, Clone)]
pub struct BridgeConfig {
    pub binary: PathBuf,
    pub sha256_hex: String,
}

impl BridgeConfig {
    /// TACDB_BIN (absolute), TACDB_SHA256 (64 lowercase hex).
    pub fn from_env() -> Result<Self, StorageError> {
        Self::from_values(
            std::env::var_os("TACDB_BIN"),
            std::env::var_os("TACDB_SHA256"),
        )
    }

    /// `"sha256:<hex>"`, the build id written to `:TacSchema` and manifests.
    pub fn tacdb_build(&self) -> String {
        format!("sha256:{}", self.sha256_hex)
    }

    fn from_values(
        binary: Option<OsString>,
        sha256: Option<OsString>,
    ) -> Result<Self, StorageError> {
        let missing = |name: &str| {
            StorageError::with_code(
                ErrorKind::Unavailable,
                "bridge_missing",
                format!("{name} is not set"),
            )
        };
        let binary = PathBuf::from(
            binary
                .filter(|b| !b.is_empty())
                .ok_or_else(|| missing("TACDB_BIN"))?,
        );
        let sha256 = sha256
            .filter(|s| !s.is_empty())
            .ok_or_else(|| missing("TACDB_SHA256"))?;
        if !binary.is_absolute() {
            return Err(StorageError::new(
                ErrorKind::Validation,
                format!("TACDB_BIN must be absolute: {}", binary.display()),
            ));
        }
        let sha256_hex = sha256
            .into_string()
            .map_err(|_| StorageError::new(ErrorKind::Validation, "TACDB_SHA256 is not UTF-8"))?;
        if !is_sha256_hex(&sha256_hex) {
            return Err(StorageError::new(
                ErrorKind::Validation,
                "TACDB_SHA256 must be 64 lowercase hex characters",
            ));
        }
        Ok(Self { binary, sha256_hex })
    }
}

/// 64 lowercase hex characters.
pub(crate) fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
