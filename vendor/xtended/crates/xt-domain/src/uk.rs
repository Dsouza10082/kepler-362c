//! Composite unique keys (SPEC §10.3.3.1): parts joined by U+001F.

use crate::error::DomainError;

pub const UNIT_SEP: char = '\u{1f}';

/// Joins key parts with U+001F. Refuses parts that contain U+001F.
pub fn join(parts: &[&str]) -> Result<String, DomainError> {
    if parts.iter().any(|part| part.contains(UNIT_SEP)) {
        return Err(DomainError::UnitSeparator);
    }
    Ok(parts.join("\u{1f}"))
}

/// Zero-padded 20-digit decimal, so lexical order equals numeric order.
pub fn rev20(n: u64) -> String {
    format!("{n:020}")
}
