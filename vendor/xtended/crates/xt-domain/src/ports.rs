//! Ports implemented by infrastructure crates. Only `std::future` is used here.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::approval::ApprovalGrant;
use crate::event::{
    Intent, ManagedToolActivity, MessageMode, Phase, Provenance, SessionEvent, ToolResult,
};
use crate::ids::{AgentId, CallId, EventId, MessageId, OpId, SessionId, TurnId};
use crate::knowledge::{ActiveSet, Kind, KnowledgePin, Revision};
use crate::plan::{Plan, PlanDraft, SimTool};

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InstructionSegment {
    pub kind: Kind,
    pub key: String,
    pub revision: u64,
    pub sha256: String,
    pub content: String,
    /// training.meta.model_selector of the revision (spec §5.2); None for persona and for null selectors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_selector: Option<String>,
}

/// A model/* or route/* revision fixed by the turn's pins: no content, only the meta (spec §3.1).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PinnedItem {
    pub key: String,
    pub revision: u64,
    pub sha256: String,
    pub meta: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Observation {
    ToolResult {
        call_id: CallId,
        tool: SimTool,
        path: String,
        result: ToolResult,
    },
    Steer {
        text: String,
    },
}

/// Where a recalled fragment comes from: a label and its key or id, e.g. `("Learning", "<learning_id>")`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecallSource {
    pub label: String,
    pub key: String,
}

/// A fragment recalled for a decision (desenho 03b §6).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecalledFragment {
    pub source: RecallSource,
    /// Revision number or sha256 of the source.
    pub revision: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DecisionRequest {
    pub session_id: SessionId,
    pub turn_id: TurnId,
    pub step: u32,
    pub phase: Phase,
    pub user_text: String,
    pub instructions: Vec<InstructionSegment>,
    pub observations: Vec<Observation>,
    pub plan: Option<Plan>,
    /// Always empty in S1; filled by S5. Absent in requests serialized before the field existed.
    #[serde(default)]
    pub recalled: Vec<RecalledFragment>,
    /// Every pinned model/*, by key; filled by the DecisionEngine (plan 05). Empty in S1 requests.
    #[serde(default)]
    pub models: Vec<PinnedItem>,
    /// Every pinned route/*, by key (key = class); filled by the DecisionEngine (plan 05).
    #[serde(default)]
    pub routes: Vec<PinnedItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Decision {
    Answer {
        text: String,
    },
    Inspect {
        paths: Vec<String>,
    },
    Propose {
        intent: Intent,
        plan: PlanDraft,
        text: String,
    },
    Clarify {
        question: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DecisionReply {
    pub decision: Decision,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    Rejected,
    Exhausted,
    Unavailable,
    NeedsConfiguration,
}

impl FailureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FailureKind::Rejected => "rejected",
            FailureKind::Exhausted => "exhausted",
            FailureKind::Unavailable => "unavailable",
            FailureKind::NeedsConfiguration => "needs_configuration",
        }
    }
}

/// snake_case, as in serde.
impl fmt::Display for FailureKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Replaces the S1 enum (spec §3.1). Display: "{kind}: {reason}" — it becomes DecisionFailed.error.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, thiserror::Error)]
#[error("{kind}: {reason}")]
pub struct ProviderFailure {
    pub kind: FailureKind,
    /// A `reducer::reasons` constant.
    pub reason: String,
    /// What was tried: model, usage, suggestion, fallback.
    #[serde(default)]
    pub provenance: Option<Provenance>,
}

impl ProviderFailure {
    pub fn new(kind: FailureKind, reason: &str) -> ProviderFailure {
        ProviderFailure {
            kind,
            reason: reason.to_owned(),
            provenance: None,
        }
    }

    pub fn with_provenance(self, provenance: Provenance) -> ProviderFailure {
        ProviderFailure {
            provenance: Some(provenance),
            ..self
        }
    }
}

/// Ephemeral text of the assistant (spec §3.5, §5.4). Never journaled.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DeltaEvent {
    /// `n` from 0, continuous in the attempt.
    AssistantDelta {
        turn_id: TurnId,
        step: u32,
        attempt: u32,
        n: u32,
        text: String,
    },
    /// The attempt's deltas are discarded.
    AssistantDeltaReset {
        turn_id: TurnId,
        step: u32,
        attempt: u32,
    },
}

type DeltaFn = dyn Fn(DeltaEvent) + Send + Sync;
type ManagedActivityFn =
    dyn Fn(ManagedToolActivity) -> BoxFut<'static, Result<(), StoreError>> + Send + Sync;

/// Cheap to clone; `emit` never blocks (the runtime's sink is a broadcast send).
#[derive(Clone)]
pub struct DeltaSink {
    inner: Option<Arc<DeltaFn>>,
    managed_activity: Option<Arc<ManagedActivityFn>>,
}

impl DeltaSink {
    pub fn new(f: impl Fn(DeltaEvent) + Send + Sync + 'static) -> DeltaSink {
        DeltaSink {
            inner: Some(Arc::new(f)),
            managed_activity: None,
        }
    }

    /// What the deterministic provider and S1-style tests pass.
    pub fn discard() -> DeltaSink {
        DeltaSink {
            inner: None,
            managed_activity: None,
        }
    }

    pub fn emit(&self, event: DeltaEvent) {
        if let Some(f) = &self.inner {
            f(event);
        }
    }

    /// Attach the session actor's durable writer to an otherwise ephemeral stream sink.
    pub fn with_managed_activity(
        mut self,
        record: impl Fn(ManagedToolActivity) -> BoxFut<'static, Result<(), StoreError>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.managed_activity = Some(Arc::new(record));
        self
    }

    /// Returns only after the actor confirms the journal commit.
    pub async fn record_managed_activity(
        &self,
        activity: ManagedToolActivity,
    ) -> Result<(), StoreError> {
        let record = self
            .managed_activity
            .as_ref()
            .ok_or(StoreError::Unavailable)?;
        record(activity).await
    }
}

impl fmt::Debug for DeltaSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeltaSink")
            .field("discard", &self.inner.is_none())
            .finish()
    }
}

pub trait GenerationPort: Send + Sync + 'static {
    fn decide(
        &self,
        request: DecisionRequest,
        deltas: DeltaSink,
    ) -> BoxFut<'static, Result<DecisionReply, ProviderFailure>>;

    /// Reconcile an interrupted managed turn using read-only provider state.
    /// An empty result means the provider could not confirm any new status.
    fn recover_managed_tools(
        &self,
        _activities: Vec<ManagedToolActivity>,
    ) -> BoxFut<'static, Vec<ManagedToolActivity>> {
        Box::pin(async { Vec::new() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("storage unavailable")]
    Unavailable,
    #[error("storage recovering: {0}")]
    Recovering(String),
    /// e.g. expected_seq mismatch.
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("duplicate key: {0}")]
    DuplicateKey(String),
    #[error("not found")]
    NotFound,
    #[error("invalid: {0}")]
    Invalid(String),
    #[error("io: {0}")]
    Io(String),
}

pub trait KnowledgeSource: Send + Sync + 'static {
    /// Pins of every active item (no content), read in one durable read transaction.
    fn active_set(&self) -> BoxFut<'_, Result<ActiveSet, StoreError>>;
    /// Exact revisions named by the pins (one revision-uk lookup each), in the order given.
    /// NotFound if any is missing.
    fn pinned(&self, pins: &[KnowledgePin]) -> BoxFut<'_, Result<Vec<Revision>, StoreError>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSession {
    pub session_id: SessionId,
    pub agent_id: AgentId,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionRecord {
    pub session_id: SessionId,
    pub agent_id: AgentId,
    pub phase: Phase,
    pub last_seq: u64,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxAdmission {
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub idempotency_key: String,
    pub mode: MessageMode,
    pub text: String,
    pub received_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Admitted {
    pub message_id: MessageId,
    pub duplicate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingInbox {
    pub message_id: MessageId,
    pub mode: MessageMode,
    pub text: String,
    pub received_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StoredEvent {
    pub seq: u64,
    pub event_id: EventId,
    pub occurred_at_ms: i64,
    pub event: SessionEvent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    pub event_id: EventId,
    pub occurred_at_ms: i64,
    pub event: SessionEvent,
}

/// Upserted by `turn_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnRecord {
    pub turn_id: TurnId,
    pub session_id: SessionId,
    pub user_text: String,
    pub final_text: Option<String>,
    pub pins: Vec<String>,
    pub pins_digest: String,
    /// Copied from TurnStarted.
    pub knowledge_snapshot: u64,
    pub recall_pins: Vec<String>,
    pub recall_digest: String,
    pub outcome: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OutboxEntry {
    pub op_id: OpId,
    pub kind: String,
    pub payload_json: String,
    pub digest: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionBatch {
    pub session_id: SessionId,
    pub expected_seq: u64,
    pub phase: Phase,
    pub events: Vec<NewEvent>,
    pub consumed_inbox: Vec<MessageId>,
    pub turn: Option<TurnRecord>,
    pub grant: Option<ApprovalGrant>,
    pub outbox: Vec<OutboxEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitReceipt {
    pub commit_id: u64,
    pub last_seq: u64,
}

pub trait SessionStore: Send + Sync + 'static {
    /// Creates :Session and its first event (seq 1) in one transaction.
    fn create_session(
        &self,
        session: NewSession,
        first: NewEvent,
    ) -> BoxFut<'_, Result<SessionRecord, StoreError>>;
    /// Idempotent on (session_id, idempotency_key). A duplicate returns the original message_id.
    fn admit(&self, admission: InboxAdmission) -> BoxFut<'_, Result<Admitted, StoreError>>;
    /// Pending inbox entries ordered by admission order.
    fn pending_inbox(
        &self,
        session_id: SessionId,
        limit: u32,
    ) -> BoxFut<'_, Result<Vec<PendingInbox>, StoreError>>;
    /// One write transaction. Err(Conflict) when :Session.last_seq != expected_seq.
    fn commit(&self, batch: TransitionBatch) -> BoxFut<'_, Result<CommitReceipt, StoreError>>;
    fn session(
        &self,
        session_id: SessionId,
    ) -> BoxFut<'_, Result<Option<SessionRecord>, StoreError>>;
    fn events_after(
        &self,
        session_id: SessionId,
        after_seq: u64,
        limit: u32,
    ) -> BoxFut<'_, Result<Vec<StoredEvent>, StoreError>>;
    /// Sessions whose phase is not idle/cancelled, or that have pending inbox entries.
    fn open_sessions(&self) -> BoxFut<'_, Result<Vec<SessionRecord>, StoreError>>;
}
