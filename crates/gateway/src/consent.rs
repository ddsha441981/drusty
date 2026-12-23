//! Consent disclosure + timestamped consent note (T-038; ADR-009).
//!
//! The greeting carries the AI-recording disclosure (config-driven,
//! `Config::greeting`); every accepted screened call also persists a
//! timestamped `calls.consent_note`. The UTC timestamp is rendered by
//! Postgres in the insert so there is no extra date dependency and retries
//! keep the first disclosure note (`ON CONFLICT DO NOTHING`).

use ports::pii_vault::{CallerAlias, TenantId};
use ports::telephony::CallSid;
use sqlx::PgPool;

/// Prefix stored in `calls.consent_note`; `YYYY-MM-DDTHH:MM:SSZ` is appended
/// in SQL as the disclosure timestamp.
pub const CONSENT_NOTE_PREFIX: &str = "AI recording disclosed in greeting at ";

/// Persists the timestamped consent note for an accepted call row
/// (idempotent: a webhook retry keeps the first note).
pub async fn record_note(
    pool: &PgPool,
    tenant: TenantId,
    call_sid: &CallSid,
    alias: &CallerAlias,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO calls (tenant_id, call_sid, alias, consent_note) \
         VALUES ($1, $2, $3, $4 || to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')) \
         ON CONFLICT (tenant_id, call_sid) DO NOTHING",
    )
    .bind(tenant.as_uuid())
    .bind(call_sid.as_str())
    .bind(alias.as_str())
    .bind(CONSENT_NOTE_PREFIX)
    .execute(pool)
    .await?;
    Ok(())
}
