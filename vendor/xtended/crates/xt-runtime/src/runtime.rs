//! Runtime: the public face of the loop (index §4.7).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};

use futures::StreamExt;
use futures::stream::BoxStream;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{OnceCell, broadcast, oneshot};
use tokio::task::JoinHandle;
use xt_domain::approval::ApprovalRequest;
use xt_domain::event::{CancelScope, MessageMode, Phase, SessionEvent};
use xt_domain::ids::{Clock, EventId, IdSource, MessageId, SessionId};
use xt_domain::knowledge::KnowledgeStatus;
use xt_domain::ports::{
    Admitted, DeltaEvent, GenerationPort, InboxAdmission, KnowledgeSource, NewEvent, NewSession,
    SessionRecord, SessionStore, StoreError, StoredEvent,
};
use xt_domain::reducer::Reject;
use xt_domain::session::SessionState;

use crate::config::{JOURNAL_PAGE, RuntimeConfig};
use crate::decision::DecisionEngine;
use crate::persistence::{self, PersistenceActor};
use crate::session_actor::{self, ActorHandle, Control, Deps, Normal};
use crate::sim::SimWorkspace;
use crate::wake::WakeRouter;

/// Errors of the runtime API.
///
/// Storage errors map the same way on every route (`create_session`, `submit`, `approve`,
/// `cancel`, `snapshot`, `events`, activation and replay): the transient ones, `Unavailable`,
/// `Recovering` and `Io` (write timeouts, resource limits, a stopped writer), are
/// `StorageUnavailable`, and the caller may try again later; `NotFound` is `NotFound`; any other
/// (`Conflict`, `DuplicateKey`, `Invalid`) is `Store` with the store's error. The one `Store`
/// that is not the store's: `Runtime::start` reports a sim workspace it cannot open as
/// `Store(Invalid)`, a configuration error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuntimeError {
    #[error("session not found")]
    NotFound,
    #[error("no active persona")]
    NoActivePersona,
    #[error("storage unavailable")]
    StorageUnavailable,
    #[error("busy")]
    Busy,
    #[error("rejected: {0}")]
    Rejected(xt_domain::reducer::Reject),
    #[error("store: {0}")]
    Store(xt_domain::ports::StoreError),
    #[error("runtime closed")]
    Closed,
}

impl From<StoreError> for RuntimeError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Unavailable | StoreError::Recovering(_) | StoreError::Io(_) => {
                RuntimeError::StorageUnavailable
            }
            StoreError::NotFound => RuntimeError::NotFound,
            other => RuntimeError::Store(other),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionView {
    pub state: SessionState,
    pub last_seq: u64,
}

/// What the live channel of a session carries: committed events and ephemeral deltas, in
/// arrival order (S2a index §4.6). Deltas are never journaled.
// The shape is the contract of index §4.6; boxing the event would change the public type, and
// each item is cloned once per subscriber anyway.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionItem {
    Event(StoredEvent),
    Delta(DeltaEvent),
}

struct ActorEntry {
    handle: ActorHandle,
    /// Taken by whoever stops the actor (shutdown, or the next use after it died).
    join: StdMutex<Option<JoinHandle<()>>>,
}

impl ActorEntry {
    fn take_join(&self) -> Option<JoinHandle<()>> {
        self.join
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

/// A session's actor, or its activation in progress. `OnceCell` runs one activation at a time
/// per session (never two actors for a session); a failed one leaves the cell empty for the
/// next use. The activation runs in a task of its own (`Shared::actor_with`), so a caller that
/// gives up never drops it half-way.
type Slot = Arc<OnceCell<ActorEntry>>;

struct Shared {
    deps: Arc<Deps>,
    /// Held only to look up or replace a slot, never across I/O: a slow activation (session read,
    /// replay, Recover) holds no other session (m1).
    actors: StdMutex<HashMap<SessionId, Slot>>,
    closed: AtomicBool,
}

impl Shared {
    fn store(&self) -> &Arc<dyn SessionStore> {
        self.deps.persistence.store()
    }

    fn actors(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, Slot>> {
        self.actors.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session's slot. `closed` is checked under the lock: once `shutdown` has drained the
    /// map, no new slot is added (m6).
    fn slot(&self, session: SessionId) -> Result<Slot, RuntimeError> {
        let mut actors = self.actors();
        if self.closed.load(Ordering::SeqCst) {
            return Err(RuntimeError::Closed);
        }
        Ok(Arc::clone(actors.entry(session).or_default()))
    }

    /// Removes `slot` if it is still the session's.
    fn forget(&self, session: SessionId, slot: &Slot) {
        let mut actors = self.actors();
        if actors.get(&session).is_some_and(|s| Arc::ptr_eq(s, slot)) {
            actors.remove(&session);
        }
    }

    /// The session's actor, activating it (replay + Recover) when it is not running. An actor
    /// whose task ended (a panic) is noticed here and activated again (m8).
    async fn actor(self: &Arc<Self>, session: SessionId) -> Result<ActorHandle, RuntimeError> {
        self.actor_with(session, None).await
    }

    async fn actor_with(
        self: &Arc<Self>,
        session: SessionId,
        mut record: Option<SessionRecord>,
    ) -> Result<ActorHandle, RuntimeError> {
        // A second round only after finding a dead actor.
        for _ in 0..2 {
            let slot = self.slot(session)?;
            if !slot.initialized() {
                // In a task of its own: dropping this future (a caller that gave up) must not
                // drop an activation whose actor already runs, which the next use would not find
                // and would activate again (two actors for a session).
                let shared = Arc::clone(self);
                let cell = Arc::clone(&slot);
                let record = record.take();
                let activation = tokio::spawn(async move {
                    cell.get_or_try_init(|| shared.activate(session, record))
                        .await
                        .map(|_| ())
                });
                let activated = match activation.await {
                    Ok(activated) => activated,
                    Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
                    Err(_) => Err(RuntimeError::Closed),
                };
                if let Err(error) = activated {
                    if !slot.initialized() {
                        self.forget(session, &slot);
                    }
                    return Err(error);
                }
            }
            let Some(entry) = slot.get() else {
                // Only a failed activation leaves the cell empty, and it answered above.
                return Err(RuntimeError::Closed);
            };
            if self.closed.load(Ordering::SeqCst) {
                // `shutdown` drained this slot and stops its actor.
                return Err(RuntimeError::Closed);
            }
            if !entry.handle.control.is_closed() {
                return Ok(entry.handle.clone());
            }
            self.forget(session, &slot);
            if let Some(join) = entry.take_join() {
                match join.await {
                    Err(error) if error.is_panic() => {
                        tracing::error!(%session, %error, "session actor panicked; activating it again")
                    }
                    _ => tracing::error!(%session, "session actor stopped; activating it again"),
                }
            }
        }
        Err(RuntimeError::Closed)
    }

    async fn activate(
        &self,
        session: SessionId,
        record: Option<SessionRecord>,
    ) -> Result<ActorEntry, RuntimeError> {
        // An activation that got its slot before `shutdown` drained the map, but runs after
        // `shutdown` went past that slot, would leave an actor nobody stops.
        if self.closed.load(Ordering::SeqCst) {
            return Err(RuntimeError::Closed);
        }
        let record = match record {
            Some(record) => record,
            None => self
                .store()
                .session(session)
                .await?
                .ok_or(RuntimeError::NotFound)?,
        };
        let replayed =
            persistence::load(&**self.store(), record.session_id, record.agent_id).await?;
        let (handle, join) = session_actor::spawn(Arc::clone(&self.deps), replayed);
        let (reply, recovered) = oneshot::channel();
        handle
            .normal
            .send(Normal::Recover { reply })
            .await
            .map_err(|_| RuntimeError::Closed)?;
        recovered.await.map_err(|_| RuntimeError::Closed)?;
        Ok(ActorEntry {
            handle,
            join: StdMutex::new(Some(join)),
        })
    }
}

pub struct Runtime {
    shared: Arc<Shared>,
    persistence_task: JoinHandle<()>,
}

impl Runtime {
    /// Recovers every open session (replay + Input::Recover) before returning. A session that
    /// cannot be activated is logged and skipped: it is activated on its first use (m7).
    ///
    /// A sim workspace that cannot be opened is a configuration error: `Store(Invalid)` with the
    /// path and the cause, never `StorageUnavailable` (retrying does not help).
    pub async fn start(
        config: RuntimeConfig,
        store: Arc<dyn SessionStore>,
        knowledge: Arc<dyn KnowledgeSource>,
        provider: Arc<dyn GenerationPort>,
        ids: Arc<dyn IdSource>,
        clock: Arc<dyn Clock>,
    ) -> Result<Runtime, RuntimeError> {
        let sim = SimWorkspace::open(&config.sim_workspace).map_err(|e| {
            RuntimeError::Store(StoreError::Invalid(format!(
                "sim workspace {}: {e}",
                config.sim_workspace.display()
            )))
        })?;
        let (persistence, persistence_task) = PersistenceActor::spawn(
            Arc::clone(&store),
            Arc::clone(&ids),
            Arc::clone(&clock),
            config.tool_deadline_ms,
        );
        let engine = Arc::new(DecisionEngine::new(
            Arc::clone(&knowledge),
            provider,
            config.decision_deadline_ms,
        ));
        let deps = Arc::new(Deps {
            config,
            persistence,
            knowledge,
            engine,
            sim: Arc::new(sim),
            wake: WakeRouter::new(),
            ids,
            clock,
        });
        let shared = Arc::new(Shared {
            deps,
            actors: StdMutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
        });
        let runtime = Runtime {
            shared,
            persistence_task,
        };
        let open = store.open_sessions().await?;
        for record in open {
            let session = record.session_id;
            if let Err(error) = runtime.shared.actor_with(session, Some(record)).await {
                tracing::error!(%session, %error, "open session not recovered at start; it is activated on first use");
            }
        }
        Ok(runtime)
    }

    /// NoActivePersona when the knowledge status is `no_persona`. A `degraded` knowledge still
    /// creates the session (decision 13): its turns fail with `storage_key_conflict`, and the API
    /// answers 503 `knowledge_degraded` before calling this (plan 06).
    ///
    /// Once the store has the session, this answers its id: a failed activation only means the
    /// session is activated on first use (decision 11), so the caller never retries a session
    /// that exists. A create answered `Unavailable`/`Recovering`/`Io` is checked by reading the
    /// session back under the id this call chose. Not idempotent across calls (m5): a caller that
    /// retries after losing the answer creates another session, since the index §4.7 signature
    /// takes no idempotency key.
    pub async fn create_session(&self) -> Result<SessionId, RuntimeError> {
        let deps = &self.shared.deps;
        let set = deps.knowledge.active_set().await?;
        if set.status() == KnowledgeStatus::NoPersona {
            return Err(RuntimeError::NoActivePersona);
        }
        let session_id = SessionId::generate(&*deps.ids);
        let now = deps.clock.now_ms();
        let agent_id = deps.config.agent.clone();
        let first = NewEvent {
            event_id: EventId::generate(&*deps.ids),
            occurred_at_ms: now,
            event: SessionEvent::SessionCreated {
                session_id,
                agent_id: agent_id.clone(),
                created_at_ms: now,
            },
        };
        let store = self.shared.store();
        let created = store
            .create_session(
                NewSession {
                    session_id,
                    agent_id,
                    created_at_ms: now,
                },
                first,
            )
            .await;
        let record = match created {
            Ok(record) => record,
            Err(
                error @ (StoreError::Unavailable | StoreError::Recovering(_) | StoreError::Io(_)),
            ) => match store.session(session_id).await {
                Ok(Some(record)) => record,
                _ => return Err(error.into()),
            },
            Err(error) => return Err(error.into()),
        };
        match self.shared.actor_with(session_id, Some(record)).await {
            Ok(_) => {}
            Err(RuntimeError::Closed) => return Err(RuntimeError::Closed),
            Err(error) => {
                tracing::warn!(session = %session_id, %error, "new session not activated yet; it is activated on first use")
            }
        }
        Ok(session_id)
    }

    /// Durable admission (idempotent on the key), then a wake-up for the session's actor.
    pub async fn submit(
        &self,
        session: SessionId,
        idempotency_key: String,
        mode: MessageMode,
        text: String,
    ) -> Result<Admitted, RuntimeError> {
        let handle = self.shared.actor(session).await?;
        if *handle.phase.borrow() == Phase::Cancelled {
            return Err(RuntimeError::Rejected(Reject::SessionCancelled));
        }
        let deps = &self.shared.deps;
        let admission = InboxAdmission {
            session_id: session,
            message_id: MessageId::generate(&*deps.ids),
            idempotency_key,
            mode,
            text,
            received_at_ms: deps.clock.now_ms(),
        };
        let admitted = self.shared.store().admit(admission).await?;
        deps.wake.wake(session);
        Ok(admitted)
    }

    /// Records the approval and executes the plan. `StorageUnavailable` leaves the outcome
    /// unknown: the approval may have been recorded and its plan executed before the storage
    /// failed (it is never retried behind the caller's back, decision 6). Check `snapshot` before
    /// approving again: a recorded approval moved the session past `AwaitingApproval`, and the same
    /// plan revision is then refused. `snapshot` shows the confirmed state only: while the outcome
    /// is still unknown to the session (the storage cannot be read either), it can still show
    /// `AwaitingApproval`, so a refusal of the repeated approval is the answer to trust.
    pub async fn approve(
        &self,
        session: SessionId,
        request: ApprovalRequest,
    ) -> Result<(), RuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.control(session, Control::Approve { request, reply })
            .await?;
        rx.await.map_err(|_| RuntimeError::Closed)?
    }

    /// Cancels the turn or the session, idempotent by `request_id`. The actor stops the turn's
    /// runs at once, in memory, and holds every new effect until `CancelRequested` is recorded.
    ///
    /// `Ok` means the cancel is recorded in the journal. Repeating a cancel with the same
    /// `request_id` is safe, and it is how the caller confirms it: a recorded one is answered `Ok`
    /// without a second cancel (also after a restart: the ids come from the journal), and one still
    /// pending is never queued twice. So `CancelScope::Turn`, which names no turn, never ends the
    /// next turn because of a repeat.
    ///
    /// - `StorageUnavailable` (`Unavailable`, `Recovering`, `Io`) or `Store` (a logical store
    ///   error): not recorded yet. The cancel stays pending and is retried (before anything else of
    ///   the session moves); repeat it with the same `request_id` until it is answered `Ok`. A
    ///   pending cancel lives in memory: if the runtime restarts first, the repeat records it then.
    ///   A `Store(..)` that persists (the storage refusing this commit for a logical reason) is not
    ///   resolved by repeating: the way out is a cancel with another `request_id` (a
    ///   `CancelScope::Session` one ends everything), or restarting the runtime, which drops the
    ///   pending cancel.
    /// - `Store(DuplicateKey)` for a `request_id` already used with the other scope (recorded,
    ///   pending or refused): it is not a repeat, and nothing is queued; the cancel under that id
    ///   stays what it was. Use a new `request_id`.
    /// - `Rejected`: no cancel exists, and repeats hear the same. `WrongPhase` means there is no
    ///   turn to cancel, also when the turn ended before a pending cancel could be recorded; the
    ///   outcome in the turn's `TurnFinished` says how it ended.
    ///
    /// Only the recorded cancels survive a restart (their ids come from the journal). The refusals
    /// and the pending cancels live in the session's memory: after a restart, a repeat of a
    /// refused cancel is reduced again on the current state, and so is a repeat of a pending one.
    /// The refusals are also forgotten once the turn after them ends, so a repeat should not
    /// outlive the next turn.
    /// - `NotFound`, `Busy`, `Closed`: the cancel did not reach the session (`Closed` also when the
    ///   runtime stopped with it pending); repeat it.
    pub async fn cancel(
        &self,
        session: SessionId,
        scope: CancelScope,
        request_id: String,
    ) -> Result<(), RuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.control(
            session,
            Control::Cancel {
                scope,
                request_id,
                reply,
            },
        )
        .await?;
        rx.await.map_err(|_| RuntimeError::Closed)?
    }

    /// Answered from the actor's memory, even while a commit or a decision is pending.
    pub async fn snapshot(&self, session: SessionId) -> Result<SessionView, RuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.control(session, Control::Snapshot { reply }).await?;
        rx.await.map_err(|_| RuntimeError::Closed)
    }

    /// Durable events after `after_seq` (journal replay) followed by live events; resyncs from the
    /// journal on lag, and follows the actor activated after the previous one died. The S1
    /// behavior: the deltas that share the live channel never come out here.
    pub fn events(
        &self,
        session: SessionId,
        after_seq: u64,
    ) -> BoxStream<'static, Result<StoredEvent, RuntimeError>> {
        self.items(session, after_seq, false)
            .filter_map(|item| {
                futures::future::ready(match item {
                    Ok(SessionItem::Event(event)) => Some(Ok(event)),
                    Ok(SessionItem::Delta(_)) => None,
                    Err(error) => Some(Err(error)),
                })
            })
            .boxed()
    }

    /// Journal replay after `after_seq` (events only), then live items (events and deltas). Deltas
    /// lost to lag or emitted before the subscription are never replayed; a lag resyncs the events
    /// from the journal. After every journal read the deltas still in the channel are dropped until
    /// the next live event, so a step's deltas never come after its decision event.
    pub fn stream(
        &self,
        session: SessionId,
        after_seq: u64,
    ) -> BoxStream<'static, Result<SessionItem, RuntimeError>> {
        self.items(session, after_seq, true)
    }

    fn items(
        &self,
        session: SessionId,
        after_seq: u64,
        deltas: bool,
    ) -> BoxStream<'static, Result<SessionItem, RuntimeError>> {
        let cursor = ItemCursor {
            shared: Arc::clone(&self.shared),
            session,
            last: after_seq,
            buffer: VecDeque::new(),
            live: None,
            deltas,
            stale: false,
            done: false,
        };
        futures::stream::unfold(cursor, ItemCursor::next).boxed()
    }

    pub async fn shutdown(self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        let slots: Vec<Slot> = self.shared.actors().drain().map(|(_, slot)| slot).collect();
        for slot in slots {
            // Waits for an activation in progress; an empty slot has no actor to stop.
            let Ok(entry) = slot
                .get_or_try_init(|| async { Err::<ActorEntry, ()>(()) })
                .await
            else {
                continue;
            };
            let (reply, done) = oneshot::channel();
            if entry
                .handle
                .control
                .send(Control::Shutdown { reply })
                .await
                .is_ok()
            {
                let _ = done.await;
            }
            if let Some(join) = entry.take_join() {
                let _ = join.await;
            }
        }
        self.persistence_task.abort();
        let _ = self.persistence_task.await;
    }

    async fn control(&self, session: SessionId, msg: Control) -> Result<(), RuntimeError> {
        let handle = self.shared.actor(session).await?;
        match handle.control.try_send(msg) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(RuntimeError::Busy),
            // The actor ended right after the lookup: the next lookup activates it again.
            Err(TrySendError::Closed(msg)) => self
                .shared
                .actor(session)
                .await?
                .control
                .try_send(msg)
                .map_err(|e| match e {
                    TrySendError::Full(_) => RuntimeError::Busy,
                    TrySendError::Closed(_) => RuntimeError::Closed,
                }),
        }
    }
}

struct ItemCursor {
    shared: Arc<Shared>,
    session: SessionId,
    last: u64,
    buffer: VecDeque<StoredEvent>,
    live: Option<broadcast::Receiver<SessionItem>>,
    /// Deltas are yielded (`stream`) or skipped (`events`).
    deltas: bool,
    /// Set by every journal read: the deltas still in the channel may be older than the events
    /// just read, so they are dropped until the next live event arrives in order.
    stale: bool,
    done: bool,
}

impl ItemCursor {
    async fn next(mut self) -> Option<(Result<SessionItem, RuntimeError>, Self)> {
        loop {
            if self.done {
                return None;
            }
            if let Some(event) = self.buffer.pop_front() {
                self.last = event.seq;
                return Some((Ok(SessionItem::Event(event)), self));
            }
            if self.live.is_none() {
                match self.shared.actor(self.session).await {
                    // Subscribe before reading the journal so nothing falls in between.
                    Ok(handle) => self.live = Some(handle.events.subscribe()),
                    Err(error) => return self.fail(error),
                }
                if let Err(error) = self.catch_up().await {
                    return self.fail(error);
                }
                continue;
            }
            let received = match self.live.as_mut() {
                Some(live) => live.recv().await,
                None => continue,
            };
            match received {
                Ok(SessionItem::Delta(delta)) => {
                    if self.deltas && !self.stale {
                        return Some((Ok(SessionItem::Delta(delta)), self));
                    }
                }
                Ok(SessionItem::Event(event)) if event.seq <= self.last => continue,
                Ok(SessionItem::Event(event)) if event.seq == self.last + 1 => {
                    self.stale = false;
                    self.last = event.seq;
                    return Some((Ok(SessionItem::Event(event)), self));
                }
                Ok(SessionItem::Event(_)) | Err(RecvError::Lagged(_)) => {
                    if let Err(error) = self.catch_up().await {
                        return self.fail(error);
                    }
                }
                // Every sender is gone: the runtime closed, or the actor died and the next use
                // activated another one. The stream subscribes to the new actor and reads the
                // journal from `last`, so no event is lost or repeated in between.
                Err(RecvError::Closed) => {
                    if self.shared.closed.load(Ordering::SeqCst) {
                        return None;
                    }
                    self.live = None;
                }
            }
        }
    }

    /// Reads the journal after `last` into the buffer; the deltas in the channel become stale.
    async fn catch_up(&mut self) -> Result<(), RuntimeError> {
        self.stale = true;
        let mut after = self.buffer.back().map_or(self.last, |e| e.seq);
        loop {
            let page = self
                .shared
                .store()
                .events_after(self.session, after, JOURNAL_PAGE)
                .await?;
            let full = page.len() == JOURNAL_PAGE as usize;
            if let Some(last) = page.last() {
                after = last.seq;
            }
            self.buffer.extend(page);
            if !full {
                return Ok(());
            }
        }
    }

    fn fail(mut self, error: RuntimeError) -> Option<(Result<SessionItem, RuntimeError>, Self)> {
        self.done = true;
        Some((Err(error), self))
    }
}
