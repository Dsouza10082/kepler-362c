//! The S1 loop (SPEC §2.2): SessionActor, PersistenceActor, WakeRouter, EffectSupervisor and
//! DecisionEngine over the xt-domain ports, plus the simulated `sim.*` tools.
#![forbid(unsafe_code)]

pub mod config;
pub mod decision;
mod effects;
mod persistence;
pub mod runtime;
mod session_actor;
pub mod sim;
pub mod wake;

pub use config::RuntimeConfig;
pub use decision::{DecisionEngine, delta_sink};
pub use effects::FP_AFTER_EFFECT;
pub use runtime::{Runtime, RuntimeError, SessionItem, SessionView};
pub use session_actor::{FP_AFTER_INTENT_COMMIT, FP_BEFORE_IDLE_REQUERY};
pub use sim::{LEDGER_FILE, SimWorkspace};
pub use wake::WakeRouter;
