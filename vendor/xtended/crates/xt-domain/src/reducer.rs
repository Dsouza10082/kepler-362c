//! The pure reducer of the S1 loop (index §4.9).

use std::collections::BTreeMap;

use crate::approval::{ApprovalGrant, ApprovalRequest, GrantOrigin};
use crate::event::{
    CancelScope, Intent, ManagedToolActivity, ManagedToolStatus, MessageMode, Phase, Provenance,
    SessionEvent, ToolResult, TurnOutcome,
};
use crate::ids::{CallId, GrantId, IdSource, MessageId, PlanId, RunId, TurnId};
use crate::knowledge::{ActiveSet, KnowledgeStatus, recall_digest};
use crate::plan::{ABSENT, Plan, SimTool};
use crate::ports::{Decision, DecisionReply, DecisionRequest, FailureKind, ProviderFailure};
use crate::session::{SessionState, TurnState};

/// `TurnOutcome::Failed` reasons emitted by the reducer.
pub mod reasons {
    pub const NO_ACTIVE_PERSONA: &str = "no_active_persona";
    pub const KNOWLEDGE_UNAVAILABLE: &str = "knowledge_unavailable";
    /// A required knowledge item is blocked by a key conflict (desenho 03b §5).
    pub const KNOWLEDGE_CONFLICT: &str = "storage_key_conflict";
    pub const DECISION_FAILED: &str = "decision_failed";
    pub const MANAGED_TURN_INTERRUPTED: &str = "managed_turn_interrupted";
    pub const TOOL_FAILED: &str = "tool_failed";
    pub const UNEXPECTED_TOOL_RESULT: &str = "unexpected_tool_result";
    pub const GRANT_INVALID: &str = "grant_invalid";
    pub const VERIFICATION_FAILED: &str = "verification_failed";
    // S2a (spec §6.1); the decider sets them in ProviderFailure.reason and ModelFallback.reason.
    pub const PROVIDER_INVALID_REQUEST: &str = "provider_invalid_request";
    pub const PROVIDER_UNAUTHORIZED: &str = "provider_unauthorized";
    pub const MODEL_NOT_AVAILABLE: &str = "model_not_available";
    pub const CONTEXT_TOO_LONG: &str = "context_too_long";
    pub const PROVIDER_BUSY: &str = "provider_busy";
    pub const PROVIDER_ERROR: &str = "provider_error";
    pub const PROVIDER_UNAVAILABLE: &str = "provider_unavailable";
    pub const INVALID_DECISION: &str = "invalid_decision";
    pub const DECISION_TIMEOUT: &str = "decision_timeout";
    /// Only in ModelFallback.reason (never a turn outcome).
    pub const CREDENTIAL_MISSING: &str = "credential_missing";
    pub const ROUTE_INVALID: &str = "route_invalid";
}

/// Question of the NeedsConfiguration path (spec §6.2).
pub const TACINFERENCE_TOKEN_QUESTION: &str = "configure o token do tacInference";

/// `policy_versions` of every S1 grant.
pub const S1_POLICY: (&str, &str) = ("policy", "s1");

// The S2a provenance (model, capabilities, suggestion) makes DecisionCompleted much larger than
// the other inputs. One input is in flight per session, so boxing it would buy nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    InboxMessage {
        message_id: MessageId,
        mode: MessageMode,
        text: String,
    },
    KnowledgeLoaded {
        turn_id: TurnId,
        knowledge: ActiveSet,
    },
    KnowledgeFailed {
        turn_id: TurnId,
        error: String,
    },
    DecisionCompleted {
        run_id: RunId,
        result: Result<DecisionReply, ProviderFailure>,
    },
    ManagedToolActivity {
        turn_id: TurnId,
        run_id: RunId,
        activity: ManagedToolActivity,
    },
    ManagedToolRecoveryCompleted {
        run_id: RunId,
        activities: Vec<ManagedToolActivity>,
    },
    PreimagesCaptured {
        run_id: RunId,
        preimages: BTreeMap<String, String>,
    },
    ToolCompleted {
        call_id: CallId,
        result: ToolResult,
    },
    Approve(ApprovalRequest),
    Cancel {
        scope: CancelScope,
        request_id: String,
    },
    Recover,
}

pub struct Ctx<'a> {
    pub now_ms: i64,
    pub ids: &'a dyn IdSource,
    pub tool_deadline_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    LoadKnowledge {
        turn_id: TurnId,
    },
    RequestDecision {
        run_id: RunId,
        request: DecisionRequest,
    },
    RecoverManagedTools {
        run_id: RunId,
        turn_id: TurnId,
        activities: Vec<ManagedToolActivity>,
    },
    CapturePreimages {
        run_id: RunId,
        paths: Vec<String>,
    },
    ExecuteTool {
        call_id: CallId,
        run_id: RunId,
        tool: SimTool,
        path: String,
        content: Option<String>,
        expected_preimage: Option<String>,
        contains: Option<String>,
        deadline_ms: u64,
    },
    CancelRun {
        run_id: RunId,
    },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Transition {
    pub events: Vec<SessionEvent>,
    pub effects: Vec<Effect>,
    pub consumed_inbox: Vec<MessageId>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Reject {
    #[error("wrong phase: {0:?}")]
    WrongPhase(Phase),
    #[error("stale plan revision: expected {expected}, got {got}")]
    StalePlanRevision { expected: u32, got: u32 },
    #[error("plan hash mismatch")]
    PlanHashMismatch,
    #[error("unknown run")]
    UnknownRun,
    #[error("unknown call")]
    UnknownCall,
    #[error("no plan to approve")]
    NoPlan,
    #[error("session cancelled")]
    SessionCancelled,
    #[error("no active persona")]
    NoActivePersona,
    #[error("duplicate turn id")]
    DuplicateTurn,
    #[error("duplicate message id")]
    DuplicateMessage,
}

/// Pure. Never reads the clock or generates ids except through `ctx`.
/// Every phase change is emitted as an explicit PhaseChanged event; `SessionState::apply` changes `phase` only on it.
pub fn reduce(state: &SessionState, input: Input, ctx: &Ctx<'_>) -> Result<Transition, Reject> {
    reduce_inner(state, input, ctx).map(|(transition, _)| transition)
}

fn reduce_inner(
    state: &SessionState,
    input: Input,
    ctx: &Ctx<'_>,
) -> Result<(Transition, SessionState), Reject> {
    if state.phase == Phase::Cancelled {
        return Err(Reject::SessionCancelled);
    }
    let mut b = Builder {
        s: state.clone(),
        ctx,
        out: Transition::default(),
    };
    match input {
        Input::InboxMessage {
            message_id,
            mode,
            text,
        } => b.inbox_message(message_id, mode, text)?,
        Input::KnowledgeLoaded { turn_id, knowledge } => b.knowledge_loaded(turn_id, &knowledge)?,
        Input::KnowledgeFailed { turn_id, .. } => b.knowledge_failed(turn_id)?,
        Input::DecisionCompleted { run_id, result } => b.decision_completed(run_id, result)?,
        Input::ManagedToolActivity {
            turn_id,
            run_id,
            activity,
        } => {
            if !b.s.turn.as_ref().is_some_and(|turn| {
                turn.turn_id == turn_id
                    && turn.pending_run == Some(run_id)
                    && turn.pending_plan.is_none()
            }) {
                return Err(Reject::UnknownRun);
            }
            b.emit(SessionEvent::ManagedToolActivity { turn_id, activity });
        }
        Input::ManagedToolRecoveryCompleted { run_id, activities } => {
            b.managed_tool_recovery_completed(run_id, activities)?;
        }
        Input::PreimagesCaptured { run_id, preimages } => {
            b.preimages_captured(run_id, &preimages)?
        }
        Input::ToolCompleted { call_id, result } => b.tool_completed(call_id, result)?,
        Input::Approve(request) => b.approve(request)?,
        Input::Cancel { scope, request_id } => b.cancel(scope, request_id)?,
        Input::Recover => b.recover(),
    }
    Ok((b.out, b.s))
}

/// Builds a transition over a working copy of the state: every emitted event is applied
/// immediately, so later decisions in the same transition see exactly what replay will see.
struct Builder<'a, 'c> {
    s: SessionState,
    ctx: &'a Ctx<'c>,
    out: Transition,
}

impl Builder<'_, '_> {
    fn emit(&mut self, event: SessionEvent) {
        let seq = self.s.last_seq.saturating_add(1);
        self.s.apply(seq, &event);
        self.out.events.push(event);
    }

    fn effect(&mut self, effect: Effect) {
        self.out.effects.push(effect);
    }

    fn set_phase(&mut self, to: Phase) {
        let from = self.s.phase;
        if from != to {
            self.emit(SessionEvent::PhaseChanged { from, to });
        }
    }

    fn wrong_phase(&self) -> Reject {
        Reject::WrongPhase(self.s.phase)
    }

    fn can_start_turn(&self) -> bool {
        self.s.turn.is_none()
            && matches!(self.s.phase, Phase::Idle | Phase::NeedsInput)
            && !self.s.queued.is_empty()
    }

    /// A LoadKnowledge result for the turn that already started is a duplicate delivery.
    fn check_new_turn(&self, turn_id: TurnId) -> Result<(), Reject> {
        if self.s.last_turn_id == Some(turn_id) {
            Err(Reject::DuplicateTurn)
        } else {
            Ok(())
        }
    }

    fn load_knowledge(&mut self) {
        let turn_id = TurnId::generate(self.ctx.ids);
        self.effect(Effect::LoadKnowledge { turn_id });
    }

    fn inbox_message(
        &mut self,
        message_id: MessageId,
        mode: MessageMode,
        text: String,
    ) -> Result<(), Reject> {
        // Checked before anything else: a TurnStarted retains by message_id and would drop both copies.
        let active = self.s.turn.as_ref().map(|t| t.message_id);
        if active == Some(message_id) || self.s.queued.iter().any(|(id, _, _)| *id == message_id) {
            return Err(Reject::DuplicateMessage);
        }
        if self.s.turn.is_some() {
            return match mode {
                MessageMode::Steer => {
                    self.emit(SessionEvent::SteerAdmitted { message_id, text });
                    self.out.consumed_inbox.push(message_id);
                    Ok(())
                }
                MessageMode::Queue => Err(self.wrong_phase()),
            };
        }
        if !matches!(self.s.phase, Phase::Idle | Phase::NeedsInput) {
            return Err(self.wrong_phase());
        }
        // A non-empty queue without a turn means a LoadKnowledge is already outstanding.
        let load_outstanding = !self.s.queued.is_empty();
        self.emit(SessionEvent::MessageAdmitted {
            message_id,
            mode,
            text,
        });
        self.out.consumed_inbox.push(message_id);
        if !load_outstanding {
            self.load_knowledge();
        }
        Ok(())
    }

    /// Starts a turn with the first queued message. Returns false when no turn can start.
    fn start_turn(&mut self, turn_id: TurnId, set: &ActiveSet) -> bool {
        let Some((message_id, _, user_text)) = self.s.queued.front().cloned() else {
            return false;
        };
        self.emit(SessionEvent::TurnStarted {
            turn_id,
            message_id,
            user_text,
            pins: set.pins.clone(),
            pins_digest: set.pins_digest(),
            knowledge_snapshot: set.snapshot,
            // S1 recalls nothing; S5 fills these (desenho 03b §6).
            recall_pins: Vec::new(),
            recall_digest: recall_digest(&[]),
        });
        true
    }

    fn knowledge_loaded(&mut self, turn_id: TurnId, knowledge: &ActiveSet) -> Result<(), Reject> {
        self.check_new_turn(turn_id)?;
        if !self.can_start_turn() || !self.start_turn(turn_id, knowledge) {
            return Err(self.wrong_phase());
        }
        let reason = match knowledge.status() {
            KnowledgeStatus::Ready => None,
            KnowledgeStatus::NoPersona => Some(reasons::NO_ACTIVE_PERSONA),
            KnowledgeStatus::Degraded => Some(reasons::KNOWLEDGE_CONFLICT),
        };
        if let Some(reason) = reason {
            self.end_turn(failed(reason), None, Phase::Idle);
            return Ok(());
        }
        self.set_phase(Phase::Inspecting);
        self.request_decision(0);
        Ok(())
    }

    fn knowledge_failed(&mut self, turn_id: TurnId) -> Result<(), Reject> {
        self.check_new_turn(turn_id)?;
        if !self.can_start_turn() || !self.start_turn(turn_id, &ActiveSet::default()) {
            return Err(self.wrong_phase());
        }
        self.end_turn(failed(reasons::KNOWLEDGE_UNAVAILABLE), None, Phase::Idle);
        Ok(())
    }

    fn decision_request(&self) -> Option<DecisionRequest> {
        let turn = self.s.turn.as_ref()?;
        Some(DecisionRequest {
            session_id: self.s.session_id,
            turn_id: turn.turn_id,
            step: turn.step,
            phase: self.s.phase,
            user_text: turn.user_text.clone(),
            instructions: Vec::new(),
            observations: turn.observations.clone(),
            plan: self.s.plan.clone(),
            recalled: Vec::new(),
            // The DecisionEngine fills them from the turn's pins (plan 05).
            models: Vec::new(),
            routes: Vec::new(),
        })
    }

    fn request_decision(&mut self, step: u32) {
        let Some(turn_id) = self.s.turn.as_ref().map(|t| t.turn_id) else {
            return;
        };
        let run_id = RunId::generate(self.ctx.ids);
        self.emit(SessionEvent::DecisionRequested {
            turn_id,
            step,
            run_id,
        });
        if let Some(request) = self.decision_request() {
            self.effect(Effect::RequestDecision { run_id, request });
        }
    }

    /// Run ids that must be cancelled when the turn ends: the pending run, then open calls.
    fn active_runs(&self) -> Vec<RunId> {
        let mut runs: Vec<RunId> = Vec::new();
        if let Some(run) = self.s.turn.as_ref().and_then(|t| t.pending_run) {
            runs.push(run);
        }
        for (_, call) in self.s.open_calls() {
            if !runs.contains(&call.run_id) {
                runs.push(call.run_id);
            }
        }
        runs
    }

    /// "Fim do turno": AssistantText (if any), TurnFinished, PhaseChanged, CancelRun of active runs,
    /// and LoadKnowledge when more messages are queued and the session stays usable.
    fn end_turn(&mut self, outcome: TurnOutcome, text: Option<String>, to: Phase) {
        let Some(turn_id) = self.s.turn.as_ref().map(|t| t.turn_id) else {
            return;
        };
        let runs = self.active_runs();
        // None when no decision of the turn reported usage: S1 payloads stay identical.
        let usage = self
            .s
            .turn
            .as_ref()
            .map(|t| t.usage)
            .filter(|usage| !usage.is_zero());
        if let Some(text) = text {
            self.emit(SessionEvent::AssistantText { turn_id, text });
        }
        self.emit(SessionEvent::TurnFinished {
            turn_id,
            outcome,
            usage,
        });
        self.set_phase(to);
        for run_id in runs {
            self.effect(Effect::CancelRun { run_id });
        }
        if to != Phase::Cancelled && !self.s.queued.is_empty() {
            self.load_knowledge();
        }
    }

    fn decision_completed(
        &mut self,
        run_id: RunId,
        result: Result<DecisionReply, ProviderFailure>,
    ) -> Result<(), Reject> {
        let Some(turn) = self.s.turn.as_ref() else {
            return Err(Reject::UnknownRun);
        };
        if turn.pending_run != Some(run_id) || turn.pending_plan.is_some() {
            return Err(Reject::UnknownRun);
        }
        if turn
            .managed_tools
            .values()
            .any(|activity| activity.status.is_pending())
        {
            // A stream can also be interrupted while this daemon is still running.
            self.effect(managed_tool_recovery(turn, run_id));
            return Ok(());
        }
        let (turn_id, step) = (turn.turn_id, turn.step);
        let provenance = match &result {
            Ok(reply) => Some(&reply.provenance),
            Err(failure) => failure.provenance.as_ref(),
        };
        if let Some(provenance) = provenance {
            self.suggestion_and_fallback(turn_id, step, provenance);
        }
        let mut reply = match result {
            Ok(reply) => reply,
            Err(failure) => {
                self.decision_failed(turn_id, step, run_id, failure);
                return Ok(());
            }
        };
        reply.provenance = self.compact(reply.provenance);
        let intent = match &reply.decision {
            Decision::Answer { .. } => Intent::Answer,
            Decision::Inspect { .. } => Intent::Inspect,
            Decision::Propose { intent, .. } => *intent,
            Decision::Clarify { .. } => Intent::Clarify,
        };
        self.emit(SessionEvent::DecisionReceived {
            turn_id,
            step,
            run_id,
            intent,
            provenance: reply.provenance,
        });
        match reply.decision {
            Decision::Answer { text } => {
                self.end_turn(TurnOutcome::Succeeded, Some(text), Phase::Idle)
            }
            Decision::Inspect { paths } => {
                for path in paths {
                    self.intend_call(SimTool::Read, path, None, None, None);
                }
                if !self.has_open(SimTool::Read) {
                    self.request_decision(step.saturating_add(1));
                }
            }
            Decision::Propose { intent, plan, .. } => {
                let run_id = RunId::generate(self.ctx.ids);
                let paths = plan.write_paths();
                self.emit(SessionEvent::PreimagesRequested {
                    run_id,
                    paths: paths.clone(),
                    draft: plan,
                    intent,
                });
                self.set_phase(Phase::Planning);
                self.effect(Effect::CapturePreimages { run_id, paths });
            }
            Decision::Clarify { question } => {
                self.emit(SessionEvent::NeedsInputRaised { turn_id, question });
                self.end_turn(TurnOutcome::Succeeded, None, Phase::NeedsInput);
            }
        }
        Ok(())
    }

    /// IntentSuggested and ModelFallback of a step, before its decision event (index §4.1.6).
    fn suggestion_and_fallback(&mut self, turn_id: TurnId, step: u32, provenance: &Provenance) {
        if let Some(suggestion) = &provenance.suggestion {
            self.emit(SessionEvent::IntentSuggested {
                turn_id,
                step,
                distribution: suggestion.distribution.clone(),
                profile_key: suggestion.profile_key.clone(),
                fallback_from: suggestion.fallback_from.clone(),
            });
        }
        if let Some(fallback) = &provenance.fallback {
            self.emit(SessionEvent::ModelFallback {
                turn_id,
                step,
                from: fallback.from.clone(),
                to: fallback.to.clone(),
                reason: fallback.reason.clone(),
            });
        }
    }

    /// Drops `model.capabilities` when they repeat the last ones of the turn for the same key.
    fn compact(&self, mut provenance: Provenance) -> Provenance {
        let last = self
            .s
            .turn
            .as_ref()
            .and_then(|t| t.last_capabilities.as_ref());
        if let (Some(model), Some((last_key, last_caps))) = (provenance.model.as_mut(), last)
            && model.profile_key == *last_key
            && model.capabilities.as_ref() == Some(last_caps)
        {
            model.capabilities = None;
        }
        provenance
    }

    /// DecisionFailed, then the end of the turn (spec §6.2): NeedsConfiguration asks for the
    /// tacInference token like a Clarify; every other kind fails the turn with the failure's reason.
    fn decision_failed(
        &mut self,
        turn_id: TurnId,
        step: u32,
        run_id: RunId,
        failure: ProviderFailure,
    ) {
        let error = failure.to_string();
        let provenance = failure.provenance.map(|p| self.compact(p));
        self.emit(SessionEvent::DecisionFailed {
            turn_id,
            step,
            run_id,
            error,
            reason: failure.reason.clone(),
            provenance,
        });
        if failure.kind == FailureKind::NeedsConfiguration {
            self.emit(SessionEvent::NeedsInputRaised {
                turn_id,
                question: TACINFERENCE_TOKEN_QUESTION.to_owned(),
            });
            self.end_turn(TurnOutcome::Succeeded, None, Phase::NeedsInput);
            return;
        }
        let reason = if failure.reason.is_empty() {
            reasons::DECISION_FAILED
        } else {
            failure.reason.as_str()
        };
        self.end_turn(failed(reason), None, Phase::Idle);
    }

    fn intend_call(
        &mut self,
        tool: SimTool,
        path: String,
        content: Option<String>,
        expected_preimage: Option<String>,
        contains: Option<String>,
    ) {
        let call_id = CallId::generate(self.ctx.ids);
        let run_id = RunId::generate(self.ctx.ids);
        self.emit(SessionEvent::ToolCallIntended {
            call_id,
            run_id,
            tool,
            path: path.clone(),
            content: content.clone(),
            expected_preimage: expected_preimage.clone(),
            contains: contains.clone(),
        });
        self.effect(Effect::ExecuteTool {
            call_id,
            run_id,
            tool,
            path,
            content,
            expected_preimage,
            contains,
            deadline_ms: self.ctx.tool_deadline_ms,
        });
    }

    fn has_open(&self, tool: SimTool) -> bool {
        self.s
            .calls
            .values()
            .any(|call| call.tool == tool && call.result.is_none())
    }

    fn preimages_captured(
        &mut self,
        run_id: RunId,
        captured: &BTreeMap<String, String>,
    ) -> Result<(), Reject> {
        if self.s.phase != Phase::Planning {
            return Err(self.wrong_phase());
        }
        let Some(turn) = self.s.turn.as_ref() else {
            return Err(Reject::UnknownRun);
        };
        let (Some((draft, intent)), true) =
            (turn.pending_plan.clone(), turn.pending_run == Some(run_id))
        else {
            return Err(Reject::UnknownRun);
        };
        let turn_id = turn.turn_id;
        let (plan_id, revision) = match &self.s.plan {
            Some(previous) => (previous.plan_id, previous.revision.saturating_add(1)),
            None => (PlanId::generate(self.ctx.ids), 1),
        };
        let preimages = draft
            .write_paths()
            .into_iter()
            .map(|path| {
                let digest = captured
                    .get(&path)
                    .cloned()
                    .unwrap_or_else(|| ABSENT.to_owned());
                (path, digest)
            })
            .collect();
        let plan = Plan {
            plan_id,
            revision,
            steps: draft.steps,
            checks: draft.checks,
            preimages,
        };
        let plan_hash = plan.plan_hash();
        let summary = plan_summary(&plan, &plan_hash);
        self.emit(SessionEvent::PlanProposed {
            plan,
            plan_hash,
            intent,
        });
        self.emit(SessionEvent::AssistantText {
            turn_id,
            text: summary,
        });
        self.set_phase(Phase::AwaitingApproval);
        Ok(())
    }

    fn approve(&mut self, request: ApprovalRequest) -> Result<(), Reject> {
        if self.s.phase != Phase::AwaitingApproval {
            return Err(if self.s.plan.is_none() {
                Reject::NoPlan
            } else {
                self.wrong_phase()
            });
        }
        let Some(plan) = self.s.plan.clone() else {
            return Err(Reject::NoPlan);
        };
        if self.s.turn.is_none() {
            return Err(self.wrong_phase());
        }
        if request.plan_revision != plan.revision {
            return Err(Reject::StalePlanRevision {
                expected: plan.revision,
                got: request.plan_revision,
            });
        }
        let plan_hash = plan.plan_hash();
        if request
            .plan_hash
            .as_ref()
            .is_some_and(|given| *given != plan_hash)
        {
            return Err(Reject::PlanHashMismatch);
        }
        let grant = ApprovalGrant {
            grant_id: GrantId::generate(self.ctx.ids),
            principal_id: request.principal_id,
            session_id: self.s.session_id,
            plan_id: plan.plan_id,
            plan_revision: plan.revision,
            plan_hash,
            actions: vec![SimTool::Write.as_str().to_owned()],
            resources: plan.write_paths(),
            policy_versions: BTreeMap::from([(S1_POLICY.0.to_owned(), S1_POLICY.1.to_owned())]),
            preimage_digests: plan.preimages.clone(),
            expires_at_ms: request.expires_at_ms,
            origin: GrantOrigin::ApiApproval {
                request_id: request.request_id,
            },
            granted_at_ms: self.ctx.now_ms,
        };
        self.emit(SessionEvent::ApprovalRecorded { grant });
        self.set_phase(Phase::Executing);
        self.advance_execution();
        Ok(())
    }

    /// Intends the next write step (after revalidating the grant), or starts verification,
    /// or finishes the turn when there is nothing left.
    fn advance_execution(&mut self) {
        let Some(plan) = self.s.plan.clone() else {
            return;
        };
        let done = self
            .s
            .calls
            .values()
            .filter(|call| call.tool == SimTool::Write)
            .count();
        if let Some(step) = plan.steps.get(done) {
            let plan_hash = plan.plan_hash();
            let permitted = self.s.grant.as_ref().is_some_and(|grant| {
                grant.permits(
                    &plan_hash,
                    SimTool::Write.as_str(),
                    &step.path,
                    self.ctx.now_ms,
                )
            });
            if !permitted {
                self.end_turn(failed(reasons::GRANT_INVALID), None, Phase::Idle);
                return;
            }
            let expected = plan.expected_preimage(done);
            self.intend_call(
                SimTool::Write,
                step.path.clone(),
                Some(step.content.clone()),
                expected,
                None,
            );
            return;
        }
        if plan.checks.is_empty() {
            let text = format!(
                "plan revision {} applied: {} step(s)",
                plan.revision,
                plan.steps.len()
            );
            self.end_turn(TurnOutcome::Succeeded, Some(text), Phase::Idle);
            return;
        }
        self.set_phase(Phase::Verifying);
        for check in plan.checks {
            self.intend_call(
                SimTool::Verify,
                check.path,
                None,
                None,
                Some(check.contains),
            );
        }
    }

    fn tool_completed(&mut self, call_id: CallId, result: ToolResult) -> Result<(), Reject> {
        let call = match self.s.calls.get(&call_id) {
            Some(call) if call.result.is_none() && self.s.turn.is_some() => call.clone(),
            _ => return Err(Reject::UnknownCall),
        };
        let expected_phase = match call.tool {
            SimTool::Read => Phase::Inspecting,
            SimTool::Write => Phase::Executing,
            SimTool::Verify => Phase::Verifying,
        };
        if self.s.phase != expected_phase {
            return Err(self.wrong_phase());
        }
        self.emit(SessionEvent::ToolCallCompleted {
            call_id,
            result: result.clone(),
        });
        if result.is_failure() {
            self.end_turn(failed(reasons::TOOL_FAILED), None, Phase::Idle);
            return Ok(());
        }
        match (call.tool, result) {
            (SimTool::Read, ToolResult::Read { .. }) => {
                if !self.has_open(SimTool::Read) {
                    let step = self.s.turn.as_ref().map_or(0, |t| t.step);
                    self.request_decision(step.saturating_add(1));
                }
            }
            (SimTool::Write, ToolResult::Written { .. }) => self.advance_execution(),
            (SimTool::Write, ToolResult::PreimageChanged { expected, actual }) => {
                self.replan(&call.path, &expected, &actual);
            }
            (SimTool::Verify, ToolResult::Verified { .. }) => {
                if !self.has_open(SimTool::Verify) {
                    self.finish_verification();
                }
            }
            _ => self.end_turn(failed(reasons::UNEXPECTED_TOOL_RESULT), None, Phase::Idle),
        }
        Ok(())
    }

    fn replan(&mut self, path: &str, expected: &str, actual: &str) {
        let (Some(plan), Some(turn)) = (self.s.plan.clone(), self.s.turn.as_ref()) else {
            return;
        };
        let turn_id = turn.turn_id;
        let intent = turn.intent.unwrap_or(Intent::Propose);
        let text = format!(
            "preimage of {path} changed (expected {expected}, found {actual}); a new plan revision needs approval"
        );
        self.emit(SessionEvent::AssistantText { turn_id, text });
        self.set_phase(Phase::Planning);
        let run_id = RunId::generate(self.ctx.ids);
        let draft = plan.draft();
        let paths = draft.write_paths();
        self.emit(SessionEvent::PreimagesRequested {
            run_id,
            paths: paths.clone(),
            draft,
            intent,
        });
        self.effect(Effect::CapturePreimages { run_id, paths });
    }

    fn finish_verification(&mut self) {
        let mut failures: Vec<String> = Vec::new();
        let mut total = 0usize;
        for call in self
            .s
            .calls
            .values()
            .filter(|call| call.tool == SimTool::Verify)
        {
            total += 1;
            match &call.result {
                Some(ToolResult::Verified { ok: true, .. }) => {}
                Some(ToolResult::Verified { ok: false, detail }) => {
                    failures.push(format!("{}: {detail}", call.path))
                }
                _ => failures.push(call.path.clone()),
            }
        }
        if failures.is_empty() {
            let text = format!("verification passed: {total} check(s)");
            self.end_turn(TurnOutcome::Succeeded, Some(text), Phase::Idle);
        } else {
            let text = format!("verification failed: {}", failures.join("; "));
            self.end_turn(
                failed(reasons::VERIFICATION_FAILED),
                Some(text),
                Phase::Idle,
            );
        }
    }

    fn cancel(&mut self, scope: CancelScope, request_id: String) -> Result<(), Reject> {
        match scope {
            CancelScope::Turn => {
                if self.s.turn.is_none() {
                    return Err(self.wrong_phase());
                }
                self.emit(SessionEvent::CancelRequested { scope, request_id });
                self.end_turn(TurnOutcome::Cancelled, None, Phase::Idle);
            }
            CancelScope::Session => {
                self.emit(SessionEvent::CancelRequested { scope, request_id });
                if self.s.turn.is_some() {
                    self.end_turn(TurnOutcome::Cancelled, None, Phase::Cancelled);
                } else {
                    self.set_phase(Phase::Cancelled);
                }
            }
        }
        Ok(())
    }

    fn managed_tool_recovery_completed(
        &mut self,
        run_id: RunId,
        recovered: Vec<ManagedToolActivity>,
    ) -> Result<(), Reject> {
        let turn = self
            .s
            .turn
            .as_ref()
            .filter(|turn| {
                turn.pending_run == Some(run_id)
                    && turn.pending_plan.is_none()
                    && !turn.managed_tools.is_empty()
            })
            .ok_or(Reject::UnknownRun)?;
        let turn_id = turn.turn_id;
        let recovered: BTreeMap<_, _> = recovered
            .into_iter()
            .map(|activity| (activity.id, activity))
            .collect();
        let updates: Vec<_> = turn
            .managed_tools
            .values()
            .filter(|prior| prior.status.is_pending())
            .cloned()
            .map(|mut prior| {
                if let Some(found) = recovered.get(&prior.id)
                    && (prior.decision.is_none() || prior.decision == found.decision)
                {
                    prior.decision = found.decision;
                    prior.status = found.status;
                    prior.error_code = found.error_code.clone();
                    prior.result_preview = found.result_preview.clone();
                }
                if prior.status.is_pending() || prior.status == ManagedToolStatus::UnknownOutcome {
                    prior.status = ManagedToolStatus::Unconfirmed;
                }
                prior
            })
            .collect();
        for activity in updates {
            self.emit(SessionEvent::ManagedToolActivity { turn_id, activity });
        }
        self.end_turn(
            failed(reasons::MANAGED_TURN_INTERRUPTED),
            Some(
                "O turno foi interrompido. Confira o desfecho da ferramenta no histórico."
                    .to_owned(),
            ),
            Phase::Idle,
        );
        Ok(())
    }

    /// Re-dispatches pending work after replay. Emits no events.
    fn recover(&mut self) {
        if self.can_start_turn() {
            self.load_knowledge();
        }
        let pending = self
            .s
            .turn
            .as_ref()
            .map(|t| (t.pending_run, t.pending_plan.clone()));
        match pending {
            Some((Some(run_id), Some((draft, _)))) => {
                self.effect(Effect::CapturePreimages {
                    run_id,
                    paths: draft.write_paths(),
                });
            }
            Some((Some(run_id), None)) => {
                if let Some(turn) = self.s.turn.as_ref()
                    && !turn.managed_tools.is_empty()
                {
                    // A replay of this decision would ask the model to propose the write again.
                    self.effect(managed_tool_recovery(turn, run_id));
                } else if let Some(request) = self.decision_request() {
                    self.effect(Effect::RequestDecision { run_id, request });
                }
            }
            _ => {}
        }
        if self.s.turn.is_some() {
            for (call_id, call) in self.s.open_calls() {
                self.effect(Effect::ExecuteTool {
                    call_id,
                    run_id: call.run_id,
                    tool: call.tool,
                    path: call.path,
                    content: call.content,
                    expected_preimage: call.expected_preimage,
                    contains: call.contains,
                    deadline_ms: self.ctx.tool_deadline_ms,
                });
            }
        }
    }
}

fn managed_tool_recovery(turn: &TurnState, run_id: RunId) -> Effect {
    Effect::RecoverManagedTools {
        run_id,
        turn_id: turn.turn_id,
        activities: turn
            .managed_tools
            .values()
            .filter(|activity| activity.status.is_pending())
            .cloned()
            .collect(),
    }
}

fn failed(reason: &str) -> TurnOutcome {
    TurnOutcome::Failed {
        reason: reason.to_owned(),
    }
}

/// Human-readable summary of a plan revision (the AssistantText after PlanProposed).
pub fn plan_summary(plan: &Plan, plan_hash: &str) -> String {
    let mut lines = vec![format!(
        "plan revision {} ({plan_hash}): {} step(s), {} check(s)",
        plan.revision,
        plan.steps.len(),
        plan.checks.len()
    )];
    for (index, step) in plan.steps.iter().enumerate() {
        lines.push(format!(
            "{}. {} {}",
            index + 1,
            SimTool::Write.as_str(),
            step.path
        ));
    }
    for check in &plan.checks {
        lines.push(format!(
            "check: {} contains {:?}",
            check.path, check.contains
        ));
    }
    lines.join("\n")
}
