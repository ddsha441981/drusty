//! Session-end persistence and search helpers (T-054; ADR-015, G8).
//!
//! [`persist_session_end`] writes one `calls` row (call_sid, alias, mode,
//! flow, times, consent, urgency_max) and its transcript rows in a single
//! transaction. Every transcript line passes through [`PiiVault::scrub_text`]
//! before SQL and is refused if a raw phone-like digit run survives, so the
//! stored rows stay alias/masked only (G8). Query helpers back the calls list
//! and scrubbed transcript search (T-064).

use jiff::Timestamp;
use ports::pii_vault::{PiiVault, TenantId};
use serde::Serialize;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::labels::validate_alias;
use crate::{has_raw_digit_run, transcript_from_row, Error, Transcript, TranscriptRole};

/// Maximum characters accepted per transcript line.
pub const MAX_TRANSCRIPT_CHARS: usize = 4096;
/// Maximum characters accepted in the consent note.
pub const MAX_CONSENT_NOTE_CHARS: usize = 1024;
/// Maximum characters accepted in a search query.
pub const MAX_SEARCH_QUERY_CHARS: usize = 128;
/// Maximum characters accepted for a captured call reason (T-056).
pub const MAX_REASON_CHARS: usize = 1_024;
/// Maximum rows returned by list/search helpers.
pub const MAX_QUERY_LIMIT: usize = 200;
/// Highest stored `urgency_max` value (0 none, 1 low, 2 medium, 3 high).
pub const MAX_URGENCY: u8 = 3;

const MAX_CALL_SID_CHARS: usize = 128;
const MAX_SLUG_CHARS: usize = 32;

/// One transcript line captured during a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptEntry {
    /// Speaker role.
    pub role: TranscriptRole,
    /// Raw utterance text — scrubbed before it reaches SQL.
    pub text: String,
}

/// Session-end record written to `calls` + `transcripts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallEnd {
    /// Provider call identifier.
    pub call_sid: String,
    /// Caller alias token (`CALLER-n`).
    pub alias: String,
    /// Mode config slug (for example `normal`, `interview`).
    pub mode: String,
    /// Flow slug (`direct`, `forwarded`, …).
    pub flow: String,
    /// Session start time.
    pub started_at: Timestamp,
    /// Session end time, when known.
    pub ended_at: Option<Timestamp>,
    /// Consent disclosure note (non-blank, no raw numbers).
    pub consent_note: String,
    /// Highest urgency seen (0 none, 1 low, 2 medium, 3 high).
    pub urgency_max: u8,
    /// Transcript lines in order; scrubbed on write.
    pub transcripts: Vec<TranscriptEntry>,
}

/// Stored call row (PII-safe: alias only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallRecord {
    /// Call row id.
    pub id: Uuid,
    /// Provider call identifier.
    pub call_sid: String,
    /// Caller alias token.
    pub alias: String,
    /// Mode config slug.
    pub mode: String,
    /// Flow slug.
    pub flow: String,
    /// Start time rendered by Postgres as text.
    pub started_at: String,
    /// End time rendered by Postgres as text.
    pub ended_at: Option<String>,
    /// Consent disclosure note.
    pub consent_note: String,
    /// Highest urgency value.
    pub urgency_max: i32,
    /// Post-call summary text written by the summary job (T-055).
    pub summary: Option<String>,
    /// Post-call action items written by the summary job (T-055).
    pub action_items: Vec<String>,
    /// Short call reason (T-064 detail view; set by the decision layer).
    pub reason: Option<String>,
}

/// One scrubbed transcript search hit joined with its call row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TranscriptHit {
    /// Owning call id.
    pub call_id: Uuid,
    /// Owning call `call_sid`.
    pub call_sid: String,
    /// Owning call caller alias.
    pub alias: String,
    /// Speaker role.
    pub role: String,
    /// Row timestamp rendered by Postgres as text.
    pub ts: String,
    /// Scrubbed transcript text.
    pub text_masked: String,
}

/// Persists a session end atomically: upserts the `calls` row keyed by
/// `(tenant_id, call_sid)` (so a prior consent-note row is completed) and
/// inserts all scrubbed transcript lines in one transaction.
pub async fn persist_session_end(
    pool: &PgPool,
    vault: &dyn PiiVault,
    tenant: TenantId,
    end: &CallEnd,
) -> Result<CallRecord, Error> {
    validate_call_end(end)?;

    let mut scrubbed = Vec::with_capacity(end.transcripts.len());
    for entry in &end.transcripts {
        let masked = vault.scrub_text(tenant, &entry.text).await?;
        if has_raw_digit_run(&masked) {
            return Err(Error::UnscrubbedText);
        }
        scrubbed.push((entry.role, masked));
    }

    let started_at = end.started_at.to_string();
    let ended_at = end.ended_at.map(|ts| ts.to_string());
    let urgency = i32::from(end.urgency_max);

    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        "INSERT INTO calls \
            (tenant_id, call_sid, alias, mode, flow, started_at, ended_at, consent_note, urgency_max) \
         VALUES ($1, $2, $3, $4, $5, $6::timestamptz, $7::timestamptz, $8, $9) \
         ON CONFLICT (tenant_id, call_sid) DO UPDATE SET \
            alias = EXCLUDED.alias, \
            mode = EXCLUDED.mode, \
            flow = EXCLUDED.flow, \
            started_at = EXCLUDED.started_at, \
            ended_at = EXCLUDED.ended_at, \
            consent_note = EXCLUDED.consent_note, \
            urgency_max = EXCLUDED.urgency_max \
         RETURNING id, call_sid, alias, mode, flow, started_at::text AS started_at, \
                   ended_at::text AS ended_at, consent_note, urgency_max, summary, \
                   action_items::text AS action_items, reason",
    )
    .bind(tenant.as_uuid())
    .bind(&end.call_sid)
    .bind(&end.alias)
    .bind(&end.mode)
    .bind(&end.flow)
    .bind(started_at)
    .bind(ended_at)
    .bind(&end.consent_note)
    .bind(urgency)
    .fetch_one(&mut *tx)
    .await?;
    let call_id: Uuid = row.try_get("id")?;
    for (role, text) in &scrubbed {
        sqlx::query(
            "INSERT INTO transcripts (tenant_id, call_id, role, text_masked) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(tenant.as_uuid())
        .bind(call_id)
        .bind(role.as_str())
        .bind(text)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    call_from_row(&row)
}

/// Lists recent calls for a tenant, newest first (limit clamped 1..=200).
pub async fn list_recent(
    pool: &PgPool,
    tenant: TenantId,
    limit: usize,
) -> Result<Vec<CallRecord>, Error> {
    let rows = sqlx::query(
        "SELECT id, call_sid, alias, mode, flow, started_at::text AS started_at, \
                ended_at::text AS ended_at, consent_note, urgency_max, summary, \
                action_items::text AS action_items, reason \
         FROM calls WHERE tenant_id = $1 \
         ORDER BY started_at DESC, id LIMIT $2",
    )
    .bind(tenant.as_uuid())
    .bind(clamp_limit(limit))
    .fetch_all(pool)
    .await?;
    let mut calls = Vec::with_capacity(rows.len());
    for row in &rows {
        calls.push(call_from_row(row)?);
    }
    Ok(calls)
}

/// Lists recent calls for one caller alias (validated `CALLER-<digits>`).
pub async fn recent_for_alias(
    pool: &PgPool,
    tenant: TenantId,
    alias: &str,
    limit: usize,
) -> Result<Vec<CallRecord>, Error> {
    validate_alias(alias)?;
    let rows = sqlx::query(
        "SELECT id, call_sid, alias, mode, flow, started_at::text AS started_at, \
                ended_at::text AS ended_at, consent_note, urgency_max, summary, \
                action_items::text AS action_items, reason \
         FROM calls WHERE tenant_id = $1 AND alias = $2 \
         ORDER BY started_at DESC, id LIMIT $3",
    )
    .bind(tenant.as_uuid())
    .bind(alias)
    .bind(clamp_limit(limit))
    .fetch_all(pool)
    .await?;
    let mut calls = Vec::with_capacity(rows.len());
    for row in &rows {
        calls.push(call_from_row(row)?);
    }
    Ok(calls)
}

/// Full-text search over scrubbed transcripts for a tenant, joined with call
/// metadata. Raw-number search terms are rejected (G8).
pub async fn search_transcripts(
    pool: &PgPool,
    tenant: TenantId,
    query: &str,
    limit: usize,
) -> Result<Vec<TranscriptHit>, Error> {
    let query = query.trim();
    if query.is_empty() || query.chars().count() > MAX_SEARCH_QUERY_CHARS {
        return Err(Error::InvalidSearchQuery);
    }
    if has_raw_digit_run(query) {
        return Err(Error::RawNumberRejected);
    }
    let rows = sqlx::query(
        "SELECT t.call_id, c.call_sid, c.alias, t.role, t.ts::text AS ts, t.text_masked \
         FROM transcripts t \
         JOIN calls c ON c.id = t.call_id AND c.tenant_id = t.tenant_id \
         WHERE t.tenant_id = $1 \
           AND to_tsvector('simple', t.text_masked) @@ plainto_tsquery('simple', $2) \
         ORDER BY t.ts DESC, t.id DESC LIMIT $3",
    )
    .bind(tenant.as_uuid())
    .bind(query)
    .bind(clamp_limit(limit))
    .fetch_all(pool)
    .await?;
    let mut hits = Vec::with_capacity(rows.len());
    for row in &rows {
        hits.push(TranscriptHit {
            call_id: row.try_get("call_id")?,
            call_sid: row.try_get("call_sid")?,
            alias: row.try_get("alias")?,
            role: row.try_get("role")?,
            ts: row.try_get("ts")?,
            text_masked: row.try_get("text_masked")?,
        });
    }
    Ok(hits)
}

/// Returns one call's scrubbed transcript rows in chronological order.
pub async fn call_transcripts(
    pool: &PgPool,
    tenant: TenantId,
    call_id: Uuid,
) -> Result<Vec<Transcript>, Error> {
    let rows = sqlx::query(
        "SELECT id, call_id, role, ts::text AS ts, text_masked \
         FROM transcripts WHERE tenant_id = $1 AND call_id = $2 \
         ORDER BY ts ASC, id ASC",
    )
    .bind(tenant.as_uuid())
    .bind(call_id)
    .fetch_all(pool)
    .await?;
    let mut transcripts = Vec::with_capacity(rows.len());
    for row in &rows {
        transcripts.push(transcript_from_row(row)?);
    }
    Ok(transcripts)
}

/// Fetches one call row by its provider `call_sid` for a tenant.
pub async fn call_by_sid(
    pool: &PgPool,
    tenant: TenantId,
    call_sid: &str,
) -> Result<Option<CallRecord>, Error> {
    let row = sqlx::query(
        "SELECT id, call_sid, alias, mode, flow, started_at::text AS started_at, \
                ended_at::text AS ended_at, consent_note, urgency_max, summary, \
                action_items::text AS action_items, reason \
         FROM calls WHERE tenant_id = $1 AND call_sid = $2",
    )
    .bind(tenant.as_uuid())
    .bind(call_sid)
    .fetch_optional(pool)
    .await?;
    match row {
        Some(row) => Ok(Some(call_from_row(&row)?)),
        None => Ok(None),
    }
}

/// Fetches one call row by its id for a tenant (T-058 feedback lookup).
pub async fn call_by_id(
    pool: &PgPool,
    tenant: TenantId,
    call_id: Uuid,
) -> Result<Option<CallRecord>, Error> {
    let row = sqlx::query(
        "SELECT id, call_sid, alias, mode, flow, started_at::text AS started_at, \
                ended_at::text AS ended_at, consent_note, urgency_max, summary, \
                action_items::text AS action_items, reason \
         FROM calls WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(call_id)
    .fetch_optional(pool)
    .await?;
    match row {
        Some(row) => Ok(Some(call_from_row(&row)?)),
        None => Ok(None),
    }
}

/// Writes the screening-captured reason category onto an existing consent
/// call row (T-056). The reason is scrubbed through [`PiiVault::scrub_text`]
/// and refused if a raw phone-like run survives (G8). Missing call →
/// [`Error::CallNotFound`].
pub async fn set_call_reason(
    pool: &PgPool,
    vault: &dyn PiiVault,
    tenant: TenantId,
    call_sid: &str,
    reason: &str,
) -> Result<CallRecord, Error> {
    validate_call_sid(call_sid)?;
    let trimmed = reason.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_REASON_CHARS {
        return Err(Error::InvalidSessionField("reason"));
    }
    let masked = vault.scrub_text(tenant, trimmed).await?;
    if has_raw_digit_run(&masked) {
        return Err(Error::UnscrubbedText);
    }
    let masked = masked.trim();
    if masked.is_empty() || masked.chars().count() > MAX_REASON_CHARS {
        return Err(Error::InvalidSessionField("reason"));
    }
    let row = sqlx::query(
        "UPDATE calls SET reason = $3 WHERE tenant_id = $1 AND call_sid = $2 \
         RETURNING id, call_sid, alias, mode, flow, started_at::text AS started_at, \
                   ended_at::text AS ended_at, consent_note, urgency_max, summary, \
                   action_items::text AS action_items, reason",
    )
    .bind(tenant.as_uuid())
    .bind(call_sid)
    .bind(masked)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::CallNotFound)?;
    call_from_row(&row)
}

fn validate_call_sid(call_sid: &str) -> Result<(), Error> {
    if call_sid.is_empty()
        || call_sid != call_sid.trim()
        || call_sid.chars().count() > MAX_CALL_SID_CHARS
        || call_sid
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(Error::InvalidSessionField("call_sid"));
    }
    Ok(())
}

fn validate_call_end(end: &CallEnd) -> Result<(), Error> {
    validate_call_sid(&end.call_sid)?;
    validate_alias(&end.alias)?;
    validate_slug("mode", &end.mode)?;
    validate_slug("flow", &end.flow)?;
    let note = end.consent_note.trim();
    if note.is_empty() || note.chars().count() > MAX_CONSENT_NOTE_CHARS {
        return Err(Error::InvalidSessionField("consent_note"));
    }
    if has_raw_digit_run(note) {
        return Err(Error::RawNumberRejected);
    }
    if end.urgency_max > MAX_URGENCY {
        return Err(Error::InvalidSessionField("urgency_max"));
    }
    if let Some(ended) = end.ended_at {
        if ended < end.started_at {
            return Err(Error::InvalidSessionField("ended_at"));
        }
    }
    for entry in &end.transcripts {
        if entry.text.trim().is_empty() {
            return Err(Error::InvalidSessionField("transcript_text"));
        }
        if entry.text.chars().count() > MAX_TRANSCRIPT_CHARS {
            return Err(Error::InvalidSessionField("transcript_text"));
        }
    }
    Ok(())
}

fn validate_slug(field: &'static str, value: &str) -> Result<(), Error> {
    if value.is_empty() || value.chars().count() > MAX_SLUG_CHARS {
        return Err(Error::InvalidSessionField(field));
    }
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return Err(Error::InvalidSessionField(field));
    };
    if !first.is_ascii_lowercase() {
        return Err(Error::InvalidSessionField(field));
    }
    if !chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-') {
        return Err(Error::InvalidSessionField(field));
    }
    Ok(())
}

fn clamp_limit(limit: usize) -> i64 {
    let clamped = limit.clamp(1, MAX_QUERY_LIMIT);
    i64::try_from(clamped).unwrap_or(i64::try_from(MAX_QUERY_LIMIT).unwrap_or(200))
}

fn call_from_row(row: &PgRow) -> Result<CallRecord, Error> {
    let action_text: String = row.try_get("action_items")?;
    let action_items: Vec<String> = serde_json::from_str(&action_text)
        .map_err(|_| Error::InvalidStoredField("action_items"))?;
    Ok(CallRecord {
        id: row.try_get("id")?,
        call_sid: row.try_get("call_sid")?,
        alias: row.try_get("alias")?,
        mode: row.try_get("mode")?,
        flow: row.try_get("flow")?,
        started_at: row.try_get("started_at")?,
        ended_at: row.try_get("ended_at")?,
        consent_note: row.try_get("consent_note")?,
        urgency_max: row.try_get("urgency_max")?,
        summary: row.try_get("summary")?,
        action_items,
        reason: row.try_get("reason")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_end() -> Option<CallEnd> {
        let started = "2026-12-23T10:00:00Z".parse::<Timestamp>().ok()?;
        let ended = "2026-12-23T10:05:00Z".parse::<Timestamp>().ok()?;
        Some(CallEnd {
            call_sid: "CA-054".to_owned(),
            alias: "CALLER-1".to_owned(),
            mode: "interview".to_owned(),
            flow: "direct".to_owned(),
            started_at: started,
            ended_at: Some(ended),
            consent_note: "AI recording disclosed in greeting".to_owned(),
            urgency_max: 2,
            transcripts: vec![TranscriptEntry {
                role: TranscriptRole::Caller,
                text: "Hi".to_owned(),
            }],
        })
    }

    #[test]
    fn validation_rejects_bad_fields_and_raw_consent_number() {
        let Some(mut end) = valid_end() else {
            return;
        };
        assert!(validate_call_end(&end).is_ok());
        end.urgency_max = 4;
        assert!(matches!(
            validate_call_end(&end),
            Err(Error::InvalidSessionField("urgency_max"))
        ));
        end.urgency_max = 2;
        end.mode = "Interview".to_owned();
        assert!(matches!(
            validate_call_end(&end),
            Err(Error::InvalidSessionField("mode"))
        ));
        end.mode = "interview".to_owned();
        end.alias = "9876543210".to_owned();
        assert!(matches!(validate_call_end(&end), Err(Error::InvalidAlias)));
        end.alias = "CALLER-1".to_owned();
        end.consent_note = "call 9876543210".to_owned();
        assert!(matches!(
            validate_call_end(&end),
            Err(Error::RawNumberRejected)
        ));
        end.consent_note = "ok".to_owned();
        end.started_at = "2026-12-23T10:10:00Z"
            .parse::<Timestamp>()
            .unwrap_or(end.started_at);
        assert!(matches!(
            validate_call_end(&end),
            Err(Error::InvalidSessionField("ended_at"))
        ));
        end.started_at = "2026-12-23T10:00:00Z"
            .parse::<Timestamp>()
            .unwrap_or(end.started_at);
        end.transcripts = vec![TranscriptEntry {
            role: TranscriptRole::Caller,
            text: "   ".to_owned(),
        }];
        assert!(matches!(
            validate_call_end(&end),
            Err(Error::InvalidSessionField("transcript_text"))
        ));
    }

    #[test]
    fn limits_are_clamped() {
        assert_eq!(clamp_limit(0), 1);
        assert_eq!(clamp_limit(10), 10);
        assert_eq!(clamp_limit(usize::MAX), 200);
    }
}
