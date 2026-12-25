//! Crash-injection points for tests (spec-mãe §9.2, S1 index §4.1).
//!
//! Production code calls [`hit`] at the exact moments listed in the S1 index.
//! Without the `enabled` feature the call compiles to nothing.
#![forbid(unsafe_code)]

/// Environment variable read by [`hit`] when the `enabled` feature is on.
pub const ENV_VAR: &str = "XT_FAILPOINTS";

/// Splits a comma separated list, trimming spaces and dropping empty entries.
pub fn parse_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect()
}

/// True when `name` is exactly one of the entries (no prefix or glob matching).
pub fn is_listed(list: &[String], name: &str) -> bool {
    list.iter().any(|entry| entry == name)
}

/// Aborts the process when `name` is listed in XT_FAILPOINTS (comma separated).
/// Compiled to a no-op unless the crate feature `enabled` is on.
#[cfg(feature = "enabled")]
pub fn hit(name: &str) {
    use std::io::Write;
    use std::sync::OnceLock;

    static LIST: OnceLock<Vec<String>> = OnceLock::new();
    let list = LIST.get_or_init(|| {
        std::env::var(ENV_VAR)
            .map(|raw| parse_list(&raw))
            .unwrap_or_default()
    });
    if is_listed(list, name) {
        // eprintln! would panic on a closed stderr (EPIPE); the abort must happen regardless.
        let _ = writeln!(std::io::stderr(), "failpoint {name} hit");
        std::process::abort();
    }
}

/// Aborts the process when `name` is listed in XT_FAILPOINTS (comma separated).
/// Compiled to a no-op unless the crate feature `enabled` is on.
#[cfg(not(feature = "enabled"))]
#[inline(always)]
pub fn hit(_name: &str) {}
