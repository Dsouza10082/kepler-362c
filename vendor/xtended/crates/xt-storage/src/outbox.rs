//! The `:KnowledgeOutbox` bridge (SPEC §10.2.3), generic over the closed
//! mutation enum: tx1 in sessions, tx2 in knowledge, tx3 in sessions.

use sha2::{Digest, Sha256};
use xt_domain::ids::OpId;
use xt_domain::knowledge::canonical_json;
use xt_domain::ports::OutboxEntry;

use crate::error::{ErrorKind, StorageError};
use crate::knowledge::{KnowledgeHandle, op_key};
use crate::sessions::SessionsHandle;

/// Failpoint after tx1 commits (index §4.1).
pub const FP_AFTER_TX1: &str = "bridge.after_tx1";
/// Failpoint after tx2 commits (index §4.1).
pub const FP_AFTER_TX2: &str = "bridge.after_tx2";
/// Pending entries per batch.
const BATCH: u32 = 32;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LearningDraft {
    pub learning_id: String,
    pub summary: String,
    pub detail: String,
    pub source_session_id: String,
    pub source_event_id: String,
}

/// Every knowledge change that may come from a session. Closed on purpose.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum KnowledgeMutation {
    CreateLearning(LearningDraft),
}

impl KnowledgeMutation {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::CreateLearning(_) => "create_learning",
        }
    }

    /// `payload_json` is the canonical JSON of the tagged mutation; `digest` its sha256.
    pub fn to_entry(&self, op_id: OpId, now_ms: i64) -> OutboxEntry {
        let value = serde_json::to_value(self).expect("mutation serializes");
        let payload_json =
            canonical_json(&value).expect("typed mutation has no integer beyond 2^53");
        OutboxEntry {
            op_id,
            kind: self.kind().to_owned(),
            digest: hex::encode(Sha256::digest(payload_json.as_bytes())),
            payload_json,
            created_at_ms: now_ms,
        }
    }

    /// Parses an entry and checks its kind and digest.
    pub fn from_entry(entry: &OutboxEntry) -> Result<Self, StorageError> {
        let invalid = |message: String| StorageError::new(ErrorKind::Validation, message);
        let mutation: Self = serde_json::from_str(&entry.payload_json)
            .map_err(|error| invalid(format!("outbox {}: {error}", entry.op_id)))?;
        if mutation.kind() != entry.kind {
            return Err(invalid(format!(
                "outbox {}: kind {} does not match payload {}",
                entry.op_id,
                entry.kind,
                mutation.kind()
            )));
        }
        let digest = hex::encode(Sha256::digest(entry.payload_json.as_bytes()));
        if digest != entry.digest {
            return Err(invalid(format!(
                "outbox {}: digest {} does not match payload {digest}",
                entry.op_id, entry.digest
            )));
        }
        Ok(mutation)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriveReport {
    pub applied: u32,
    pub already_applied: u32,
    pub conflicts: Vec<OpId>,
}

/// Drives pending entries through tx2 and tx3.
pub struct OutboxDriver {
    knowledge: KnowledgeHandle,
    sessions: SessionsHandle,
}

impl OutboxDriver {
    pub fn new(knowledge: KnowledgeHandle, sessions: SessionsHandle) -> Self {
        Self {
            knowledge,
            sessions,
        }
    }

    /// Runs tx2 + tx3 for every pending entry, in batches of 32. Only a lost or
    /// unavailable bridge stops the drive. A failure the entry itself causes
    /// blocks `op:<op_id>` in memory and is reported in `conflicts`; a refusal
    /// of the environment leaves the entry pending. Either way the next entry follows.
    pub async fn drive(&self) -> Result<DriveReport, StorageError> {
        let mut report = DriveReport::default();
        let mut after = String::new();
        loop {
            let batch = self.sessions.pending_outbox_after(&after, BATCH).await?;
            let full = batch.len() == BATCH as usize;
            for entry in batch {
                after = entry.op_id.to_string();
                let op_id = entry.op_id;
                if self.knowledge.is_blocked(op_key(op_id)).await? {
                    report.conflicts.push(op_id);
                    continue;
                }
                let applied = match self.knowledge.apply_outbox_detailed(entry).await {
                    Ok((commit_id, already)) => {
                        xt_failpoint::hit(FP_AFTER_TX2);
                        self.sessions
                            .mark_outbox_applied(op_id, commit_id)
                            .await
                            .map(|()| already)
                    }
                    Err(error) => Err(error),
                };
                match applied {
                    Ok(true) => report.already_applied += 1,
                    Ok(false) => report.applied += 1,
                    Err(error) => match entry_failure(&error) {
                        EntryFailure::StopDrive => return Err(error),
                        EntryFailure::RetryLater => {
                            tracing::warn!(%op_id, %error, "outbox entry left for the next drive");
                        }
                        EntryFailure::Blocked => {
                            tracing::warn!(%op_id, %error, "outbox entry blocked");
                            report.conflicts.push(op_id);
                        }
                        EntryFailure::Block => {
                            self.knowledge
                                .block(op_key(op_id), format!("outbox entry refused: {error}"))
                                .await?;
                            report.conflicts.push(op_id);
                        }
                    },
                }
            }
            if !full {
                return Ok(report);
            }
        }
    }
}

/// What the drive does after one entry failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryFailure {
    /// The bridge is lost or unavailable: nothing else can be applied now.
    StopDrive,
    /// The environment refused it: the entry stays pending, unblocked.
    RetryLater,
    /// A key conflict already blocked and diagnosed by the actor.
    Blocked,
    /// The entry itself cannot be applied: block `op:<op_id>` and move on.
    Block,
}

/// Only errors the entry itself causes block `op:<op_id>`; a refusal of the
/// environment leaves the entry pending for the next drive (after a reopen or
/// at the next `open`), so a valid entry is never blocked until a restart.
pub(crate) fn entry_failure(error: &StorageError) -> EntryFailure {
    match error.kind {
        // The bridge is lost (`loses_handle()`: `HandleLost`, and `Uncertain`
        // for a commit whose outcome is unknown) or not available.
        ErrorKind::HandleLost | ErrorKind::Uncertain | ErrorKind::Unavailable => {
            EntryFailure::StopDrive
        }
        ErrorKind::KeyConflict => EntryFailure::Blocked,
        // Bad payload, kind or digest; a query the mutation cannot run; a
        // create-only key taken by other content; a stale expected revision.
        // Retrying the same entry fails the same way.
        ErrorKind::Validation
        | ErrorKind::CatalogBug
        | ErrorKind::DuplicateKey
        | ErrorKind::RevisionConflict => EntryFailure::Block,
        // Admission, budgets (`WRITE_TX_TIMEOUT`, `RESOURCE_LIMIT`,
        // `LIMIT_EXCEEDED`), the file (`READ_ONLY`, `LOCKED`), indexes, data
        // (`CORRUPT`, a row of unexpected shape), unknown codes (`Io`), and
        // the outbox entry gone from under tx3 (`NotFound`).
        ErrorKind::Contention
        | ErrorKind::Budget
        | ErrorKind::File
        | ErrorKind::Index
        | ErrorKind::Data
        | ErrorKind::NotFound
        | ErrorKind::Io => EntryFailure::RetryLater,
    }
}
