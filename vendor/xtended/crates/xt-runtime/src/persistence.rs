//! PersistenceActor (SPEC §2.2): the single writer of session transitions.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use xt_domain::event::{CancelScope, Phase, SessionEvent, TurnOutcome};
use xt_domain::ids::{AgentId, CallId, Clock, EventId, IdSource, RunId, SessionId};
use xt_domain::ports::{
    CommitReceipt, NewEvent, SessionStore, StoreError, StoredEvent, TransitionBatch, TurnRecord,
};
use xt_domain::reducer::{Ctx, Effect, Input, Reject, Transition, reduce};
use xt_domain::session::{SessionState, TurnState};

use crate::config::JOURNAL_PAGE;

/// Last `AssistantText` of the current turn, for `TurnRecord.final_text`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TurnText {
    last: Option<String>,
}

impl TurnText {
    pub(crate) fn observe(&mut self, event: &SessionEvent) {
        match event {
            SessionEvent::TurnStarted { .. } => self.last = None,
            SessionEvent::AssistantText { text, .. } => self.last = Some(text.clone()),
            _ => {}
        }
    }
}

/// A transition turned into a batch, plus the state it produces once committed.
#[derive(Debug, Clone)]
pub(crate) struct Prepared {
    pub batch: TransitionBatch,
    pub state: SessionState,
    pub text: TurnText,
    pub stored: Vec<StoredEvent>,
}

/// Builds the `TransitionBatch` for `transition` on top of `state` (index §4.9 "Registros derivados").
pub(crate) fn prepare(
    state: &SessionState,
    text: &TurnText,
    transition: &Transition,
    ids: &dyn IdSource,
    clock: &dyn Clock,
) -> Prepared {
    let now = clock.now_ms();
    let mut next = state.clone();
    let mut text = text.clone();
    let mut turn: Option<TurnRecord> = None;
    let mut grant = None;
    let mut events = Vec::with_capacity(transition.events.len());
    let mut stored = Vec::with_capacity(transition.events.len());
    for (i, event) in transition.events.iter().enumerate() {
        let seq = state.last_seq + 1 + i as u64;
        if let SessionEvent::TurnFinished {
            turn_id, outcome, ..
        } = event
        {
            let base = turn.take().filter(|r| r.turn_id == *turn_id).or_else(|| {
                next.turn
                    .as_ref()
                    .filter(|t| t.turn_id == *turn_id)
                    .map(|t| record(state.session_id, t))
            });
            if let Some(mut finished) = base {
                finished.final_text = text.last.clone();
                finished.outcome = Some(outcome_label(outcome));
                turn = Some(finished);
            }
        }
        next.apply(seq, event);
        text.observe(event);
        match event {
            SessionEvent::TurnStarted { .. } => {
                turn = next.turn.as_ref().map(|t| record(state.session_id, t))
            }
            SessionEvent::ApprovalRecorded { grant: g } => grant = Some(g.clone()),
            _ => {}
        }
        let event_id = EventId::generate(ids);
        events.push(NewEvent {
            event_id,
            occurred_at_ms: now,
            event: event.clone(),
        });
        stored.push(StoredEvent {
            seq,
            event_id,
            occurred_at_ms: now,
            event: event.clone(),
        });
    }
    let batch = TransitionBatch {
        session_id: state.session_id,
        expected_seq: state.last_seq,
        phase: next.phase,
        events,
        consumed_inbox: transition.consumed_inbox.clone(),
        turn,
        grant,
        outbox: Vec::new(),
    };
    Prepared {
        batch,
        state: next,
        text,
        stored,
    }
}

fn record(session_id: SessionId, turn: &TurnState) -> TurnRecord {
    TurnRecord {
        turn_id: turn.turn_id,
        session_id,
        user_text: turn.user_text.clone(),
        final_text: None,
        pins: turn.pins.iter().map(|p| p.encode()).collect(),
        pins_digest: turn.pins_digest.clone(),
        knowledge_snapshot: turn.knowledge_snapshot,
        recall_pins: turn.recall_pins.clone(),
        recall_digest: turn.recall_digest.clone(),
        outcome: None,
    }
}

/// `succeeded`, `failed: <reason>` or `cancelled`.
pub(crate) fn outcome_label(outcome: &TurnOutcome) -> String {
    match outcome {
        TurnOutcome::Succeeded => "succeeded".to_string(),
        TurnOutcome::Failed { reason } => format!("failed: {reason}"),
        TurnOutcome::Cancelled => "cancelled".to_string(),
    }
}

/// What a session actor starts from: the journal folded into a fresh state.
pub(crate) struct Replayed {
    pub state: SessionState,
    pub text: TurnText,
    /// Request ids of every `CancelRequested` in the journal, with their scope (`Runtime::cancel`
    /// is idempotent by them, and refuses an id repeated with the other scope).
    pub cancels: HashMap<String, CancelScope>,
}

/// Replays the journal (pages of `JOURNAL_PAGE`) into a fresh state.
pub(crate) async fn load(
    store: &dyn SessionStore,
    session_id: SessionId,
    agent_id: AgentId,
) -> Result<Replayed, StoreError> {
    let mut state = SessionState::new(session_id, agent_id);
    let mut text = TurnText::default();
    let mut cancels = HashMap::new();
    for stored in read_after(store, session_id, 0).await? {
        state.apply(stored.seq, &stored.event);
        text.observe(&stored.event);
        if let SessionEvent::CancelRequested { scope, request_id } = &stored.event {
            cancels.insert(request_id.clone(), *scope);
        }
    }
    Ok(Replayed {
        state,
        text,
        cancels,
    })
}

/// Every journal event after `after_seq`, in pages of `JOURNAL_PAGE`.
async fn read_after(
    store: &dyn SessionStore,
    session_id: SessionId,
    after_seq: u64,
) -> Result<Vec<StoredEvent>, StoreError> {
    let mut events: Vec<StoredEvent> = Vec::new();
    loop {
        let after = events.last().map_or(after_seq, |e| e.seq);
        let page = store.events_after(session_id, after, JOURNAL_PAGE).await?;
        let full = page.len() >= JOURNAL_PAGE as usize;
        events.extend(page);
        if !full {
            return Ok(events);
        }
    }
}

/// The journal state re-read after another writer moved it (a commit `Conflict`, or the journal
/// read while settling an unknown outcome).
pub(crate) struct Resynced {
    pub state: SessionState,
    pub text: TurnText,
    /// Journal events after the caller's `last_seq`, in seq order: the caller never saw them.
    pub gap: Vec<StoredEvent>,
    /// What the transitions in `gap` asked for and the caller has not started (`recovered_effects`).
    pub effects: Vec<Effect>,
}

/// Runs of the turn that can still complete: the pending decision or capture, and the open calls.
pub(crate) fn active_runs(state: &SessionState) -> Vec<RunId> {
    let mut runs: Vec<RunId> = state.turn.iter().filter_map(|t| t.pending_run).collect();
    for (_, call) in state.open_calls() {
        if !runs.contains(&call.run_id) {
            runs.push(call.run_id);
        }
    }
    runs
}

/// The reducer's "a turn can start": no turn, idle, and a queued message (its LoadKnowledge is
/// outstanding, unless the transitions after `prev` already answered it).
fn can_start_turn(state: &SessionState) -> bool {
    state.turn.is_none()
        && matches!(state.phase, Phase::Idle | Phase::NeedsInput)
        && !state.queued.is_empty()
}

/// Effects of journal transitions that the actor holding `prev` never dispatched: another writer
/// committed them. `Input::Recover` on `reloaded` lists what the journal state needs; only what
/// did not exist in `prev` (whose effects are already running) is kept: a new pending run, a new
/// open call, and a `LoadKnowledge` when `prev` could not start a turn or a turn was started since
/// (its `LoadKnowledge` was answered, so the one `reloaded` waits for is new).
/// Runs active in `prev` and gone from `reloaded` are cancelled, as the turn end would have done.
/// Ids are the journal's, so the ledger and the per-run tokens keep the effects idempotent.
pub(crate) fn recovered_effects(
    prev: &SessionState,
    reloaded: &SessionState,
    ctx: &Ctx<'_>,
) -> Vec<Effect> {
    let before = active_runs(prev);
    let after = active_runs(reloaded);
    let mut effects: Vec<Effect> = before
        .iter()
        .filter(|run_id| !after.contains(run_id))
        .map(|&run_id| Effect::CancelRun { run_id })
        .collect();
    let Ok(recover) = reduce(reloaded, Input::Recover, ctx) else {
        return effects;
    };
    let calls_before: Vec<CallId> = prev.open_calls().into_iter().map(|(id, _)| id).collect();
    for effect in recover.effects {
        let new = match &effect {
            Effect::LoadKnowledge { .. } => {
                !can_start_turn(prev) || prev.last_turn_id != reloaded.last_turn_id
            }
            Effect::RequestDecision { run_id, .. }
            | Effect::RecoverManagedTools { run_id, .. }
            | Effect::CapturePreimages { run_id, .. } => !before.contains(run_id),
            Effect::ExecuteTool { call_id, .. } => !calls_before.contains(call_id),
            Effect::CancelRun { .. } => false,
        };
        if new {
            effects.push(effect);
        }
    }
    effects
}

/// What `Input::Recover` on `state` re-dispatches for a completion that was lost (its commit
/// failed with a logical error): the effect it was the outcome of, by run, call or turn start.
/// Empty when the state no longer waits for it.
pub(crate) fn recover_for(state: &SessionState, lost: &Input, ctx: &Ctx<'_>) -> Vec<Effect> {
    let Ok(recover) = reduce(state, Input::Recover, ctx) else {
        return Vec::new();
    };
    recover
        .effects
        .into_iter()
        .filter(|effect| match (lost, effect) {
            (
                Input::KnowledgeLoaded { .. } | Input::KnowledgeFailed { .. },
                Effect::LoadKnowledge { .. },
            ) => true,
            (
                Input::DecisionCompleted { run_id, .. },
                Effect::RequestDecision { run_id: r, .. },
            )
            | (
                Input::DecisionCompleted { run_id, .. }
                | Input::ManagedToolRecoveryCompleted { run_id, .. },
                Effect::RecoverManagedTools { run_id: r, .. },
            )
            | (
                Input::PreimagesCaptured { run_id, .. },
                Effect::CapturePreimages { run_id: r, .. },
            ) => r == run_id,
            (Input::ToolCompleted { call_id, .. }, Effect::ExecuteTool { call_id: c, .. }) => {
                c == call_id
            }
            _ => false,
        })
        .collect()
}

/// What the session actor hands over: the transition already reduced from `input` on `state`.
pub(crate) struct CommitJob {
    pub state: SessionState,
    pub text: TurnText,
    pub input: Input,
    pub transition: Transition,
}

/// A transition as committed: the state after it, its stored events and its exact effects.
pub(crate) struct Committed {
    pub state: SessionState,
    pub text: TurnText,
    pub stored: Vec<StoredEvent>,
    pub effects: Vec<Effect>,
    pub had_intent: bool,
    /// `None` when the commit was answered with an error and the journal showed it written.
    pub receipt: Option<CommitReceipt>,
}

/// `reloaded` is set whenever the journal was re-read (after a conflict): the actor adopts it,
/// publishes its gap and dispatches its effects before anything else of the outcome.
///
/// A commit answered `Unavailable`, `Recovering` or `Io` (or with a receipt that does not match
/// the batch) may have been written anyway (the real store's `COMMIT_UNKNOWN`). Its outcome is
/// checked by reading the first journal event after the batch's `expected_seq`: the batch's own
/// first `event_id` means `Committed`; an empty journal means `Failed` (nothing written); another
/// event means another writer, and the `Conflict` path follows. Only when that read fails too is
/// the outcome `Unknown`.
pub(crate) enum CommitOutcome {
    Committed {
        committed: Box<Committed>,
        reloaded: Option<Resynced>,
    },
    /// The re-reduction after a conflict refused the input (e.g. as a duplicate of what the
    /// journal already has).
    Rejected { reject: Reject, reloaded: Resynced },
    /// Nothing of the batch is in the journal.
    Failed {
        error: StoreError,
        reloaded: Option<Resynced>,
    },
    /// The batch may or may not be in the journal: the actor settles it from the journal later
    /// (its first event is `pending.stored[0]`).
    Unknown {
        error: StoreError,
        pending: Box<Committed>,
        reloaded: Option<Resynced>,
    },
}

/// One commit attempt with its outcome checked against the journal.
enum Attempt {
    Done(Committed),
    Conflict(String),
    Failed(StoreError),
    Unknown(StoreError, Committed),
}

/// Commit errors after which the batch may be in the journal anyway.
fn uncertain(error: &StoreError) -> bool {
    matches!(
        error,
        StoreError::Unavailable | StoreError::Recovering(_) | StoreError::Io(_)
    )
}

struct Job {
    batch: TransitionBatch,
    reply: oneshot::Sender<Result<CommitReceipt, StoreError>>,
}

/// Owns the store's write side. Commits run one at a time; the session actor keeps at most one
/// batch pending per session.
#[derive(Clone)]
pub(crate) struct PersistenceActor {
    tx: mpsc::Sender<Job>,
    store: Arc<dyn SessionStore>,
    ids: Arc<dyn IdSource>,
    clock: Arc<dyn Clock>,
    tool_deadline_ms: u64,
    /// Set once the stopped writer was logged.
    writer_gone_logged: Arc<AtomicBool>,
}

impl PersistenceActor {
    pub(crate) fn spawn(
        store: Arc<dyn SessionStore>,
        ids: Arc<dyn IdSource>,
        clock: Arc<dyn Clock>,
        tool_deadline_ms: u64,
    ) -> (Self, JoinHandle<()>) {
        let (tx, mut rx) = mpsc::channel::<Job>(crate::config::NORMAL_QUEUE);
        let writer = Arc::clone(&store);
        let task = tokio::spawn(async move {
            while let Some(job) = rx.recv().await {
                let result = writer.commit(job.batch).await;
                let _ = job.reply.send(result);
            }
        });
        (
            Self {
                tx,
                store,
                ids,
                clock,
                tool_deadline_ms,
                writer_gone_logged: Arc::new(AtomicBool::new(false)),
            },
            task,
        )
    }

    pub(crate) fn store(&self) -> &Arc<dyn SessionStore> {
        &self.store
    }

    async fn commit(&self, batch: TransitionBatch) -> Result<CommitReceipt, StoreError> {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Job { batch, reply }).await.is_err() {
            return Err(self.writer_gone());
        }
        rx.await.unwrap_or_else(|_| Err(self.writer_gone()))
    }

    /// True once the writer task is gone (see `writer_gone`).
    pub(crate) fn writer_stopped(&self) -> bool {
        self.tx.is_closed()
    }

    /// The writer task is gone (a panic inside `SessionStore::commit`): nothing can be committed
    /// until the runtime restarts. Answered `Io`, never `Unavailable`: the session actors retry it
    /// with their backoff (up to 4 s, `SessionActor::retry_delay`), not every 250 ms. Logged once
    /// per runtime, not once per commit.
    fn writer_gone(&self) -> StoreError {
        if !self.writer_gone_logged.swap(true, Ordering::Relaxed) {
            tracing::error!(
                "persistence writer stopped; no transition can be committed until restart"
            );
        }
        StoreError::Io("persistence writer stopped".into())
    }

    /// The journal events after `state.last_seq`, in seq order.
    pub(crate) async fn read_gap(
        &self,
        state: &SessionState,
    ) -> Result<Vec<StoredEvent>, StoreError> {
        read_after(&*self.store, state.session_id, state.last_seq).await
    }

    /// Folds `gap` (the journal after `prev`) into a copy of `prev`, and lists what its
    /// transitions asked for (`recovered_effects`).
    pub(crate) fn absorb_gap(
        &self,
        prev: &SessionState,
        text: &TurnText,
        gap: Vec<StoredEvent>,
    ) -> Resynced {
        let mut state = prev.clone();
        let mut text = text.clone();
        for stored in &gap {
            state.apply(stored.seq, &stored.event);
            text.observe(&stored.event);
        }
        let effects = recovered_effects(prev, &state, &self.ctx());
        Resynced {
            state,
            text,
            gap,
            effects,
        }
    }

    /// Re-reads the journal after `state` only (not the whole journal) (see `Resynced`).
    pub(crate) async fn resync(
        &self,
        state: &SessionState,
        text: &TurnText,
    ) -> Result<Resynced, StoreError> {
        let gap = self.read_gap(state).await?;
        Ok(self.absorb_gap(state, text, gap))
    }

    pub(crate) fn ctx(&self) -> Ctx<'_> {
        Ctx {
            now_ms: self.clock.now_ms(),
            ids: &*self.ids,
            tool_deadline_ms: self.tool_deadline_ms,
        }
    }

    /// Commits the job's transition. On `Conflict`, re-reads the journal (`resync`) and re-reduces
    /// the input once on the journal state; a second failure is returned as is.
    pub(crate) async fn commit_transition(&self, job: CommitJob) -> CommitOutcome {
        let reason = match self.attempt(&job.state, &job.text, job.transition).await {
            Attempt::Done(committed) => {
                return CommitOutcome::Committed {
                    committed: Box::new(committed),
                    reloaded: None,
                };
            }
            Attempt::Failed(error) => {
                return CommitOutcome::Failed {
                    error,
                    reloaded: None,
                };
            }
            Attempt::Unknown(error, pending) => {
                return CommitOutcome::Unknown {
                    error,
                    pending: Box::new(pending),
                    reloaded: None,
                };
            }
            Attempt::Conflict(reason) => reason,
        };
        tracing::warn!(session = %job.state.session_id, %reason, "commit conflict; reading the journal");
        let reloaded = match self.resync(&job.state, &job.text).await {
            Ok(reloaded) => reloaded,
            Err(error) => {
                return CommitOutcome::Failed {
                    error,
                    reloaded: None,
                };
            }
        };
        let transition = match reduce(&reloaded.state, job.input, &self.ctx()) {
            Ok(transition) => transition,
            Err(reject) => return CommitOutcome::Rejected { reject, reloaded },
        };
        match self
            .attempt(&reloaded.state, &reloaded.text, transition)
            .await
        {
            Attempt::Done(committed) => CommitOutcome::Committed {
                committed: Box::new(committed),
                reloaded: Some(reloaded),
            },
            Attempt::Conflict(reason) => CommitOutcome::Failed {
                error: StoreError::Conflict(reason),
                reloaded: Some(reloaded),
            },
            Attempt::Failed(error) => CommitOutcome::Failed {
                error,
                reloaded: Some(reloaded),
            },
            Attempt::Unknown(error, pending) => CommitOutcome::Unknown {
                error,
                pending: Box::new(pending),
                reloaded: Some(reloaded),
            },
        }
    }

    /// Commits `transition` on `state`; an uncertain answer is checked against the journal (see
    /// `CommitOutcome`).
    async fn attempt(
        &self,
        state: &SessionState,
        text: &TurnText,
        transition: Transition,
    ) -> Attempt {
        let prepared = prepare(state, text, &transition, &*self.ids, &*self.clock);
        let first = prepared.batch.events.first().map(|e| e.event_id);
        let mut committed = Committed {
            state: prepared.state,
            text: prepared.text,
            stored: prepared.stored,
            had_intent: transition
                .events
                .iter()
                .any(|e| matches!(e, SessionEvent::ToolCallIntended { .. })),
            effects: transition.effects,
            receipt: None,
        };
        let error = match self.commit(prepared.batch).await {
            Ok(receipt) if receipt.last_seq == committed.state.last_seq => {
                committed.receipt = Some(receipt);
                return Attempt::Done(committed);
            }
            Ok(receipt) => StoreError::Invalid(format!(
                "store reported last_seq {} but the batch ends at {}",
                receipt.last_seq, committed.state.last_seq
            )),
            Err(StoreError::Conflict(reason)) => return Attempt::Conflict(reason),
            Err(error) if uncertain(&error) => error,
            Err(error) => return Attempt::Failed(error),
        };
        let Some(first) = first else {
            return Attempt::Failed(error);
        };
        let session = state.session_id;
        match self.store.events_after(session, state.last_seq, 1).await {
            Ok(page) => match page.first() {
                Some(event) if event.event_id == first => {
                    tracing::info!(%session, %error, last_seq = committed.state.last_seq, "commit answered with an error was written");
                    Attempt::Done(committed)
                }
                Some(event) => Attempt::Conflict(format!(
                    "seq {} was written by another writer ({error})",
                    event.seq
                )),
                None => Attempt::Failed(error),
            },
            Err(read) => {
                tracing::warn!(%session, %error, %read, "commit outcome unknown: the journal cannot be read");
                Attempt::Unknown(error, committed)
            }
        }
    }
}
