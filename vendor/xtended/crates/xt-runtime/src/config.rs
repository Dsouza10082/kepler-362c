//! Runtime configuration and the queue sizes of SPEC §2.2.

use std::path::PathBuf;

use xt_domain::ids::AgentId;

pub const DEFAULT_TOOL_DEADLINE_MS: u64 = 30_000;
pub const DEFAULT_DECISION_DEADLINE_MS: u64 = 600_000;
pub const DEFAULT_MAX_TOOLS_PER_SESSION: usize = 4;

/// Control positions per session (cancel, snapshot, approve, shutdown).
pub const CONTROL_QUEUE: usize = 16;
/// Effect completions per session.
pub const RESULTS_QUEUE: usize = 64;
/// Normal requests per session. In S1 this queue carries only the `Recover` of the activation
/// (messages go through the durable inbox, decision 1), but the size is the one SPEC §2.2 sets
/// for the normal queue, as plan 05 lists it (control 16, results 64, normal 64), and the
/// persistence actor's job queue uses it too. Kept: a Tokio channel's capacity is only a permit
/// count (its slots come in fixed-size blocks as messages arrive), so a smaller one would save
/// nothing.
pub const NORMAL_QUEUE: usize = 64;
/// Live fan-out per session: committed events and ephemeral deltas (S2a index §4.6). A subscriber
/// that lags resyncs the events from the journal and loses the deltas of the gap.
pub const EVENT_FANOUT: usize = 1024;
/// Pending inbox entries read per idle re-query.
pub const INBOX_PAGE: u32 = 64;
/// Journal page size for replay.
pub const JOURNAL_PAGE: u32 = 256;
/// Delay before retrying a durable input after `StoreError::Unavailable`/`Recovering`.
pub const STORAGE_RETRY_MS: u64 = 250;

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub agent: AgentId,
    pub sim_workspace: PathBuf,
    pub tool_deadline_ms: u64,
    pub decision_deadline_ms: u64,
    pub max_tools_per_session: usize,
    /// Capacity of each session's live channel (`EVENT_FANOUT`; smaller only in tests).
    pub event_fanout: usize,
}

impl RuntimeConfig {
    /// Config with the S1 defaults (30 s per tool, 600 s per decision, 4 tools per session).
    pub fn new(agent: AgentId, sim_workspace: PathBuf) -> Self {
        Self {
            agent,
            sim_workspace,
            tool_deadline_ms: DEFAULT_TOOL_DEADLINE_MS,
            decision_deadline_ms: DEFAULT_DECISION_DEADLINE_MS,
            max_tools_per_session: DEFAULT_MAX_TOOLS_PER_SESSION,
            event_fanout: EVENT_FANOUT,
        }
    }
}
