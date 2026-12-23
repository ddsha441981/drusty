//! Crate-private raw caller number (ADR-015).
//!
//! `RawNumber` never leaves `pii-guard`: brain-facing crates cannot name or
//! construct it, and its `Debug` output is redacted so it can never leak into
//! logs through formatting.

use zeroize::Zeroizing;

use crate::Error;

/// Validated raw phone number; lives only inside the vault crate.
pub(crate) struct RawNumber(Zeroizing<String>);

impl RawNumber {
    /// Validates a raw number: optional leading `+`, 10–15 ASCII digits.
    pub(crate) fn parse(raw: &str) -> Result<Self, Error> {
        let trimmed = raw.trim();
        let digits = trimmed.strip_prefix('+').unwrap_or(trimmed);
        let count = digits.chars().count();
        if !(10..=15).contains(&count) || !digits.chars().all(|ch| ch.is_ascii_digit()) {
            return Err(Error::InvalidNumber);
        }
        Ok(Self(Zeroizing::new(trimmed.to_owned())))
    }

    /// Borrows the raw number for encryption or comparison (crate-internal).
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for RawNumber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RawNumber(<redacted>)")
    }
}
