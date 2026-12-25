//! Pure domain of the xtended agent: types, forbidden-name gate, reducer and ports.
//! No infrastructure dependencies (no tokio, no futures).
#![forbid(unsafe_code)]

pub mod ankd;
pub mod approval;
pub mod chat;
pub mod d1;
pub mod error;
pub mod event;
pub mod gate;
pub mod ids;
pub mod knowledge;
pub mod model;
pub mod plan;
pub mod ports;
pub mod reducer;
pub mod session;
pub mod uk;

pub use approval::{ApprovalGrant, ApprovalRequest, GrantOrigin};
pub use chat::{
    ChatMessage, ChatPort, ChatRole, FinishReason, GenerateEvent, GenerateRequest, GenerateStream,
    OutputContract, ProviderError, ToolSpec, Usage,
};
pub use d1::{D1Answer, D1Question, D1Reply, D1Request, DecisionsPort};
pub use error::DomainError;
pub use event::{
    CancelScope, Intent, MessageMode, Phase, Provenance, SessionEvent, ToolResult, TurnOutcome,
};
pub use gate::{ForbiddenNameGate, GateContext, GateViolation};
pub use ids::{
    AgentId, CallId, Clock, EventId, GrantId, IdSource, InstanceId, MessageId, OpId, PlanId, RunId,
    SessionId, SystemClock, SystemIds, TurnId,
};
pub use knowledge::{
    ActivePointer, ActiveSet, Kind, KnowledgePin, KnowledgeRef, KnowledgeStatus, Origin, RefRel,
    Reference, Revision, RevisionDraft, RevisionSummary, SealedRevision,
};
pub use model::{
    Adapter, Capability, CapabilityMap, CapabilityName, CapabilitySource, CapabilityValue,
    CredentialRef, EffectiveProfile, IntentSuggestion, ModelFallback, ModelMeta, ModelProfile,
    ModelProvenance, ModelRoute, Privacy, RouteMeta, Support, TaskClass, Tuning, TuningMeta,
};
pub use plan::{Plan, PlanDraft, PlanStep, SimTool, VerifyCheck};
pub use ports::{
    DeltaEvent, DeltaSink, FailureKind, PinnedItem, ProviderFailure, RecallSource, RecalledFragment,
};
pub use reducer::{Ctx, Effect, Input, Reject, Transition, reduce};
pub use session::{CallState, SessionState, TurnState};
