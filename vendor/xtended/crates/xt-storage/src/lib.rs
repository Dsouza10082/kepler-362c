//! The two tacdb databases of an xtended agent (spec-mãe §3.2, index §4.4):
//! one actor per file, the closed Cypher catalog, the `:KnowledgeOutbox`
//! bridge, `init`, `open`, and backup and restore of the pair.
#![forbid(unsafe_code)]

mod actor;
pub mod backup;
pub mod bridge_db;
pub mod cli;
pub mod config;
pub mod error;
pub mod image_db;
pub mod indexes;
pub mod init;
pub mod knowledge;
pub mod open;
pub mod outbox;
pub mod paths;
pub mod probe;
pub mod queries;
pub mod schema;
pub mod sessions;

pub use actor::BlockedKey;
pub use backup::{PAIR_MANIFEST_FILE, PairImage, PairManifest, backup_pair, restore_pair};
pub use bridge_db::{BRIDGE_SCHEMA_VERSION, BridgeDb, BridgeRecord};
pub use config::BridgeConfig;
pub use error::{ErrorKind, STORAGE_KEY_CONFLICT, StorageError};
pub use image_db::{
    IMAGE_ALLOWED_LABELS, ImageDbContent, image_db_logical_digest, read_image_db, write_image_db,
};
pub use init::{InitReport, init_agent, upgrade_indexes};
pub use knowledge::{
    ImportBatch, ImportReport, KnowledgeHandle, KnowledgeItem, PendingActivation, PendingReference,
    PendingReferences, TACINFERENCE_URL_SETTING,
};
pub use open::{
    Health, Integrity, OpenError, OpenOptions, ReopenPolicy, Storage, StorageStatus, open,
    open_with_ankd_synonyms,
};
pub use outbox::{DriveReport, KnowledgeMutation, LearningDraft, OutboxDriver};
pub use paths::AgentPaths;
pub use probe::{Capabilities, Capability};
pub use schema::SCHEMA_VERSION;
pub use sessions::SessionsHandle;
pub use tacdb::{
    AnkdCatalogToolRevision, AnkdEvidence, AnkdEvidenceLookup, AnkdEvidenceSpan,
    AnkdQualificationReceipt, AnkdQualificationReceiptLookup, AnkdQualificationWorker,
    AnkdToolSearchCandidate, AnkdToolSearchResult, MAX_ANKD_SEARCH_QUESTION_BYTES,
    MAX_ANKD_TOOL_SEARCH_INVENTORY,
};
