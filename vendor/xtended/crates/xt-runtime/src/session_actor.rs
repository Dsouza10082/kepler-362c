//! SessionActor (SPEC §2.2): one task per active session. Serialises inputs, commits before
//! effects, never awaits provider or tool I/O inside dispatch.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::futures::OwnedNotified;
use tokio::sync::{Notify, broadcast, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Sleep;
use xt_domain::approval::ApprovalRequest;
use xt_domain::event::{CancelScope, ManagedToolActivity, MessageMode, Phase, SessionEvent};
use xt_domain::ids::{CallId, Clock, IdSource, MessageId, RunId, TurnId};
use xt_domain::knowledge::KnowledgePin;
use xt_domain::ports::{KnowledgeSource, PendingInbox, StoreError, StoredEvent};
use xt_domain::reducer::{Ctx, Effect, Input, Reject, reduce};
use xt_domain::session::SessionState;

use crate::config::{
    CONTROL_QUEUE, INBOX_PAGE, NORMAL_QUEUE, RESULTS_QUEUE, RuntimeConfig, STORAGE_RETRY_MS,
};
use crate::decision::DecisionEngine;
use crate::effects::EffectSupervisor;
use crate::persistence::{
    self, CommitJob, CommitOutcome, Committed, PersistenceActor, Replayed, Resynced, TurnText,
};
use crate::runtime::{RuntimeError, SessionItem, SessionView};
use crate::sim::SimWorkspace;
use crate::wake::{self, WakeRouter};

/// Hit after committing a transition with `ToolCallIntended`, before its `ExecuteTool` is dispatched.
pub const FP_AFTER_INTENT_COMMIT: &str = "runtime.after_intent_commit";
/// Hit when going idle, after the wake-up is armed and before the inbox is re-queried.
pub const FP_BEFORE_IDLE_REQUERY: &str = "runtime.before_idle_requery";

/// Re-dispatches of one lost completion (`SessionActor::relaunch_lost`). A commit that keeps
/// refusing the same completion would otherwise cost a full provider call or tool run every 4 s,
/// forever; after these the session is left as it is, and the user can still cancel the turn.
/// An inbox entry whose commit keeps failing has no such limit: each retry is one commit.
const MAX_RELAUNCHES: u32 = 3;

pub(crate) type Reply = oneshot::Sender<Result<(), RuntimeError>>;

/// Control queue (16): served even while a commit or a decision is pending.
pub(crate) enum Control {
    Snapshot {
        reply: oneshot::Sender<SessionView>,
    },
    Approve {
        request: ApprovalRequest,
        reply: Reply,
    },
    RecordManagedToolActivity {
        turn_id: TurnId,
        run_id: RunId,
        activity: ManagedToolActivity,
        reply: Reply,
    },
    Cancel {
        scope: CancelScope,
        request_id: String,
        reply: Reply,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

/// Normal queue (64).
pub(crate) enum Normal {
    /// `Input::Recover` after activation; the reply fires once its effects are dispatched.
    Recover { reply: oneshot::Sender<()> },
}

/// Everything an actor needs, shared by all actors of a runtime.
pub(crate) struct Deps {
    pub config: RuntimeConfig,
    pub persistence: PersistenceActor,
    pub knowledge: Arc<dyn KnowledgeSource>,
    pub engine: Arc<DecisionEngine>,
    pub sim: Arc<SimWorkspace>,
    pub wake: WakeRouter,
    pub ids: Arc<dyn IdSource>,
    pub clock: Arc<dyn Clock>,
}

#[derive(Clone)]
pub(crate) struct ActorHandle {
    pub control: mpsc::Sender<Control>,
    pub normal: mpsc::Sender<Normal>,
    pub events: broadcast::Sender<SessionItem>,
    pub phase: watch::Receiver<Phase>,
}

pub(crate) fn spawn(deps: Arc<Deps>, replayed: Replayed) -> (ActorHandle, JoinHandle<()>) {
    let Replayed {
        state,
        text,
        cancels,
    } = replayed;
    let (control_tx, control_rx) = mpsc::channel(CONTROL_QUEUE);
    let (results_tx, results_rx) = mpsc::channel(RESULTS_QUEUE);
    let (normal_tx, normal_rx) = mpsc::channel(NORMAL_QUEUE);
    let (events, _) = broadcast::channel(deps.config.event_fanout);
    let (phase_tx, phase_rx) = watch::channel(state.phase);
    let supervisor = EffectSupervisor::new(
        Arc::clone(&deps.sim),
        Arc::clone(&deps.knowledge),
        Arc::clone(&deps.engine),
        deps.config.max_tools_per_session,
        results_tx,
        events.clone(),
    )
    .with_managed_activity(control_tx.downgrade());
    let notify = deps.wake.notifier(state.session_id);
    let actor = SessionActor {
        deps,
        state,
        text,
        supervisor,
        events: events.clone(),
        phase: phase_tx,
        notify,
        work: VecDeque::new(),
        inbox_dirty: false,
        inbox_limit: INBOX_PAGE,
        cancels: HashMap::new(),
        recorded_cancels: cancels,
        refused_cancels: HashMap::new(),
        deferred: Vec::new(),
        refused_inbox: HashSet::new(),
        inbox_retries: HashMap::new(),
        uncertain: None,
        lost: Vec::new(),
        relaunch_after: None,
        relaunches: HashMap::new(),
        failures: 0,
        outage: Outage::default(),
    };
    let join = tokio::spawn(actor.run(control_rx, results_rx, normal_rx));
    (
        ActorHandle {
            control: control_tx,
            normal: normal_tx,
            events,
            phase: phase_rx,
        },
        join,
    )
}

/// Where a durable input came from, i.e. who hears about its outcome.
enum Source {
    Inbox(MessageId),
    /// `None` once the caller was answered (`StorageUnavailable` while the outcome of its commit
    /// was unknown): an approval is never retried behind the caller's back (decision 6).
    Api(Option<Reply>),
    /// A pending cancel, by request id: its callers wait in `SessionActor::cancels`.
    Cancel(String),
    Internal,
}

impl Source {
    /// Answers a waiting API caller now with `error`; the input itself stays where it is. A
    /// cancel's callers are answered by `SessionActor::cancel_failed`.
    fn answer(&mut self, error: &RuntimeError) {
        if let Source::Api(reply) = self
            && let Some(reply) = reply.take()
        {
            let _ = reply.send(Err(error.clone()));
        }
    }
}

/// A cancel applied in memory (its runs stopped, effect admission closed) and not recorded yet.
struct PendingCancel {
    /// The scope it was asked with: a repeat with the other scope is refused (`scope_reused`).
    scope: CancelScope,
    /// Callers waiting for the outcome of the attempt in flight or queued.
    waiting: Vec<Reply>,
    /// Attempts refused with a logical error so far, for the rate of the log lines.
    refused: u32,
    /// What the last attempt was answered with, while no other attempt has started: a repeat
    /// hears it at once.
    failed: Option<RuntimeError>,
}

struct Work {
    input: Input,
    source: Source,
}

/// A commit whose outcome is unknown: it failed with `Unavailable`/`Recovering`/`Io` and the
/// journal could not be read to tell whether it was written. Settled from the journal before any
/// other durable input (`SessionActor::settle`).
struct Uncertain {
    work: Work,
    pending: Box<Committed>,
    /// What the commit was answered with: the failure, if the journal shows nothing written.
    error: StoreError,
}

enum IoDone {
    Inbox {
        limit: u32,
        result: Result<Vec<PendingInbox>, StoreError>,
    },
    Commit(Box<(Work, CommitOutcome)>),
    /// The journal after `state.last_seq`, read to settle an `Uncertain` commit.
    Settle(Result<Vec<StoredEvent>, StoreError>),
}

type IoFuture = Pin<Box<dyn Future<Output = IoDone> + Send>>;

/// What a lost completion was the outcome of, for `MAX_RELAUNCHES` and the rate of the log lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum LostKey {
    Run(RunId),
    Call(CallId),
    /// The knowledge load of the turn that is starting (one at a time; each re-dispatch has a
    /// new turn id). Not capped: it is re-dispatched with the backoff for as long as it is lost,
    /// since there is no turn yet that a cancel could end, and each attempt is one `active_set`
    /// read.
    Knowledge,
}

impl LostKey {
    fn of(input: &Input) -> Option<LostKey> {
        match input {
            Input::DecisionCompleted { run_id, .. }
            | Input::ManagedToolRecoveryCompleted { run_id, .. }
            | Input::PreimagesCaptured { run_id, .. } => Some(LostKey::Run(*run_id)),
            Input::ToolCompleted { call_id, .. } => Some(LostKey::Call(*call_id)),
            Input::KnowledgeLoaded { .. } | Input::KnowledgeFailed { .. } => {
                Some(LostKey::Knowledge)
            }
            _ => None,
        }
    }

    /// Whether `MAX_RELAUNCHES` applies: to the runs and calls of a turn, which a cancel can end.
    fn capped(self) -> bool {
        !matches!(self, LostKey::Knowledge)
    }
}

struct SessionActor {
    deps: Arc<Deps>,
    state: SessionState,
    text: TurnText,
    supervisor: EffectSupervisor,
    events: broadcast::Sender<SessionItem>,
    phase: watch::Sender<Phase>,
    notify: Arc<Notify>,
    /// Durable inputs waiting for the (single) pending commit to finish.
    work: VecDeque<Work>,
    /// The inbox must be re-queried before going idle.
    inbox_dirty: bool,
    /// Entries read per inbox re-query: doubled while a full page has nothing to deliver, back to
    /// `INBOX_PAGE` after a delivery or once the actor is idle.
    inbox_limit: u32,
    /// Cancels applied in memory and not recorded yet, by request id. While there is one, effect
    /// admission is closed: new effects wait in `deferred`.
    cancels: HashMap<String, PendingCancel>,
    /// Request ids of the session's `CancelRequested` events in the journal, with their scope
    /// (rebuilt by the replay, extended by every adopted transition): a repeat of one is answered
    /// `Ok` at once.
    recorded_cancels: HashMap<String, CancelScope>,
    /// Request ids of cancels the reducer refused (e.g. the turn ended first), with their scope
    /// and the refusal: a repeat hears it again instead of cancelling a later turn. Forgotten once
    /// the turn after them ends (`adopt`); never kept for `SessionCancelled`, which the reducer
    /// answers again by itself (`finish`).
    refused_cancels: HashMap<String, (CancelScope, Reject)>,
    deferred: Vec<Effect>,
    /// Inbox entries the reducer refused on the confirmed state (e.g. a message already in the
    /// journal); skipped until the state changes (`adopt`).
    refused_inbox: HashSet<MessageId>,
    /// Retries so far of the inbox entry whose commit failed with a logical error, for the rate of
    /// the log lines (`log_attempt`).
    /// Only the entry at the front of the inbox (the one being delivered) is counted: the count
    /// is dropped once it leaves the front (`feed`), for any reason.
    inbox_retries: HashMap<MessageId, u32>,
    /// The journal may be ahead of `state` by this commit: settled before any other input.
    uncertain: Option<Uncertain>,
    /// Completions whose commit failed with a logical error: once `relaunch_after` elapses,
    /// `Input::Recover` on the confirmed state re-dispatches what they were the outcome of.
    lost: Vec<Input>,
    relaunch_after: Option<Duration>,
    /// Re-dispatches so far per lost completion (and the lost knowledge loads of a starting
    /// turn); forgotten once the turn changes (`adopt`).
    relaunches: HashMap<LostKey, u32>,
    /// Consecutive failures other than `Unavailable`/`Recovering` (commit, journal or inbox read,
    /// lost completion), for the backoff; reset by a commit or a journal that reads again.
    failures: u32,
    /// Storage attempts failed in a row (`retry_delay`), for the rate of the log lines; ended,
    /// with an `info` line, by the next one that works (`storage_back`).
    outage: Outage,
}

/// Storage attempts failed in a row, for the rate of the log lines (`log_attempt`).
#[derive(Debug, Default)]
struct Outage {
    attempts: u32,
    /// A commit failed in this outage: only a commit that works ends it. With only the writes
    /// failing, the inbox read of a retried entry works between two attempts, and ending the
    /// outage there would log its end and a new start every 250 ms.
    commits: bool,
}

impl Outage {
    /// Counts a failed attempt (a commit, or a read); returns its number in the outage, from 1.
    fn failed(&mut self, commit: bool) -> u32 {
        self.attempts = self.attempts.saturating_add(1);
        self.commits |= commit;
        self.attempts
    }

    /// A commit or a read worked: ends the outage, returning its failed attempts, unless it was a
    /// read and a commit failed in it.
    fn worked(&mut self, commit: bool) -> Option<u32> {
        if self.attempts == 0 || (self.commits && !commit) {
            return None;
        }
        Some(std::mem::take(self).attempts)
    }
}

impl SessionActor {
    async fn run(
        mut self,
        mut control: mpsc::Receiver<Control>,
        mut results: mpsc::Receiver<Input>,
        mut normal: mpsc::Receiver<Normal>,
    ) {
        let mut io: Option<IoFuture> = None;
        let mut notified: Option<Pin<Box<OwnedNotified>>> = None;
        let mut retry: Option<Pin<Box<Sleep>>> = None;
        let mut relaunch: Option<Pin<Box<Sleep>>> = None;
        let mut normal_open = true;
        loop {
            if io.is_none() && retry.is_none() {
                io = self.next_io(&mut notified);
            }
            if let Some(delay) = self.relaunch_after.take() {
                relaunch = Some(Box::pin(tokio::time::sleep(delay)));
            }
            tokio::select! {
                biased;
                msg = control.recv() => match msg {
                    Some(Control::Shutdown { reply }) => {
                        self.supervisor.shutdown().await;
                        let _ = reply.send(());
                        return;
                    }
                    Some(Control::Snapshot { reply }) => self.snapshot(reply),
                    Some(Control::Approve { request, reply }) => {
                        self.work.push_back(Work {
                            input: Input::Approve(request),
                            source: Source::Api(Some(reply)),
                        });
                    }
                    Some(Control::RecordManagedToolActivity { turn_id, run_id, activity, reply }) => {
                        self.work.push_back(Work {
                            input: Input::ManagedToolActivity { turn_id, run_id, activity },
                            source: Source::Api(Some(reply)),
                        });
                    }
                    Some(Control::Cancel { scope, request_id, reply }) => {
                        self.cancel(scope, request_id, reply)
                    }
                    None => {
                        self.supervisor.shutdown().await;
                        return;
                    }
                },
                done = wait_io(&mut io) => {
                    io = None;
                    if let Some(delay) = self.on_io(done) {
                        retry = Some(Box::pin(tokio::time::sleep(delay)));
                    }
                }
                () = wait_sleep(&mut retry) => {
                    retry = None;
                    self.inbox_dirty = true;
                }
                () = wait_sleep(&mut relaunch) => {
                    relaunch = None;
                    self.relaunch_lost();
                }
                msg = results.recv(), if io.is_none() => {
                    if let Some(input) = msg {
                        self.work.push_back(Work { input, source: Source::Internal });
                    }
                }
                msg = normal.recv(), if io.is_none() && normal_open => match msg {
                    Some(Normal::Recover { reply }) => self.recover(reply),
                    None => normal_open = false,
                },
                () = wait_notified(&mut notified) => {
                    notified = None;
                    self.inbox_dirty = true;
                }
                // Ended effect tasks are collected here too, not only on the next dispatch.
                () = self.supervisor.reap_next(), if self.supervisor.has_tasks() => {}
            }
        }
    }

    /// Starts the next durable input, or the idle protocol when there is none.
    fn next_io(&mut self, notified: &mut Option<Pin<Box<OwnedNotified>>>) -> Option<IoFuture> {
        if self.uncertain.is_some() {
            let persistence = self.deps.persistence.clone();
            let state = self.state.clone();
            return Some(Box::pin(async move {
                IoDone::Settle(persistence.read_gap(&state).await)
            }));
        }
        while let Some(work) = self.work.pop_front() {
            if let Some(io) = self.start(work) {
                return Some(io);
            }
        }
        if !self.inbox_dirty {
            // Idle: the next wake-up starts again from one page.
            self.inbox_limit = INBOX_PAGE;
            return None;
        }
        self.inbox_dirty = false;
        if notified.is_none() {
            *notified = Some(wake::arm(&self.notify));
        }
        xt_failpoint::hit(FP_BEFORE_IDLE_REQUERY);
        let store = Arc::clone(self.deps.persistence.store());
        let session = self.state.session_id;
        let limit = self.inbox_limit;
        Some(Box::pin(async move {
            IoDone::Inbox {
                limit,
                result: store.pending_inbox(session, limit).await,
            }
        }))
    }

    /// Reduces `work`. Returns the commit future when there is something to persist.
    fn start(&mut self, work: Work) -> Option<IoFuture> {
        if let Source::Cancel(request_id) = &work.source {
            if let Some(&recorded) = self.recorded_cancels.get(request_id) {
                // Another writer recorded it while it waited (an adopted journal gap), maybe with
                // the other scope.
                let result = match &work.input {
                    Input::Cancel { scope, .. } => scope_reused(request_id, recorded, *scope),
                    _ => Ok(()),
                };
                self.finish(work.source, result);
                return None;
            }
            if let Some(pending) = self.cancels.get_mut(request_id) {
                // A repeat now waits for this attempt.
                pending.failed = None;
            }
        }
        let ctx = Ctx {
            now_ms: self.deps.clock.now_ms(),
            ids: &*self.deps.ids,
            tool_deadline_ms: self.deps.config.tool_deadline_ms,
        };
        let transition = match reduce(&self.state, work.input.clone(), &ctx) {
            Ok(transition) => transition,
            Err(reject) => {
                self.finish(work.source, Err(RuntimeError::Rejected(reject)));
                return None;
            }
        };
        if transition.events.is_empty() && transition.consumed_inbox.is_empty() {
            self.dispatch_all(transition.effects);
            self.finish(work.source, Ok(()));
            return None;
        }
        let job = CommitJob {
            state: self.state.clone(),
            text: self.text.clone(),
            input: work.input.clone(),
            transition,
        };
        let persistence = self.deps.persistence.clone();
        Some(Box::pin(async move {
            let outcome = persistence.commit_transition(job).await;
            IoDone::Commit(Box::new((work, outcome)))
        }))
    }

    /// Returns a delay before the next durable input when the storage failed.
    fn on_io(&mut self, done: IoDone) -> Option<Duration> {
        match done {
            IoDone::Inbox {
                limit,
                result: Ok(entries),
            } => {
                self.storage_back(false);
                self.feed(limit, entries);
                None
            }
            IoDone::Inbox {
                result: Err(error), ..
            } => Some(self.retry_delay(&error, false, "inbox re-query failed")),
            IoDone::Settle(Ok(gap)) => {
                self.storage_back(false);
                self.settle(gap)
            }
            IoDone::Settle(Err(error)) => {
                // The outcome stays unknown: callers waiting on this session hear it now, the
                // cancel stays pending (RI1), and the read is repeated.
                self.answer_waiting_outage();
                // Repeated, never given up (Rm2).
                Some(self.retry_delay(
                    &error,
                    false,
                    "journal read failed; commit outcome still unknown",
                ))
            }
            IoDone::Commit(boxed) => {
                let (work, outcome) = *boxed;
                match outcome {
                    CommitOutcome::Committed {
                        committed,
                        reloaded,
                    } => {
                        if let Some(reloaded) = reloaded {
                            self.absorb(reloaded);
                        }
                        self.failures = 0;
                        self.storage_back(true);
                        self.apply_committed(*committed, work.source);
                        None
                    }
                    CommitOutcome::Rejected { reject, reloaded } => {
                        // The store took the commit and answered it (a conflict).
                        self.storage_back(true);
                        self.absorb(reloaded);
                        if let Source::Inbox(message_id) = work.source {
                            // Refused on the journal state the conflict re-read: `absorb` adopted
                            // it, and the entry, still pending, is read again for that state.
                            tracing::debug!(session = %self.state.session_id, %message_id, %reject, "inbox message read again for the new state");
                        } else {
                            self.finish(work.source, Err(RuntimeError::Rejected(reject)));
                        }
                        None
                    }
                    CommitOutcome::Failed { error, reloaded } => {
                        if let Some(reloaded) = reloaded {
                            self.absorb(reloaded);
                        }
                        self.on_store_failure(work, error)
                    }
                    CommitOutcome::Unknown {
                        error,
                        pending,
                        reloaded,
                    } => {
                        if let Some(reloaded) = reloaded {
                            self.absorb(reloaded);
                        }
                        tracing::warn!(session = %self.state.session_id, %error, "commit outcome unknown; settling it from the journal");
                        self.uncertain = Some(Uncertain {
                            work,
                            pending,
                            error,
                        });
                        None
                    }
                }
            }
        }
    }

    /// The transition is in the journal: adopt it, publish its events and dispatch exactly its
    /// effects.
    fn apply_committed(&mut self, committed: Committed, source: Source) {
        if let Some(receipt) = committed.receipt {
            tracing::trace!(session = %self.state.session_id, commit_id = receipt.commit_id, last_seq = receipt.last_seq, "transition committed");
        }
        self.adopt(committed.state, committed.text);
        self.note_cancels(&committed.stored);
        for event in committed.stored {
            let _ = self.events.send(SessionItem::Event(event));
        }
        if committed.had_intent {
            xt_failpoint::hit(FP_AFTER_INTENT_COMMIT);
        }
        self.dispatch_all(committed.effects);
        if let Source::Inbox(message_id) = &source {
            self.inbox_retries.remove(message_id);
        }
        self.finish(source, Ok(()));
    }

    /// Settles the `Uncertain` commit from the journal read after `state.last_seq`: its own first
    /// event means written (exact effects, `Ok` to the caller); an empty journal means not written,
    /// handled as the commit's failure (`on_store_failure`, as when the commit's own outcome check
    /// finds nothing: an inbox entry is read again, a completion or cancel is retried); other
    /// events mean another writer (adopted, and the input reduced again).
    ///
    /// The commit's own outcome check (`PersistenceActor::attempt`) stays separate: it settles the
    /// usual case inside the commit future with one single-event read, and a conflict it finds is
    /// re-reduced on the journal state before the actor hears anything (so an approval is still
    /// answered with its real outcome). This path covers only a check read that failed too, and
    /// is repeated until the journal reads. Both hand an unwritten batch to `on_store_failure`.
    fn settle(&mut self, gap: Vec<StoredEvent>) -> Option<Duration> {
        let Uncertain {
            work,
            pending,
            error,
        } = self.uncertain.take()?;
        let ours = pending.stored.first().map(|e| e.event_id);
        if !gap.is_empty() {
            self.failures = 0;
        }
        if ours.is_some() && gap.first().map(|e| e.event_id) == ours {
            tracing::info!(session = %self.state.session_id, last_seq = pending.state.last_seq, "commit with unknown outcome was written");
            // A commit that worked: it ends an outage in which commits failed too.
            self.storage_back(true);
            let rest: Vec<StoredEvent> = gap.into_iter().skip(pending.stored.len()).collect();
            self.apply_committed(*pending, work.source);
            if !rest.is_empty() {
                let resynced = self
                    .deps
                    .persistence
                    .absorb_gap(&self.state, &self.text, rest);
                self.absorb(resynced);
            }
            return None;
        }
        if gap.is_empty() {
            tracing::info!(session = %self.state.session_id, "commit with unknown outcome was not written");
            return self.on_store_failure(work, error);
        }
        let resynced = self
            .deps
            .persistence
            .absorb_gap(&self.state, &self.text, gap);
        self.absorb(resynced);
        match work.source {
            mut source @ Source::Api(_) => source.answer(&RuntimeError::StorageUnavailable),
            // `absorb` adopted a new state: the inbox is read again.
            Source::Inbox(_) => {}
            // Reduced again on the adopted state, like any input after a conflict.
            source @ (Source::Cancel(_) | Source::Internal) => {
                self.work.push_front(Work {
                    input: work.input,
                    source,
                });
            }
        }
        None
    }

    /// The batch is not in the journal. `Unavailable`, `Recovering` and `Io` keep the input pending
    /// and retried (`retry_delay`; the inbox keeps its own entries); API callers hear
    /// `StorageUnavailable` (decision 6, also for `Io`: the input is kept, not refused), and an
    /// approval is not retried behind the caller's back. A cancel's callers hear it too: the cancel
    /// stays pending (its runs are already stopped) and is recorded once the storage is back; the
    /// caller repeats it with the same request id until it hears `Ok` (`SessionActor::cancel`).
    ///
    /// A logical error is not retried for an approval (the caller hears it). A cancel is retried
    /// (its runs are already stopped), and its callers hear the error. An inbox entry is retried in
    /// place with the backoff (up to 4 s), for as long as it fails, the later entries waiting
    /// behind it: a retry costs one commit, and the session goes on as soon as the store takes
    /// the entry. A lost completion is
    /// re-dispatched from the confirmed state so the session does not wait for it forever (at most
    /// `MAX_RELAUNCHES` times, after which only a cancel moves the session on; no limit for the
    /// knowledge load of a starting turn, which has no turn to cancel and costs one `active_set`
    /// read).
    fn on_store_failure(&mut self, work: Work, error: StoreError) -> Option<Duration> {
        let session = self.state.session_id;
        let Work { input, mut source } = work;
        if transient(&error) {
            let delay = self.retry_delay(&error, true, "commit failed; input kept pending");
            source.answer(&RuntimeError::StorageUnavailable);
            match source {
                Source::Api(_) | Source::Inbox(_) => {}
                Source::Cancel(request_id) => {
                    self.cancel_failed(&request_id, &RuntimeError::StorageUnavailable);
                    self.work.push_front(Work {
                        input,
                        source: Source::Cancel(request_id),
                    });
                }
                Source::Internal => self.work.push_front(Work {
                    input,
                    source: Source::Internal,
                }),
            }
            // Nothing behind it can commit either: callers waiting in the queue hear it now (m4).
            self.answer_waiting_outage();
            return Some(delay);
        }
        let answer = RuntimeError::from(error.clone());
        match source {
            Source::Cancel(request_id) => {
                self.failures += 1;
                let delay = self.backoff();
                let attempts = self.cancels.get_mut(&request_id).map_or(1, |pending| {
                    pending.refused += 1;
                    pending.refused
                });
                if log_attempt(attempts, delay) {
                    tracing::error!(%session, %error, %request_id, attempts, ?delay, "cancel refused by the store; kept pending and retried");
                }
                self.cancel_failed(&request_id, &answer);
                self.work.push_front(Work {
                    input,
                    source: Source::Cancel(request_id),
                });
                self.answer_waiting(&answer);
                Some(delay)
            }
            Source::Internal => {
                self.failures += 1;
                let delay = self.backoff();
                let key = LostKey::of(&input);
                let attempts = match key {
                    Some(key) => {
                        let tries = self.relaunches.entry(key).or_insert(0);
                        if key.capped() && *tries >= MAX_RELAUNCHES {
                            tracing::error!(%session, %error, ?key, relaunches = MAX_RELAUNCHES, "completion lost again; not re-dispatched any more: the session stays as it is until a cancel");
                            return None;
                        }
                        *tries += 1;
                        *tries
                    }
                    None => self.failures,
                };
                if log_attempt(attempts, delay) {
                    tracing::error!(%session, %error, ?key, attempts, ?delay, "completion lost (commit failed); what it was the outcome of is asked for again");
                }
                self.lost.push(input);
                self.relaunch_after = Some(delay);
                None
            }
            Source::Inbox(message_id) => {
                // Retried in place, with no limit: the entry stays first in the inbox, and the
                // later ones wait behind it.
                self.failures += 1;
                let tries = self.inbox_retries.entry(message_id).or_insert(0);
                *tries += 1;
                let tries = *tries;
                let delay = self.backoff();
                if log_attempt(tries, delay) {
                    tracing::error!(%session, %message_id, %error, attempts = tries, ?delay, "inbox message refused by the store; retried in place, the later ones wait");
                }
                Some(delay)
            }
            source @ Source::Api(_) => {
                tracing::error!(%session, %error, "commit failed");
                self.finish(source, Err(RuntimeError::Store(error)));
                None
            }
        }
    }

    /// The storage is failing (transiently): every caller waiting in `work` (or on the uncertain
    /// commit) hears it now (m4). API callers hear `StorageUnavailable` and their inputs are
    /// dropped. A pending cancel is already applied in memory: if the reducer takes it on the
    /// confirmed state, its callers hear `StorageUnavailable` and it stays pending; if not (no turn
    /// to cancel), it is answered with the refusal and dropped, as it would be once reduced.
    fn answer_waiting_outage(&mut self) {
        let unavailable = RuntimeError::StorageUnavailable;
        if let Some(uncertain) = &mut self.uncertain {
            uncertain.work.source.answer(&unavailable);
            // Already reduced on this state: it stays pending.
            if let Source::Cancel(request_id) = &uncertain.work.source {
                let request_id = request_id.clone();
                self.cancel_failed(&request_id, &unavailable);
            }
        }
        let ctx = Ctx {
            now_ms: self.deps.clock.now_ms(),
            ids: &*self.deps.ids,
            tool_deadline_ms: self.deps.config.tool_deadline_ms,
        };
        let mut kept = Vec::new();
        let mut refused = Vec::new();
        for (i, work) in self.work.iter_mut().enumerate() {
            match &work.source {
                Source::Cancel(request_id) => match reduce(&self.state, work.input.clone(), &ctx) {
                    Ok(_) => kept.push(request_id.clone()),
                    Err(reject) => refused.push((i, reject)),
                },
                Source::Api(_) => work.source.answer(&unavailable),
                _ => {}
            }
        }
        for request_id in kept {
            self.cancel_failed(&request_id, &unavailable);
        }
        for (i, reject) in refused.into_iter().rev() {
            if let Some(work) = self.work.remove(i) {
                self.finish(work.source, Err(RuntimeError::Rejected(reject)));
            }
        }
        self.work.retain(|w| !matches!(w.source, Source::Api(None)));
    }

    /// Answers every API or cancel caller waiting in `work` (or on the uncertain commit) with
    /// `error`. API inputs are dropped; cancels stay pending.
    fn answer_waiting(&mut self, error: &RuntimeError) {
        let mut cancels = Vec::new();
        if let Some(uncertain) = &mut self.uncertain {
            uncertain.work.source.answer(error);
            if let Source::Cancel(request_id) = &uncertain.work.source {
                cancels.push(request_id.clone());
            }
        }
        for work in &mut self.work {
            work.source.answer(error);
            if let Source::Cancel(request_id) = &work.source {
                cancels.push(request_id.clone());
            }
        }
        for request_id in cancels {
            self.cancel_failed(&request_id, error);
        }
        self.work.retain(|w| !matches!(w.source, Source::Api(None)));
    }

    /// The attempt to record a pending cancel failed with `error` (or cannot be made now): its
    /// waiting callers hear it, and so does every repeat until the next attempt starts. The cancel
    /// stays pending.
    fn cancel_failed(&mut self, request_id: &str, error: &RuntimeError) {
        if let Some(pending) = self.cancels.get_mut(request_id) {
            for reply in pending.waiting.drain(..) {
                let _ = reply.send(Err(error.clone()));
            }
            pending.failed = Some(error.clone());
        }
    }

    /// Remembers the request ids (and scopes) of the `CancelRequested` events now in the journal.
    fn note_cancels(&mut self, events: &[StoredEvent]) {
        for stored in events {
            if let SessionEvent::CancelRequested { scope, request_id } = &stored.event {
                self.recorded_cancels.insert(request_id.clone(), *scope);
            }
        }
    }

    /// How long until an input kept pending (or a failed read) is tried again. A store that says
    /// it is unavailable or recovering is waited out every 250 ms (decision 6). Any other error may
    /// be permanent (`Io`: a write timeout, a resource limit of a large batch, a read-only file, a
    /// stopped writer; or a logical error of a read): it is retried with the backoff, never given
    /// up. The log follows `log_attempt` (the first failure, every tenth, and every attempt once
    /// the delay is the longest), as a `warn` for `Unavailable`/`Recovering` and an `error` for
    /// the others; `storage_back` logs the end of the outage. `commit` says whether a commit
    /// failed, or a read (see `Outage`).
    ///
    /// A stopped persistence writer (a panic inside `SessionStore::commit`) fails every commit
    /// until the runtime restarts. The actor keeps going the same way (inputs pending, retried
    /// every 4 s, callers answered `StorageUnavailable`; snapshots and cancels in memory still
    /// work) instead of failing the session: the persistence actor logs it once, and here it is
    /// only a debug line.
    fn retry_delay(&mut self, error: &StoreError, commit: bool, what: &str) -> Duration {
        let session = self.state.session_id;
        let attempts = self.outage.failed(commit);
        if unavailable(error) {
            let delay = Duration::from_millis(STORAGE_RETRY_MS);
            if log_attempt(attempts, delay) {
                tracing::warn!(%session, %error, attempts, "{what}; retrying every {STORAGE_RETRY_MS} ms");
            }
            return delay;
        }
        self.failures += 1;
        let delay = self.backoff();
        if self.deps.persistence.writer_stopped() {
            tracing::debug!(%session, %error, ?delay, "{what}; persistence writer stopped");
        } else if log_attempt(attempts, delay) {
            tracing::error!(%session, %error, attempts, ?delay, "{what}");
        }
        delay
    }

    /// A commit (`commit`) or a read worked: ends the outage `retry_delay` was counting, if any
    /// (a read does not end an outage in which a commit failed, `Outage::worked`).
    fn storage_back(&mut self, commit: bool) {
        if let Some(failed_attempts) = self.outage.worked(commit) {
            tracing::info!(session = %self.state.session_id, failed_attempts, "storage answering again");
        }
    }

    /// 250 ms doubling with each consecutive failure that is not `Unavailable`/`Recovering`, up
    /// to 4 s.
    fn backoff(&self) -> Duration {
        let exponent = self.failures.saturating_sub(1).min(4);
        Duration::from_millis(STORAGE_RETRY_MS << exponent).min(MAX_RETRY_DELAY)
    }

    /// Re-dispatches what the lost completions were the outcome of (`recover_for`).
    fn relaunch_lost(&mut self) {
        let lost = std::mem::take(&mut self.lost);
        let ctx = Ctx {
            now_ms: self.deps.clock.now_ms(),
            ids: &*self.deps.ids,
            tool_deadline_ms: self.deps.config.tool_deadline_ms,
        };
        let mut effects = Vec::new();
        for input in &lost {
            effects.extend(persistence::recover_for(&self.state, input, &ctx));
        }
        let attempts = lost
            .iter()
            .filter_map(|input| self.relaunches.get(&LostKey::of(input)?).copied())
            .max()
            .unwrap_or(1);
        if log_attempt(attempts, self.backoff()) {
            tracing::info!(session = %self.state.session_id, lost = lost.len(), effects = effects.len(), attempts, "re-dispatching lost completions");
        }
        self.dispatch_all(effects);
    }

    /// Adopts a re-read journal state: the events this actor never published go to the
    /// subscribers, and the effects of those transitions that are not running yet are dispatched.
    fn absorb(&mut self, resynced: Resynced) {
        if !resynced.gap.is_empty() {
            tracing::info!(
                session = %self.state.session_id,
                from = self.state.last_seq,
                to = resynced.state.last_seq,
                effects = resynced.effects.len(),
                "adopting journal events this actor did not commit"
            );
        }
        let had_intent = resynced
            .gap
            .iter()
            .any(|e| matches!(e.event, SessionEvent::ToolCallIntended { .. }));
        self.adopt(resynced.state, resynced.text);
        self.note_cancels(&resynced.gap);
        for event in resynced.gap {
            let _ = self.events.send(SessionItem::Event(event));
        }
        if had_intent
            && resynced
                .effects
                .iter()
                .any(|e| matches!(e, Effect::ExecuteTool { .. }))
        {
            xt_failpoint::hit(FP_AFTER_INTENT_COMMIT);
        }
        self.dispatch_all(resynced.effects);
    }

    /// A new confirmed state. Inbox entries still waiting in `work` were chosen for the old
    /// phase: they are dropped (they stay durable in the inbox) and the inbox is read again (m3).
    /// (`feed` hands over one entry per read, but it can still wait here behind an approval or a
    /// cancel queued while the inbox was being read.)
    fn adopt(&mut self, state: SessionState, text: TurnText) {
        let turn = |state: &SessionState| state.turn.as_ref().map(|t| t.turn_id);
        if turn(&self.state) != turn(&state) {
            // The runs and calls of an ended turn cannot come back, also when an adopted journal
            // gap goes from its end straight into the next turn; and a starting turn has its
            // knowledge.
            self.relaunches.clear();
            // A refusal of `CancelScope::Turn` (no turn to cancel) is made between two turns, and
            // must outlive the start of the next one: a repeat then still hears it instead of
            // cancelling that turn. Once a turn ends, the refusals before it are forgotten.
            if self.state.turn.is_some() {
                self.refused_cancels.clear();
            }
        }
        self.state = state;
        self.text = text;
        self.phase.send_replace(self.state.phase);
        self.work.retain(|w| !matches!(w.source, Source::Inbox(_)));
        self.inbox_dirty = true;
        // The reducer may take them on the new state.
        self.refused_inbox.clear();
    }

    /// `Input::Recover` after activation. The reducer only lists effects for it (no event, no
    /// consumed inbox), so it is never committed: its effects are dispatched at once (decision 4),
    /// then the inbox is read.
    fn recover(&mut self, reply: oneshot::Sender<()>) {
        let ctx = Ctx {
            now_ms: self.deps.clock.now_ms(),
            ids: &*self.deps.ids,
            tool_deadline_ms: self.deps.config.tool_deadline_ms,
        };
        match reduce(&self.state, Input::Recover, &ctx) {
            Ok(transition)
                if transition.events.is_empty() && transition.consumed_inbox.is_empty() =>
            {
                self.dispatch_all(transition.effects);
            }
            // Not what the reducer does: if it ever records something for Recover, it is
            // committed before its effects, like any input.
            Ok(_) => self.work.push_front(Work {
                input: Input::Recover,
                source: Source::Internal,
            }),
            Err(error) => {
                tracing::info!(session = %self.state.session_id, %error, "recover produced no work")
            }
        }
        self.inbox_dirty = true;
        let _ = reply.send(());
    }

    fn finish(&mut self, source: Source, result: Result<(), RuntimeError>) {
        match source {
            Source::Api(reply) => {
                if let Some(reply) = reply {
                    let _ = reply.send(result);
                }
            }
            Source::Cancel(request_id) => {
                // Recorded (`note_cancels` already has its id) or refused by the reducer.
                let mut pending = self.cancels.remove(&request_id);
                if let Some(pending) = &mut pending {
                    for reply in pending.waiting.drain(..) {
                        let _ = reply.send(result.clone());
                    }
                }
                if let Some(PendingCancel { scope, .. }) = &pending {
                    match result {
                        // The reducer gives this answer again by itself: nothing to remember.
                        Err(RuntimeError::Rejected(Reject::SessionCancelled)) => {}
                        Err(RuntimeError::Rejected(reject)) => {
                            self.refused_cancels.insert(request_id, (*scope, reject));
                        }
                        _ => {}
                    }
                }
                if self.cancels.is_empty() {
                    let deferred = std::mem::take(&mut self.deferred);
                    self.dispatch_all(deferred);
                }
            }
            Source::Inbox(message_id) => {
                // Only the reducer's refusal on the confirmed state comes here (`start`).
                if let Err(error) = result {
                    tracing::warn!(session = %self.state.session_id, %message_id, %error, "inbox message refused on this state");
                    self.inbox_retries.remove(&message_id);
                    self.refused_inbox.insert(message_id);
                    // Only this entry was taken from its read: the next one is read again.
                    self.inbox_dirty = true;
                }
            }
            Source::Internal => {
                if let Err(error) = result {
                    tracing::debug!(session = %self.state.session_id, %error, "completion discarded");
                }
            }
        }
    }

    /// Answered from memory: the last confirmed state.
    fn snapshot(&self, reply: oneshot::Sender<SessionView>) {
        let _ = reply.send(SessionView {
            state: self.state.clone(),
            last_seq: self.state.last_seq,
        });
    }

    /// Idempotent by `request_id`. A recorded cancel is answered `Ok` at once (also after a
    /// restart: the ids come from the journal), a refused one with its refusal, and a pending one
    /// like its attempt: the failure of the last attempt at once, or the outcome of the attempt in
    /// flight or queued. A repeat never queues a second cancel. A repeat with the other scope is
    /// not one: it is answered `Store(DuplicateKey)` (`scope_reused`) and changes nothing.
    ///
    /// Only the recorded ids survive a restart (they come from the journal): the refusals and the
    /// pending cancels live in this actor's memory, and the refusals only until the turn after
    /// them ends (`adopt`).
    ///
    /// A new cancel closes effect admission and stops the turn's runs now, in memory; the durable
    /// `CancelRequested` follows, ahead of any other durable input.
    fn cancel(&mut self, scope: CancelScope, request_id: String, reply: Reply) {
        if let Some(&recorded) = self.recorded_cancels.get(&request_id) {
            let _ = reply.send(scope_reused(&request_id, recorded, scope));
            return;
        }
        if let Some((refused, reject)) = self.refused_cancels.get(&request_id) {
            let answer = scope_reused(&request_id, *refused, scope)
                .and(Err(RuntimeError::Rejected(reject.clone())));
            let _ = reply.send(answer);
            return;
        }
        if let Some(pending) = self.cancels.get_mut(&request_id) {
            if let Err(error) = scope_reused(&request_id, pending.scope, scope) {
                let _ = reply.send(Err(error));
                return;
            }
            match &pending.failed {
                Some(error) => {
                    let _ = reply.send(Err(error.clone()));
                }
                None => pending.waiting.push(reply),
            }
            return;
        }
        self.cancels.insert(
            request_id.clone(),
            PendingCancel {
                scope,
                waiting: vec![reply],
                refused: 0,
                failed: None,
            },
        );
        for run_id in persistence::active_runs(&self.state) {
            self.supervisor.cancel_run(run_id);
        }
        self.work.push_front(Work {
            input: Input::Cancel {
                scope,
                request_id: request_id.clone(),
            },
            source: Source::Cancel(request_id),
        });
    }

    /// Queue messages start a turn only when the session is idle and no turn is starting; steer
    /// messages go in as soon as a turn is running. Inbox entries stay durable until consumed.
    /// One entry per read: its commit adopts a new state, which reads the inbox again for the next
    /// one (an entry picked with it would be dropped by `adopt` anyway, having been chosen for the
    /// old phase), and a refused entry reads it again too (`finish`).
    /// A full page with nothing to deliver (queue messages behind a turn, refused entries) is read
    /// again with twice the limit, so a later steer is never stuck behind them (m2). The retry
    /// count of an entry that is no longer the one delivered is dropped.
    fn feed(&mut self, limit: u32, entries: Vec<PendingInbox>) {
        let phase = self.state.phase;
        let idle = matches!(phase, Phase::Idle | Phase::NeedsInput);
        if phase == Phase::Cancelled || (idle && !self.state.queued.is_empty()) {
            self.inbox_retries.clear();
            return;
        }
        let full = entries.len() >= limit as usize;
        if entries.len() < INBOX_PAGE as usize {
            self.inbox_limit = INBOX_PAGE;
        }
        let next = entries.into_iter().find(|entry| {
            !self.refused_inbox.contains(&entry.message_id)
                && (idle || entry.mode == MessageMode::Steer)
        });
        self.inbox_retries
            .retain(|message_id, _| next.as_ref().map(|e| e.message_id) == Some(*message_id));
        if let Some(entry) = next {
            let input = Input::InboxMessage {
                message_id: entry.message_id,
                mode: entry.mode,
                text: entry.text,
            };
            self.work.push_back(Work {
                input,
                source: Source::Inbox(entry.message_id),
            });
            self.inbox_limit = INBOX_PAGE;
        } else if full {
            self.inbox_limit = limit.saturating_mul(2);
            self.inbox_dirty = true;
        }
    }

    fn dispatch_all(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            if !self.cancels.is_empty() && !matches!(effect, Effect::CancelRun { .. }) {
                self.deferred.push(effect);
                continue;
            }
            let pins = self.pins_for(&effect);
            self.supervisor.dispatch(effect, pins);
        }
    }

    fn pins_for(&self, effect: &Effect) -> Vec<KnowledgePin> {
        match effect {
            Effect::RequestDecision { request, .. } => self
                .state
                .turn
                .as_ref()
                .filter(|t| t.turn_id == request.turn_id)
                .map(|t| t.pins.clone())
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }
}

/// The longest delay between two storage attempts (`SessionActor::backoff`).
const MAX_RETRY_DELAY: Duration = Duration::from_millis(STORAGE_RETRY_MS << 4);

/// Whether the `attempt`-th storage failure in a row (from 1), followed by `delay`, is logged: the
/// first, every tenth, and every one once the delay is the longest (at most one line per 4 s).
fn log_attempt(attempt: u32, delay: Duration) -> bool {
    attempt == 1 || attempt.is_multiple_of(10) || delay >= MAX_RETRY_DELAY
}

/// A cancel `request_id` already used with scope `used`, asked again with `asked`: `Ok` for the
/// same scope (a repeat), `Store(DuplicateKey)` for the other. No `Reject` fits (the id is a
/// runtime key, not reducer state), and the answer is final: nothing is queued, the cancel under
/// that id stays what it was.
fn scope_reused(
    request_id: &str,
    used: CancelScope,
    asked: CancelScope,
) -> Result<(), RuntimeError> {
    if used == asked {
        return Ok(());
    }
    Err(RuntimeError::Store(StoreError::DuplicateKey(format!(
        "cancel request id {request_id:?} already used with scope {used:?}, not {asked:?}"
    ))))
}

/// Storage errors that do not depend on the input (the real store's `Unavailable`, `Recovering`
/// and `Io`: write timeouts, resource limits, read-only or locked files, a stopped writer): the
/// input stays pending and is tried again (I1), after `retry_delay`.
fn transient(error: &StoreError) -> bool {
    unavailable(error) || matches!(error, StoreError::Io(_))
}

/// The store says it cannot serve now and will again: retried at the fixed 250 ms.
fn unavailable(error: &StoreError) -> bool {
    matches!(error, StoreError::Unavailable | StoreError::Recovering(_))
}

async fn wait_io(io: &mut Option<IoFuture>) -> IoDone {
    match io {
        Some(fut) => fut.await,
        None => std::future::pending().await,
    }
}

async fn wait_sleep(sleep: &mut Option<Pin<Box<Sleep>>>) {
    match sleep {
        Some(s) => s.await,
        None => std::future::pending().await,
    }
}

async fn wait_notified(notified: &mut Option<Pin<Box<OwnedNotified>>>) {
    match notified {
        Some(n) => n.await,
        None => std::future::pending().await,
    }
}
