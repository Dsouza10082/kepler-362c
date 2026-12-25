//! EffectSupervisor (SPEC §2.2): runs effects outside the actor, with deadlines, a per-session
//! tool semaphore and cancellation by `run_id`. Completions go back to the session's mailbox.
//!
//! **`TimedOut` and `Cancelled` stop the wait, not the tool.** Once a tool is inside
//! `spawn_blocking` it cannot be interrupted: on a deadline or a cancel the supervisor reports
//! `ToolResult::TimedOut`/`Cancelled` at once, and the blocking work goes on. For `sim.write` this
//! means a `TimedOut` or `Cancelled` write may still be written afterwards: the file is replaced
//! and the ledger records the `call_id` as usual, so a later execution of the same call finds it
//! in the ledger, and the next plan recaptures the preimages from the file as it is. The tool's
//! semaphore slot is held until the blocking work really ends, so there are never more than
//! `max_tools` tools running.
//!
//! **Panics.** Every task catches its own panic, logs it with `tracing::error!` and sends the
//! failure the reducer understands: `KnowledgeFailed` (`LoadKnowledge`), `DecisionCompleted` with
//! `ProviderFailure { kind: Unavailable, reason: "decision_failed" }` (`RequestDecision`: pinned
//! read or provider; the panic message goes only to the log) and
//! `ToolResult::Failed` (`ExecuteTool`). A failed preimage capture has no such input (the reducer
//! refuses `DecisionCompleted` while the plan is pending): it is only logged, and the turn stays in
//! `Planning` until it is cancelled.

use std::any::Any;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use tokio::sync::{Semaphore, broadcast, mpsc, oneshot};
use tokio::task::{JoinError, JoinSet};
use tokio_util::sync::CancellationToken;
use xt_domain::event::ToolResult;
use xt_domain::ids::{CallId, RunId, TurnId};
use xt_domain::knowledge::KnowledgePin;
use xt_domain::plan::SimTool;
use xt_domain::ports::{FailureKind, KnowledgeSource, ProviderFailure, StoreError};
use xt_domain::reducer::{Effect, Input, reasons};

use crate::decision::{DecisionEngine, delta_sink};
use crate::runtime::SessionItem;
use crate::session_actor::Control;
use crate::sim::SimWorkspace;

/// Hit after `sim.write` returned `Written` (ledger already fsync'd) and before the completion is sent.
pub const FP_AFTER_EFFECT: &str = "runtime.after_effect";

pub(crate) struct EffectSupervisor {
    sim: Arc<SimWorkspace>,
    knowledge: Arc<dyn KnowledgeSource>,
    engine: Arc<DecisionEngine>,
    tools: Arc<Semaphore>,
    results: mpsc::Sender<Input>,
    /// The session's live channel: each decision gets a DeltaSink over it (S2a index §4.6).
    live: broadcast::Sender<SessionItem>,
    managed_activity: Option<mpsc::WeakSender<Control>>,
    root: CancellationToken,
    /// Token of every run with a live task, and how many of its tasks are live (a run is
    /// dispatched once, but nothing here relies on it). The entry goes when the last task ends
    /// (each task returns its `RunId`) or when the run is cancelled.
    runs: HashMap<RunId, (CancellationToken, usize)>,
    /// Admission is closed for these runs. The set is kept per turn: `cancelled` for the turn of
    /// the last `LoadKnowledge`/`RequestDecision` dispatched, `cancelled_before` for the turn
    /// before it, and older entries are dropped. The reducer forgets every run of a turn at its
    /// `TurnFinished`, and the actor dispatches effects in commit order (the ones it holds back
    /// while a cancel commits keep their order too), so no effect of a turn comes after the first
    /// effect of the turn after the next one: one turn of margin is kept anyway.
    cancelled: HashSet<RunId>,
    cancelled_before: HashSet<RunId>,
    turn: Option<TurnId>,
    tasks: JoinSet<Option<RunId>>,
}

impl EffectSupervisor {
    pub(crate) fn new(
        sim: Arc<SimWorkspace>,
        knowledge: Arc<dyn KnowledgeSource>,
        engine: Arc<DecisionEngine>,
        max_tools: usize,
        results: mpsc::Sender<Input>,
        live: broadcast::Sender<SessionItem>,
    ) -> Self {
        Self {
            sim,
            knowledge,
            engine,
            tools: Arc::new(Semaphore::new(max_tools)),
            results,
            live,
            managed_activity: None,
            root: CancellationToken::new(),
            runs: HashMap::new(),
            cancelled: HashSet::new(),
            cancelled_before: HashSet::new(),
            turn: None,
            tasks: JoinSet::new(),
        }
    }

    pub(crate) fn with_managed_activity(mut self, sender: mpsc::WeakSender<Control>) -> Self {
        self.managed_activity = Some(sender);
        self
    }

    /// Starts `effect`. `pins` are the active turn's pins (used by `RequestDecision`).
    pub(crate) fn dispatch(&mut self, effect: Effect, pins: Vec<KnowledgePin>) {
        self.reap();
        let results = self.results.clone();
        match effect {
            Effect::LoadKnowledge { turn_id } => {
                self.enter_turn(turn_id);
                let knowledge = Arc::clone(&self.knowledge);
                self.tasks.spawn(async move {
                    // Pins only (no content); the reducer reads the status and the snapshot.
                    let read = AssertUnwindSafe(knowledge.active_set()).catch_unwind();
                    let input = match read.await {
                        Ok(Ok(set)) => Input::KnowledgeLoaded {
                            turn_id,
                            knowledge: set,
                        },
                        Ok(Err(e)) => Input::KnowledgeFailed {
                            turn_id,
                            error: e.to_string(),
                        },
                        Err(panic) => {
                            let error =
                                format!("knowledge read panicked: {}", panic_message(&*panic));
                            tracing::error!(%turn_id, %error, "LoadKnowledge task panicked");
                            Input::KnowledgeFailed { turn_id, error }
                        }
                    };
                    let _ = results.send(input).await;
                    None
                });
            }
            Effect::RequestDecision { run_id, request } => {
                self.enter_turn(request.turn_id);
                if self.is_cancelled(run_id) {
                    return;
                }
                let token = self.token(run_id);
                let engine = Arc::clone(&self.engine);
                let mut deltas = delta_sink(self.live.clone());
                if let Some(sender) = self.managed_activity.clone() {
                    let turn_id = request.turn_id;
                    deltas = deltas.with_managed_activity(move |activity| {
                        let sender = sender.clone();
                        Box::pin(async move {
                            let sender = sender.upgrade().ok_or(StoreError::Unavailable)?;
                            let (reply, result) = oneshot::channel();
                            sender
                                .send(Control::RecordManagedToolActivity {
                                    turn_id,
                                    run_id,
                                    activity,
                                    reply,
                                })
                                .await
                                .map_err(|_| StoreError::Unavailable)?;
                            result
                                .await
                                .map_err(|_| StoreError::Unavailable)?
                                .map_err(|_| StoreError::Unavailable)
                        })
                    });
                }
                self.tasks.spawn(async move {
                    let decide =
                        AssertUnwindSafe(engine.run_with_sink(run_id, request, &pins, deltas)).catch_unwind();
                    tokio::select! {
                        biased;
                        _ = token.cancelled() => {}
                        outcome = decide => {
                            let input = outcome.unwrap_or_else(|panic| {
                                let error = format!("decision task panicked: {}", panic_message(&*panic));
                                tracing::error!(%run_id, %error, "RequestDecision task panicked");
                                Input::DecisionCompleted {
                                    run_id,
                                    result: Err(ProviderFailure::new(FailureKind::Unavailable, reasons::DECISION_FAILED)),
                                }
                            });
                            let _ = results.send(input).await;
                        }
                    }
                    Some(run_id)
                });
            }
            Effect::RecoverManagedTools {
                run_id,
                turn_id,
                activities,
            } => {
                self.enter_turn(turn_id);
                if self.is_cancelled(run_id) {
                    return;
                }
                let token = self.token(run_id);
                let engine = Arc::clone(&self.engine);
                self.tasks.spawn(async move {
                    let recovery = AssertUnwindSafe(engine.recover_managed_tools(activities)).catch_unwind();
                    tokio::select! {
                        biased;
                        _ = token.cancelled() => {}
                        outcome = recovery => {
                            let activities = outcome.unwrap_or_else(|_| {
                                tracing::error!(%run_id, "managed tool recovery panicked");
                                Vec::new()
                            });
                            let _ = results.send(Input::ManagedToolRecoveryCompleted { run_id, activities }).await;
                        }
                    }
                    Some(run_id)
                });
            }
            Effect::CapturePreimages { run_id, paths } => {
                if self.is_cancelled(run_id) {
                    return;
                }
                let token = self.token(run_id);
                let sim = Arc::clone(&self.sim);
                self.tasks.spawn(async move {
                    if token.is_cancelled() {
                        return Some(run_id);
                    }
                    let capture = tokio::task::spawn_blocking(move || {
                        paths.into_iter().map(|p| { let sha = sim.preimage(&p); (p, sha) }).collect::<BTreeMap<_, _>>()
                    });
                    tokio::select! {
                        biased;
                        _ = token.cancelled() => {}
                        captured = capture => match captured {
                            Ok(preimages) => { let _ = results.send(Input::PreimagesCaptured { run_id, preimages }).await; }
                            // No reducer input reports a failed capture (`DecisionCompleted` is
                            // refused while the plan is pending), so nothing is sent: the turn
                            // stays in Planning until it is cancelled. `SimWorkspace::preimage`
                            // maps every I/O error to `ABSENT` and does not panic by itself.
                            Err(e) => tracing::error!(%run_id, error = %e, "preimage capture task failed; the turn waits for a cancel"),
                        }
                    }
                    Some(run_id)
                });
            }
            // `TimedOut`/`Cancelled` do not mean "not written" (see the module docs).
            Effect::ExecuteTool {
                call_id,
                run_id,
                tool,
                path,
                content,
                expected_preimage,
                contains,
                deadline_ms,
            } => {
                if self.is_cancelled(run_id) {
                    self.tasks.spawn(async move {
                        let _ = results
                            .send(Input::ToolCompleted {
                                call_id,
                                result: ToolResult::Cancelled,
                            })
                            .await;
                        None
                    });
                    return;
                }
                let token = self.token(run_id);
                let call = ToolCall {
                    sim: Arc::clone(&self.sim),
                    tools: Arc::clone(&self.tools),
                    call_id,
                    tool,
                    path,
                    content,
                    expected_preimage,
                    contains,
                    deadline_ms,
                };
                self.tasks.spawn(async move {
                    let run = AssertUnwindSafe(call.run(&token)).catch_unwind();
                    let result = tokio::select! {
                        biased;
                        _ = token.cancelled() => ToolResult::Cancelled,
                        outcome = run => outcome.unwrap_or_else(|panic| {
                            let error = format!("tool task panicked: {}", panic_message(&*panic));
                            tracing::error!(%call_id, %error, "ExecuteTool task panicked");
                            ToolResult::Failed { error }
                        }),
                    };
                    let _ = results.send(Input::ToolCompleted { call_id, result }).await;
                    Some(run_id)
                });
            }
            Effect::CancelRun { run_id } => self.cancel_run(run_id),
        }
    }

    /// Closes admission for `run_id` and cancels whatever of it is running. Idempotent.
    pub(crate) fn cancel_run(&mut self, run_id: RunId) {
        self.reap();
        self.cancelled.insert(run_id);
        if let Some((token, _)) = self.runs.remove(&run_id) {
            token.cancel();
        }
    }

    pub(crate) fn has_tasks(&self) -> bool {
        !self.tasks.is_empty()
    }

    /// Waits for the next effect task to end and forgets its run. Never completes while no task
    /// runs: the actor polls it only when `has_tasks()`. Cancel safe.
    pub(crate) async fn reap_next(&mut self) {
        match self.tasks.join_next().await {
            Some(done) => self.on_task_end(done),
            None => std::future::pending().await,
        }
    }

    pub(crate) async fn shutdown(&mut self) {
        self.root.cancel();
        self.tasks.abort_all();
        while let Some(done) = self.tasks.join_next().await {
            if let Err(e) = done
                && e.is_panic()
            {
                tracing::error!(error = %e, "effect task panicked");
            }
        }
    }

    /// The run's token, for a task about to be spawned.
    fn token(&mut self, run_id: RunId) -> CancellationToken {
        let root = &self.root;
        let (token, live) = self
            .runs
            .entry(run_id)
            .or_insert_with(|| (root.child_token(), 0));
        *live += 1;
        token.clone()
    }

    fn is_cancelled(&self, run_id: RunId) -> bool {
        self.cancelled.contains(&run_id) || self.cancelled_before.contains(&run_id)
    }

    /// A dispatch for another turn ages the cancelled runs by one turn (see `cancelled`).
    fn enter_turn(&mut self, turn_id: TurnId) {
        if self.turn != Some(turn_id) {
            self.turn = Some(turn_id);
            self.cancelled_before = std::mem::take(&mut self.cancelled);
        }
    }

    fn reap(&mut self) {
        while let Some(done) = self.tasks.try_join_next() {
            self.on_task_end(done);
        }
    }

    fn on_task_end(&mut self, done: Result<Option<RunId>, JoinError>) {
        match done {
            Ok(Some(run_id)) => {
                if let Entry::Occupied(mut entry) = self.runs.entry(run_id) {
                    entry.get_mut().1 -= 1;
                    if entry.get().1 == 0 {
                        entry.remove();
                    }
                }
            }
            Ok(None) => {}
            // The tasks catch their own panics; this is what is left (and its run, if any, stays
            // in `runs` until it is cancelled).
            Err(e) if e.is_panic() => tracing::error!(error = %e, "effect task panicked"),
            Err(_) => {}
        }
    }
}

/// The text of a panic payload (`panic!` with a literal or a formatted message).
fn panic_message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "non-string panic payload".to_owned())
}

struct ToolCall {
    sim: Arc<SimWorkspace>,
    tools: Arc<Semaphore>,
    call_id: CallId,
    tool: SimTool,
    path: String,
    content: Option<String>,
    expected_preimage: Option<String>,
    contains: Option<String>,
    deadline_ms: u64,
}

impl ToolCall {
    async fn run(self, token: &CancellationToken) -> ToolResult {
        let Ok(permit) = Arc::clone(&self.tools).acquire_owned().await else {
            return ToolResult::Cancelled;
        };
        // A cancel that raced the wait for the slot (from another worker thread) stops here,
        // before the tool starts.
        if token.is_cancelled() {
            return ToolResult::Cancelled;
        }
        let ToolCall {
            sim,
            call_id,
            tool,
            path,
            content,
            expected_preimage,
            contains,
            deadline_ms,
            ..
        } = self;
        // The slot goes with the blocking work and is freed only when that work returns: a
        // deadline or a cancel stops waiting for it, not the work itself.
        let work = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            match tool {
                SimTool::Read => sim.read(&path),
                SimTool::Write => sim.write(
                    call_id,
                    &path,
                    content.as_deref().unwrap_or_default(),
                    expected_preimage.as_deref(),
                ),
                SimTool::Verify => sim.verify(&path, contains.as_deref().unwrap_or_default()),
            }
        });
        match tokio::time::timeout(Duration::from_millis(deadline_ms), work).await {
            Err(_) => ToolResult::TimedOut,
            Ok(Err(e)) => {
                tracing::error!(%call_id, error = %e, "sim tool task failed");
                ToolResult::Failed {
                    error: format!("tool task failed: {e}"),
                }
            }
            Ok(Ok(result)) => {
                if tool == SimTool::Write && matches!(result, ToolResult::Written { .. }) {
                    xt_failpoint::hit(FP_AFTER_EFFECT);
                }
                result
            }
        }
    }
}
