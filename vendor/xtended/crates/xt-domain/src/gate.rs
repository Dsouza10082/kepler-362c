//! Forbidden-name gate (spec-mãe §4.6). Pure: the caller applies it to every effect path.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

pub const BASE_FORBIDDEN_STEMS: [&str; 12] = [
    "persona",
    "heartbeat",
    "tool",
    "tools",
    "agent",
    "agents",
    "memory",
    "memories",
    "soul",
    "identity",
    "system_prompt",
    "claude",
];

/// Forbidden names that may be created when the user explicitly asked for that file (D5).
pub const USER_REQUEST_EXCEPTIONS: [&str; 2] = ["agents.md", "claude.md"];

/// NFC, strip trailing '.' and ' ' (repeatedly), Unicode default case fold, NFC again.
pub fn normalize_name(name: &str) -> String {
    let composed: String = name.nfc().collect();
    let stripped = composed.trim_end_matches(['.', ' ']);
    caseless::default_case_fold_str(stripped).nfc().collect()
}

/// Per-call context of the gate.
#[derive(Debug, Clone, Default)]
pub struct GateContext {
    /// File names the user explicitly asked for in this turn (already normalized).
    pub explicit_user_files: Vec<String>,
    /// True while running `/init`, which never uses the exception.
    pub init_mode: bool,
}

/// A refused path and the normalized last component that matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateViolation {
    pub path: PathBuf,
    pub normalized: String,
}

/// The set of forbidden file names, normalized.
#[derive(Debug, Clone)]
pub struct ForbiddenNameGate {
    names: BTreeSet<String>,
}

impl ForbiddenNameGate {
    /// Base list plus `extra_names` (full file names). Extra names only add.
    pub fn new(extra_names: &[String]) -> Self {
        let base = BASE_FORBIDDEN_STEMS
            .iter()
            .map(|stem| normalize_name(&format!("{stem}.md")));
        let extra = extra_names.iter().map(|name| normalize_name(name));
        Self {
            names: base.chain(extra).collect(),
        }
    }

    /// Checks only the last path component. `Ok` when the name is allowed.
    pub fn check(&self, path: &Path, ctx: &GateContext) -> Result<(), GateViolation> {
        let Some(file_name) = path.file_name() else {
            return Ok(());
        };
        let normalized = normalize_name(&file_name.to_string_lossy());
        if !self.names.contains(&normalized) {
            return Ok(());
        }
        let excepted = !ctx.init_mode
            && USER_REQUEST_EXCEPTIONS.contains(&normalized.as_str())
            && ctx
                .explicit_user_files
                .iter()
                .any(|requested| normalize_name(requested) == normalized);
        if excepted {
            Ok(())
        } else {
            Err(GateViolation {
                path: path.to_path_buf(),
                normalized,
            })
        }
    }
}

impl Default for ForbiddenNameGate {
    fn default() -> Self {
        Self::new(&[])
    }
}
