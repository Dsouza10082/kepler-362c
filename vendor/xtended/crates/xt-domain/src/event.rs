//! Durable journal events (one `:SessionEvent` each).

use std::collections::BTreeMap;

use crate::approval::ApprovalGrant;
use crate::chat::{FinishReason, Usage};
use crate::ids::{AgentId, CallId, MessageId, RunId, SessionId, TurnId};
use crate::knowledge::KnowledgePin;
use crate::model::{IntentSuggestion, ModelFallback, ModelProvenance};
use crate::plan::{Plan, PlanDraft, SimTool};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Idle,
    Inspecting,
    Planning,
    AwaitingApproval,
    Executing,
    Verifying,
    NeedsInput,
    Recovering,
    Cancelled,
}

impl Phase {
    pub const ALL: [Phase; 9] = [
        Phase::Idle,
        Phase::Inspecting,
        Phase::Planning,
        Phase::AwaitingApproval,
        Phase::Executing,
        Phase::Verifying,
        Phase::NeedsInput,
        Phase::Recovering,
        Phase::Cancelled,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Idle => "idle",
            Phase::Inspecting => "inspecting",
            Phase::Planning => "planning",
            Phase::AwaitingApproval => "awaiting_approval",
            Phase::Executing => "executing",
            Phase::Verifying => "verifying",
            Phase::NeedsInput => "needs_input",
            Phase::Recovering => "recovering",
            Phase::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Phase> {
        Phase::ALL.into_iter().find(|phase| phase.as_str() == s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnOutcome {
    Succeeded,
    Failed { reason: String },
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    Answer,
    Inspect,
    Propose,
    Apply,
    Clarify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageMode {
    Queue,
    Steer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelScope {
    Turn,
    Session,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolResult {
    /// `sha256: None` means absent. `preview` (<= 4 KiB) is produced by the runtime.
    Read {
        sha256: Option<String>,
        bytes: u64,
        preview: String,
    },
    Written {
        sha256: String,
    },
    Verified {
        ok: bool,
        detail: String,
    },
    PreimageChanged {
        expected: String,
        actual: String,
    },
    Failed {
        error: String,
    },
    Cancelled,
    TimedOut,
}

impl ToolResult {
    /// Failed, timed out or cancelled: the turn cannot go on.
    pub fn is_failure(&self) -> bool {
        matches!(
            self,
            ToolResult::Failed { .. } | ToolResult::Cancelled | ToolResult::TimedOut
        )
    }
}

/// What decided a step. The S2a fields default to `None` and are omitted when `None`, so S1
/// journals stay readable and the deterministic provider writes S1 payloads.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Provenance {
    /// "deterministic" | "router".
    pub provider: String,
    pub persona_sha256: Option<String>,
    pub system_prompt_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelProvenance>,
    /// Whole step: retries, repair, fallback, classifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<FinishReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<IntentSuggestion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<ModelFallback>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedToolApproval {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedToolStatus {
    WaitingApproval,
    AwaitingExecution,
    Running,
    Succeeded,
    Blocked,
    Failed,
    UnknownOutcome,
    Unconfirmed,
}

impl ManagedToolStatus {
    pub fn is_pending(self) -> bool {
        matches!(
            self,
            Self::WaitingApproval | Self::AwaitingExecution | Self::Running
        )
    }
}

/// Read-only correlation with the gateway. No approval credential is journaled.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ManagedToolReference {
    pub gateway_sha256: String,
    pub session_id: String,
    pub call_sha256: String,
}

/// One confirmed point in the gateway's lifecycle of a managed write.
/// The local ID joins updates without persisting the gateway's challenge.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ManagedToolActivity {
    pub id: CallId,
    pub tool_id: String,
    pub tool_name: String,
    pub provider: String,
    pub revision: u64,
    pub round: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<ManagedToolReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<ManagedToolApproval>,
    pub status: ManagedToolStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_preview: Option<String>,
}

impl Provenance {
    /// The S1 shape: every S2a field `None`.
    pub fn new(
        provider: &str,
        persona_sha256: Option<String>,
        system_prompt_sha256: Option<String>,
    ) -> Provenance {
        Provenance {
            provider: provider.to_owned(),
            persona_sha256,
            system_prompt_sha256,
            model: None,
            usage: None,
            finish_reason: None,
            suggestion: None,
            fallback: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    SessionCreated {
        session_id: SessionId,
        agent_id: AgentId,
        created_at_ms: i64,
    },
    MessageAdmitted {
        message_id: MessageId,
        mode: MessageMode,
        text: String,
    },
    TurnStarted {
        turn_id: TurnId,
        message_id: MessageId,
        user_text: String,
        pins: Vec<KnowledgePin>,
        pins_digest: String,
        /// `ActiveSet.snapshot` of the knowledge read for the turn; 0 when it could not be
        /// read (desenho 03b §4). Absent in older payloads.
        #[serde(default)]
        knowledge_snapshot: u64,
        /// What the turn recalled (desenho 03b §6); empty in S1. Absent in older payloads.
        #[serde(default)]
        recall_pins: Vec<String>,
        /// `recall_digest(&recall_pins)`.
        #[serde(default)]
        recall_digest: String,
    },
    DecisionRequested {
        turn_id: TurnId,
        step: u32,
        run_id: RunId,
    },
    DecisionReceived {
        turn_id: TurnId,
        step: u32,
        run_id: RunId,
        intent: Intent,
        provenance: Provenance,
    },
    DecisionFailed {
        turn_id: TurnId,
        step: u32,
        run_id: RunId,
        /// `ProviderFailure` Display: "<kind>: <reason>".
        error: String,
        /// Absent in S1 payloads.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provenance: Option<Provenance>,
    },
    PreimagesRequested {
        run_id: RunId,
        paths: Vec<String>,
        draft: PlanDraft,
        intent: Intent,
    },
    PlanProposed {
        plan: Plan,
        plan_hash: String,
        intent: Intent,
    },
    ApprovalRecorded {
        grant: ApprovalGrant,
    },
    ToolCallIntended {
        call_id: CallId,
        run_id: RunId,
        tool: SimTool,
        path: String,
        content: Option<String>,
        expected_preimage: Option<String>,
        contains: Option<String>,
    },
    ToolCallCompleted {
        call_id: CallId,
        result: ToolResult,
    },
    ManagedToolActivity {
        turn_id: TurnId,
        activity: ManagedToolActivity,
    },
    SteerAdmitted {
        message_id: MessageId,
        text: String,
    },
    AssistantText {
        turn_id: TurnId,
        text: String,
    },
    NeedsInputRaised {
        turn_id: TurnId,
        question: String,
    },
    PhaseChanged {
        from: Phase,
        to: Phase,
    },
    TurnFinished {
        turn_id: TurnId,
        outcome: TurnOutcome,
        /// Sum of the turn's decisions; None when none of them reported usage (always in S1).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<Usage>,
    },
    CancelRequested {
        scope: CancelScope,
        request_id: String,
    },
    RecoveryEntered {
        reason: String,
    },
    RecoveryCleared,
    /// The d1 classifier's suggestion for a step (spec §5.1). Never an approval.
    IntentSuggested {
        turn_id: TurnId,
        step: u32,
        /// Option → parts per million.
        distribution: BTreeMap<String, u32>,
        profile_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback_from: Option<String>,
    },
    /// The routed chat model failed and the local one took the step (spec §6.3).
    ModelFallback {
        turn_id: TurnId,
        step: u32,
        from: String,
        to: String,
        reason: String,
    },
}

impl SessionEvent {
    /// The serde tag value.
    pub fn type_name(&self) -> &'static str {
        match self {
            SessionEvent::SessionCreated { .. } => "session_created",
            SessionEvent::MessageAdmitted { .. } => "message_admitted",
            SessionEvent::TurnStarted { .. } => "turn_started",
            SessionEvent::DecisionRequested { .. } => "decision_requested",
            SessionEvent::DecisionReceived { .. } => "decision_received",
            SessionEvent::DecisionFailed { .. } => "decision_failed",
            SessionEvent::PreimagesRequested { .. } => "preimages_requested",
            SessionEvent::PlanProposed { .. } => "plan_proposed",
            SessionEvent::ApprovalRecorded { .. } => "approval_recorded",
            SessionEvent::ToolCallIntended { .. } => "tool_call_intended",
            SessionEvent::ToolCallCompleted { .. } => "tool_call_completed",
            SessionEvent::ManagedToolActivity { .. } => "managed_tool_activity",
            SessionEvent::SteerAdmitted { .. } => "steer_admitted",
            SessionEvent::AssistantText { .. } => "assistant_text",
            SessionEvent::NeedsInputRaised { .. } => "needs_input_raised",
            SessionEvent::PhaseChanged { .. } => "phase_changed",
            SessionEvent::TurnFinished { .. } => "turn_finished",
            SessionEvent::CancelRequested { .. } => "cancel_requested",
            SessionEvent::RecoveryEntered { .. } => "recovery_entered",
            SessionEvent::RecoveryCleared => "recovery_cleared",
            SessionEvent::IntentSuggested { .. } => "intent_suggested",
            SessionEvent::ModelFallback { .. } => "model_fallback",
        }
    }
}
