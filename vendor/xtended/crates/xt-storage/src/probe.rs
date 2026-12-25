//! Capability probes (SPEC §10.10, spec-mãe §11.4).

use tacdb::{DataParams, TextSearchOptions, Transaction};

use crate::actor::{rows, sdk_code};
use crate::error::{ErrorKind, StorageError, from_sdk};
use crate::indexes;
use crate::queries;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Supported,
    Unsupported,
}

impl Capability {
    pub fn is_supported(self) -> bool {
        self == Self::Supported
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Capabilities {
    pub property_index: Capability,
    pub label_predicate: Capability,
    pub min_match: Capability,
}

impl Capabilities {
    /// The JSON kept in `:TacSchema.capabilities`.
    pub(crate) fn to_json(self) -> String {
        serde_json::to_string(&self).expect("capabilities serialize")
    }

    pub(crate) fn from_json(text: &str) -> Result<Self, StorageError> {
        serde_json::from_str(text).map_err(|error| {
            StorageError::new(
                ErrorKind::Data,
                format!("invalid :TacSchema.capabilities: {error}"),
            )
        })
    }
}

/// Codes that mean "this engine does not have the capability" (SPEC §10.10).
fn is_absence(code: Option<&str>) -> bool {
    matches!(
        code,
        Some("QUERY_SEMANTIC" | "QUERY_UNSUPPORTED" | "INVALID_ARGUMENT")
    )
}

/// `queries::PROBE_LABEL_PREDICATE`: planned without running or taking the writer.
pub(crate) async fn label_predicate(tx: &mut Transaction<'_>) -> Result<Capability, StorageError> {
    match rows(tx, &queries::PROBE_LABEL_PREDICATE, &DataParams::new()).await {
        Ok(_) => Ok(Capability::Supported),
        Err(error) if is_absence(error.code.as_deref()) => Ok(Capability::Unsupported),
        Err(error) => Err(error),
    }
}

/// A real `min_match: 1` search on `learning_text`: options are only validated on execution.
pub(crate) async fn min_match(tx: &mut Transaction<'_>) -> Result<Capability, StorageError> {
    let options = TextSearchOptions {
        min_match: 1,
        limit: 1,
        ..Default::default()
    };
    match tx.search_text(indexes::LEARNING_TEXT, "a", &options).await {
        Ok(_) => Ok(Capability::Supported),
        Err(error) if is_absence(sdk_code(&error)) => Ok(Capability::Unsupported),
        Err(error) => Err(from_sdk("probe min_match", error)),
    }
}
