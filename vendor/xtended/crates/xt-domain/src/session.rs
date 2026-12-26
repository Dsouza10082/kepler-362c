//! Session state folded from journal events (replay).

use std::collections::{BTreeMap, VecDeque};

use crate::approval::ApprovalGrant;
use crate::chat::Usage;
use crate::event::{Intent, ManagedToolActivity, MessageMode, Phase, SessionEvent, ToolResult};
use crate::ids::{AgentId, CallId, MessageId, RunId, SessionId, TurnId};
use crate::knowledge::KnowledgePin;
use crate::model::CapabilityMap;
use crate::plan::{Plan, PlanDraft, SimTool};
use crate::ports::Observation;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CallState {
    pub run_id: RunId,
    pub tool: SimTool,
    pub path: String,
    pub content: Option<String>,
    pub expected_preimage: Option<String>,
    pub contains: Option<String>,
    pub result: Option<ToolResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TurnState {
    pub turn_id: TurnId,
    pub message_id: MessageId,
    pub user_text: String,
    pub pins: Vec<KnowledgePin>,
    pub pins_digest: String,
    /// Copied from TurnStarted. Absent in states serialized before the fields existed.
    #[serde(default)]
    pub knowledge_snapshot: u64,
    #[serde(default)]
    pub recall_pins: Vec<String>,
    #[serde(default)]
    pub recall_digest: String,
    pub step: u32,
    pub intent: Option<Intent>,
    /// The decision or preimage run awaiting its result.
    pub pending_run: Option<RunId>,
    /// Set by PreimagesRequested, cleared by PlanProposed.
    pub pending_plan: Option<(PlanDraft, Intent)>,
    /// Latest gateway state per call for the active decision run.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub managed_tools: BTreeMap<CallId, ManagedToolActivity>,
    /// Steer texts admitted since the last DecisionRequested, not yet sent to the provider.
    pub steer: Vec<String>,
    /// Observations of the current decision step: read results, then the steer texts
    /// moved here by DecisionRequested. Cleared when the decision arrives.
    pub observations: Vec<Observation>,
    /// Sum of `provenance.usage` of the turn's decisions. Absent in states serialized before S2a.
    #[serde(default)]
    pub usage: Usage,
    /// (profile_key, capabilities) of the last decision provenance that carried them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_capabilities: Option<(String, CapabilityMap)>,
}

impl TurnState {
    /// Folds the provenance of a DecisionReceived/DecisionFailed of this turn.
    fn fold_provenance(&mut self, provenance: &crate::event::Provenance) {
        if let Some(usage) = &provenance.usage {
            self.usage.add(usage);
        }
        if let Some(model) = &provenance.model
            && let Some(capabilities) = &model.capabilities
        {
            self.last_capabilities = Some((model.profile_key.clone(), capabilities.clone()));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionState {
    pub session_id: SessionId,
    pub agent_id: AgentId,
    pub phase: Phase,
    pub last_seq: u64,
    pub turn: Option<TurnState>,
    pub plan: Option<Plan>,
    pub grant: Option<ApprovalGrant>,
    pub calls: BTreeMap<CallId, CallState>,
    /// Admitted, not yet turned.
    pub queued: VecDeque<(MessageId, MessageMode, String)>,
    pub recovering: Option<String>,
    pub finished_turns: u32,
    /// TurnId of the last TurnStarted, so a late duplicate LoadKnowledge result is refused.
    /// Absent in states serialized before the field existed.
    #[serde(default)]
    pub last_turn_id: Option<TurnId>,
}

impl SessionState {
    /// Phase Idle, last_seq 0.
    pub fn new(session_id: SessionId, agent_id: AgentId) -> Self {
        Self {
            session_id,
            agent_id,
            phase: Phase::Idle,
            last_seq: 0,
            turn: None,
            plan: None,
            grant: None,
            calls: BTreeMap::new(),
            queued: VecDeque::new(),
            recovering: None,
            finished_turns: 0,
            last_turn_id: None,
        }
    }

    /// Folds one event. Total: events that do not fit the state are ignored. Sets last_seq = seq.
    pub fn apply(&mut self, seq: u64, event: &SessionEvent) {
        self.last_seq = seq;
        match event {
            SessionEvent::SessionCreated {
                session_id,
                agent_id,
                ..
            } => {
                self.session_id = *session_id;
                self.agent_id = agent_id.clone();
            }
            SessionEvent::MessageAdmitted {
                message_id,
                mode,
                text,
            } => {
                self.queued.push_back((*message_id, *mode, text.clone()));
            }
            SessionEvent::TurnStarted {
                turn_id,
                message_id,
                user_text,
                pins,
                pins_digest,
                knowledge_snapshot,
                recall_pins,
                recall_digest,
            } => {
                self.queued.retain(|(id, _, _)| id != message_id);
                self.last_turn_id = Some(*turn_id);
                self.turn = Some(TurnState {
                    turn_id: *turn_id,
                    message_id: *message_id,
                    user_text: user_text.clone(),
                    pins: pins.clone(),
                    pins_digest: pins_digest.clone(),
                    knowledge_snapshot: *knowledge_snapshot,
                    recall_pins: recall_pins.clone(),
                    recall_digest: recall_digest.clone(),
                    step: 0,
                    intent: None,
                    pending_run: None,
                    pending_plan: None,
                    managed_tools: BTreeMap::new(),
                    steer: Vec::new(),
                    observations: Vec::new(),
                    usage: Usage::default(),
                    last_capabilities: None,
                });
            }
            SessionEvent::DecisionRequested {
                turn_id,
                step,
                run_id,
            } => {
                if let Some(turn) = self.turn_mut(*turn_id) {
                    turn.step = *step;
                    turn.pending_run = Some(*run_id);
                    turn.managed_tools.clear();
                    let steer = std::mem::take(&mut turn.steer);
                    turn.observations
                        .extend(steer.into_iter().map(|text| Observation::Steer { text }));
                }
            }
            SessionEvent::DecisionReceived {
                turn_id,
                run_id,
                intent,
                provenance,
                ..
            } => {
                if let Some(turn) = self.turn_mut(*turn_id)
                    && turn.pending_run == Some(*run_id)
                {
                    turn.pending_run = None;
                    turn.intent = Some(*intent);
                    turn.observations.clear();
                    turn.fold_provenance(provenance);
                }
            }
            SessionEvent::DecisionFailed {
                turn_id,
                run_id,
                provenance,
                ..
            } => {
                if let Some(turn) = self.turn_mut(*turn_id)
                    && turn.pending_run == Some(*run_id)
                {
                    turn.pending_run = None;
                    turn.observations.clear();
                    if let Some(provenance) = provenance {
                        turn.fold_provenance(provenance);
                    }
                }
            }
            SessionEvent::PreimagesRequested {
                run_id,
                draft,
                intent,
                ..
            } => {
                if let Some(turn) = self.turn.as_mut() {
                    turn.pending_run = Some(*run_id);
                    turn.pending_plan = Some((draft.clone(), *intent));
                }
            }
            SessionEvent::PlanProposed { plan, .. } => {
                if let Some(turn) = self.turn.as_mut() {
                    turn.pending_run = None;
                    turn.pending_plan = None;
                }
                self.plan = Some(plan.clone());
                self.grant = None;
                self.calls.clear();
            }
            SessionEvent::ApprovalRecorded { grant } => {
                self.grant = Some(grant.clone());
            }
            SessionEvent::ToolCallIntended {
                call_id,
                run_id,
                tool,
                path,
                content,
                expected_preimage,
                contains,
            } => {
                self.calls.insert(
                    *call_id,
                    CallState {
                        run_id: *run_id,
                        tool: *tool,
                        path: path.clone(),
                        content: content.clone(),
                        expected_preimage: expected_preimage.clone(),
                        contains: contains.clone(),
                        result: None,
                    },
                );
            }
            SessionEvent::ToolCallCompleted { call_id, result } => {
                if let Some(call) = self.calls.get_mut(call_id) {
                    call.result = Some(result.clone());
                    if call.tool == SimTool::Read
                        && let Some(turn) = self.turn.as_mut()
                    {
                        turn.observations.push(Observation::ToolResult {
                            call_id: *call_id,
                            tool: call.tool,
                            path: call.path.clone(),
                            result: result.clone(),
                        });
                    }
                }
            }
            SessionEvent::ManagedToolActivity { turn_id, activity } => {
                if let Some(turn) = self.turn_mut(*turn_id) {
                    turn.managed_tools.insert(activity.id, activity.clone());
                }
            }
            SessionEvent::SteerAdmitted { text, .. } => {
                if let Some(turn) = self.turn.as_mut() {
                    turn.steer.push(text.clone());
                }
            }
            SessionEvent::PhaseChanged { to, .. } => {
                self.phase = *to;
            }
            SessionEvent::TurnFinished { .. } => {
                self.turn = None;
                self.plan = None;
                self.grant = None;
                self.calls.clear();
                self.finished_turns = self.finished_turns.saturating_add(1);
            }
            SessionEvent::RecoveryEntered { reason } => {
                self.recovering = Some(reason.clone());
            }
            SessionEvent::RecoveryCleared => {
                self.recovering = None;
            }
            SessionEvent::AssistantText { .. }
            | SessionEvent::NeedsInputRaised { .. }
            | SessionEvent::CancelRequested { .. }
            | SessionEvent::IntentSuggested { .. }
            | SessionEvent::ModelFallback { .. } => {}
        }
    }

    pub fn replay(
        session_id: SessionId,
        agent_id: AgentId,
        events: &[(u64, SessionEvent)],
    ) -> Self {
        let mut state = Self::new(session_id, agent_id);
        for (seq, event) in events {
            state.apply(*seq, event);
        }
        state
    }

    /// Intended calls without a result, ordered by CallId.
    pub fn open_calls(&self) -> Vec<(CallId, CallState)> {
        self.calls
            .iter()
            .filter(|(_, call)| call.result.is_none())
            .map(|(id, call)| (*id, call.clone()))
            .collect()
    }

    fn turn_mut(&mut self, turn_id: TurnId) -> Option<&mut TurnState> {
        self.turn.as_mut().filter(|turn| turn.turn_id == turn_id)
    }
}
