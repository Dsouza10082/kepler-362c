//! Development components of the asynchronous tacdb Rust SDK.
//!
//! This crate currently provides transport framing and a local bridge
//! connection with verified launch, startup negotiation and EOF shutdown.
//! The serial JSON pilot accepts inline property parameters and returns
//! inline values, collections and graph entities in batches or as a stream.

#![forbid(unsafe_code)]

mod code;
mod connection;
mod control;
mod data;
mod data_params;
mod data_value;
mod g2_data;
mod g2_request;
mod g2_rows;
mod highlight;
mod maintenance;
mod param_fragments;
mod row_fragments;
mod search;
mod transaction_wire;

pub mod framing;
pub mod hello;
pub mod launch;

pub use code::Code;
pub use connection::ankd::{
    AnkdCatalogToolRevision, AnkdEvidence, AnkdEvidenceChoice, AnkdEvidenceLookup,
    AnkdEvidenceSpan, AnkdQualificationReceipt, AnkdQualificationReceiptLookup,
    AnkdQualificationWorker, AnkdToolCitation, AnkdToolCitationStance, AnkdToolEvidence,
    AnkdToolSearchCandidate, AnkdToolSearchResult, AnkdToolSignature, MAX_ANKD_EVIDENCE_KEY_BYTES,
    MAX_ANKD_SEARCH_QUESTION_BYTES, MAX_ANKD_TOOL_SEARCH_INVENTORY,
};
pub use connection::{
    Connection, ConnectionError, ConnectionOptions, ParallelQueryBatch, ParallelQueryError,
    ParallelQueryStream, ParallelQueryStreams, ParallelRead, QueryCancellation, QueryStream,
    SharedQueryStream, SharedReadConnection, SharedReadError, SharedWriteError, Transaction,
};
pub use control::{CommitState, CommitToken, RequestError};
pub use data::{DataColumn, DataParams, DataReceipt, DataRequestError, DataResult, DataStats};
pub use data_value::{DataEdge, DataNode, DataPath, DataValue};
pub use highlight::{FieldHighlight, HighlightOptions, HighlightResult, TextFragment, TextSpan};
pub use maintenance::{
    BackupSummary, CheckLevel, CheckOptions, CheckProblem, CheckReport, ExportOmittedIndex,
    ExportOptions, ExportReport,
};
pub use search::{
    ExpansionPolicy, TextEntityKind, TextHit, TextSearchOptions, TextSearchResult, TextSearchStats,
};
pub use transaction_wire::{TransactionMode, TransactionReceipt, TransactionRequestError};
