//! WakeRouter (SPEC §2.2): one coalesced notification per session.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::Notify;
use tokio::sync::futures::OwnedNotified;
use xt_domain::ids::SessionId;

/// Invariant: a session's notifier is never removed nor replaced. The actor keeps the
/// `Arc<Notify>` it got when it was activated, so a new notifier for the same session would take
/// the wakes that actor never sees. The map only grows: one entry per session used by the process.
#[derive(Default)]
pub struct WakeRouter {
    sessions: Mutex<HashMap<SessionId, Arc<Notify>>>,
}

impl WakeRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// The session's notifier (created on first use).
    pub fn notifier(&self, session: SessionId) -> Arc<Notify> {
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(sessions.entry(session).or_default())
    }

    /// Call only after the work it announces is durable. Wakes coalesce into one permit.
    pub fn wake(&self, session: SessionId) {
        self.notifier(session).notify_one();
    }
}

/// Idle protocol, step 1: arm the `notified()` future *before* re-querying the inbox.
///
/// No wake is lost because of the permit: with `notify_one` and a single consumer (the session's
/// actor), a `wake` that finds nobody waiting stores one permit, and this future takes it, at
/// `enable()` or when first polled. Any wake that lands after the arm, including one between the
/// re-query and the await, makes this future ready. `enable()` only registers the waiter early (or
/// takes a permit that is already stored); it is not what keeps the wake.
///
/// Await the returned future until it fires. Dropping it without awaiting discards a permit it
/// may already have taken, and that wake is gone: never re-arm by overwriting a future that is
/// still active (arm only when there is none).
pub fn arm(notify: &Arc<Notify>) -> Pin<Box<OwnedNotified>> {
    let mut notified = Box::pin(Arc::clone(notify).notified_owned());
    notified.as_mut().enable();
    notified
}
