//! Memory layer: call transcripts, summaries and caller history (tenant-scoped).
//!
//! T-037 adds the scrubbed transcript write path and the owner export:
//! every transcript write passes through [`PiiVault::scrub_text`] before SQL, so
//! `transcripts.text_masked` never holds raw numbers (G8). The alias↔raw re-id
//! map stays in the vault boundary (encrypted `pii_map` or in-memory per-call
//! `MemoryVault`) — there is no plaintext re-id table or column. Owner export
//! returns masked text by default and resolves `CALLER-n` aliases only for an
//! app-authenticated session.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use ports::pii_vault::{CallerAlias, PiiVault, TenantId};
use regex::{Captures, Regex};
use serde::Serialize;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use thiserror::Error;
use uuid::Uuid;

pub mod calls;
pub mod digests;
pub mod feedback;
pub mod labels;
pub mod messages;
pub mod retention;
pub mod summaries;

pub use calls::{
    call_by_id, call_by_sid, call_transcripts, list_recent, persist_session_end, recent_for_alias,
    search_transcripts, set_call_reason, CallEnd, CallRecord, TranscriptEntry, TranscriptHit,
    MAX_CONSENT_NOTE_CHARS, MAX_QUERY_LIMIT, MAX_REASON_CHARS, MAX_SEARCH_QUERY_CHARS,
    MAX_TRANSCRIPT_CHARS, MAX_URGENCY,
};
pub use digests::{daily_stats, DailyStats, NotableCall, MAX_NOTABLE_CALLS, NOTABLE_URGENCY};
pub use feedback::{
    outcome_stats, save_rating, ModeOutcome, MonthlyOutcome, OutcomeStats, Rating, StoredRating,
    MAX_UP_RATE_BPS,
};
pub use labels::{mode_for_label, ContactLabel, LabelLookup, LabelStore};
pub use messages::{
    message_by_call_sid, save_message, MessageRecord, NewMessage, MAX_MESSAGE_FIELD_CHARS,
};
pub use retention::{enforce, latest_run, CleanupReport, DEFAULT_RETENTION_DAYS};
pub use summaries::{
    build_prompt, parse_summary, recent_caller_history, save_summary, CallSummary,
    MAX_ACTION_ITEMS, MAX_ACTION_ITEM_CHARS, MAX_CALLER_MEMORY_SUMMARIES,
    MAX_PROMPT_TRANSCRIPT_CHARS, MAX_SUMMARY_CHARS, MAX_SUMMARY_LINES, SUMMARY_SYSTEM_PROMPT,
};

/// Typed memory-layer errors (no raw values in messages).
#[derive(Debug, Error)]
pub enum Error {
    /// Database operation failed.
    #[error("database error")]
    Db(#[from] sqlx::Error),
    /// PII scrub failed; nothing is written.
    #[error("pii scrub failed")]
    Scrub(#[from] ports::pii_vault::Error),
    /// Call row does not exist for this tenant.
    #[error("call not found")]
    CallNotFound,
    /// Scrubber output still contained a raw phone-like sequence; refused.
    #[error("scrubbed text still contains a raw phone-number sequence")]
    UnscrubbedText,
    /// Contact alias was not in `CALLER-<digits>` form.
    #[error("invalid caller alias")]
    InvalidAlias,
    /// Contact label was empty or whitespace.
    #[error("contact label is empty")]
    EmptyLabel,
    /// Contact label exceeded its length cap.
    #[error("contact label is too long")]
    LabelTooLong,
    /// Input contained a raw phone-number-like digit run; refused.
    #[error("raw phone-number sequence rejected")]
    RawNumberRejected,
    /// Pinned mode was not a valid lowercase mode config slug.
    #[error("invalid pinned mode")]
    InvalidPinnedMode,
    /// Session-end record field failed validation (field name only, no value).
    #[error("invalid session field: {0}")]
    InvalidSessionField(&'static str),
    /// Structured message field failed validation (field name only, no value).
    #[error("invalid message field: {0}")]
    InvalidMessageField(&'static str),
    /// Retention window was zero days.
    #[error("invalid retention days")]
    InvalidRetentionDays,
    /// Search query was empty or exceeded its length cap.
    #[error("invalid search query")]
    InvalidSearchQuery,
    /// Model summary output failed JSON, shape or PII validation.
    #[error("invalid summary output: {0}")]
    InvalidSummary(&'static str),
    /// A stored JSON column could not be parsed.
    #[error("invalid stored field: {0}")]
    InvalidStoredField(&'static str),
}

/// Validated transcript speaker role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptRole {
    /// The inbound caller.
    Caller,
    /// The AI assistant / agent.
    Assistant,
    /// System / consent note line.
    System,
}

impl TranscriptRole {
    /// Wire/database role name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Caller => "caller",
            Self::Assistant => "assistant",
            Self::System => "system",
        }
    }
}

/// One stored transcript row (masked text only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Transcript {
    /// Row id.
    pub id: Uuid,
    /// Owning call id.
    pub call_id: Uuid,
    /// Speaker role (`caller` / `assistant` / `system`).
    pub role: String,
    /// Row timestamp rendered by Postgres as text.
    pub ts: String,
    /// Scrubbed transcript text.
    pub text_masked: String,
}

/// One transcript line in an owner export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExportTranscript {
    /// Speaker role.
    pub role: String,
    /// Row timestamp rendered by Postgres as text.
    pub ts: String,
    /// Masked text, or unmasked alias targets for authenticated owner export.
    pub text: String,
}

/// Owner export payload for one call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Export {
    /// Exported call id.
    pub call_id: Uuid,
    /// Caller alias token (`CALLER-n`).
    pub alias: String,
    /// `true` when only masked text is returned; `false` for authenticated
    /// owner export with alias targets resolved.
    pub masked: bool,
    /// Transcript lines in chronological order.
    pub transcripts: Vec<ExportTranscript>,
}

/// Scrubbed transcript writer. Every append scrubs through the vault first.
pub struct TranscriptStore {
    pool: PgPool,
    vault: Arc<dyn PiiVault>,
}

impl TranscriptStore {
    /// Creates a store over `pool` using `vault` as the scrubber / re-id map.
    pub fn new(pool: PgPool, vault: Arc<dyn PiiVault>) -> Self {
        Self { pool, vault }
    }

    /// Scrubs `text` and inserts one transcript row. Refuses to insert if the
    /// scrubbed output still contains a raw 10+ digit run.
    pub async fn append(
        &self,
        tenant: TenantId,
        call_id: Uuid,
        role: TranscriptRole,
        text: &str,
    ) -> Result<Transcript, Error> {
        let masked = self.vault.scrub_text(tenant, text).await?;
        if has_raw_digit_run(&masked) {
            return Err(Error::UnscrubbedText);
        }
        let row = sqlx::query(
            "INSERT INTO transcripts (tenant_id, call_id, role, text_masked) \
             VALUES ($1, $2, $3, $4) \
             RETURNING id, call_id, role, ts::text AS ts, text_masked",
        )
        .bind(tenant.as_uuid())
        .bind(call_id)
        .bind(role.as_str())
        .bind(masked.as_str())
        .fetch_one(&self.pool)
        .await?;
        transcript_from_row(&row)
    }
}

pub(crate) fn transcript_from_row(row: &PgRow) -> Result<Transcript, Error> {
    Ok(Transcript {
        id: row.try_get("id")?,
        call_id: row.try_get("call_id")?,
        role: row.try_get("role")?,
        ts: row.try_get("ts")?,
        text_masked: row.try_get("text_masked")?,
    })
}

/// Exports one call's transcripts for a tenant.
///
/// Default (unauthenticated) returns stored masked text only (`masked: true`).
/// With `authenticated` and a vault, `CALLER-n` alias tokens in transcript
/// text are resolved to raw numbers (owner-only path); resolution failures
/// leave the alias token masked. Raw values are never logged.
pub async fn export_call(
    pool: &PgPool,
    tenant: TenantId,
    call_id: Uuid,
    authenticated: bool,
    vault: Option<&dyn PiiVault>,
) -> Result<Export, Error> {
    let call_row = sqlx::query("SELECT alias FROM calls WHERE tenant_id = $1 AND id = $2")
        .bind(tenant.as_uuid())
        .bind(call_id)
        .fetch_optional(pool)
        .await?;
    let call_row = call_row.ok_or(Error::CallNotFound)?;
    let alias: String = call_row.try_get("alias")?;
    let rows = sqlx::query(
        "SELECT role, ts::text AS ts, text_masked FROM transcripts \
         WHERE tenant_id = $1 AND call_id = $2 ORDER BY ts ASC, id ASC",
    )
    .bind(tenant.as_uuid())
    .bind(call_id)
    .fetch_all(pool)
    .await?;
    let reveal = authenticated && vault.is_some();
    let mut transcripts = Vec::with_capacity(rows.len());
    for row in &rows {
        let role: String = row.try_get("role")?;
        let ts: String = row.try_get("ts")?;
        let text_masked: String = row.try_get("text_masked")?;
        let text = if reveal {
            match vault {
                Some(vault) => unmask_aliases(&text_masked, tenant, vault).await,
                None => text_masked,
            }
        } else {
            text_masked
        };
        transcripts.push(ExportTranscript { role, ts, text });
    }
    Ok(Export {
        call_id,
        alias,
        masked: !reveal,
        transcripts,
    })
}

fn alias_regex() -> Option<&'static Regex> {
    static ALIAS: OnceLock<Option<Regex>> = OnceLock::new();
    ALIAS
        .get_or_init(|| Regex::new(r"\bCALLER-[0-9]+\b").ok())
        .as_ref()
}

async fn unmask_aliases(text: &str, tenant: TenantId, vault: &dyn PiiVault) -> String {
    let Some(pattern) = alias_regex() else {
        return text.to_owned();
    };
    let mut resolved: HashMap<String, String> = HashMap::new();
    for found in pattern.find_iter(text) {
        let token = found.as_str();
        if resolved.contains_key(token) {
            continue;
        }
        if let Ok(raw) = vault.resolve(tenant, &CallerAlias::new(token)).await {
            resolved.insert(token.to_owned(), raw);
        }
    }
    if resolved.is_empty() {
        return text.to_owned();
    }
    pattern
        .replace_all(text, |caps: &Captures<'_>| {
            let token = &caps[0];
            match resolved.get(token) {
                Some(raw) => raw.clone(),
                None => token.to_owned(),
            }
        })
        .into_owned()
}

/// True when text contains a raw phone-like digit run (10+ digits allowing
/// common written separators between digits).
pub(crate) fn has_raw_digit_run(text: &str) -> bool {
    let mut digits = 0usize;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            digits += 1;
            if digits >= 10 {
                return true;
            }
        } else if !matches!(ch, ' ' | '\t' | '.' | '-' | '+') {
            digits = 0;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_digit_run_detects_formatted_numbers_and_ignores_masked() {
        assert!(has_raw_digit_run("call 9876543210"));
        assert!(has_raw_digit_run("+91 98765 43210"));
        assert!(has_raw_digit_run("98765-43210"));
        assert!(!has_raw_digit_run("call 98xxxx3210"));
        assert!(!has_raw_digit_run("otp 12345 price 9999"));
        assert!(!has_raw_digit_run("CALLER-1 says hi"));
    }

    #[test]
    fn role_names_are_stable() {
        assert_eq!(TranscriptRole::Caller.as_str(), "caller");
        assert_eq!(TranscriptRole::Assistant.as_str(), "assistant");
        assert_eq!(TranscriptRole::System.as_str(), "system");
    }
}
