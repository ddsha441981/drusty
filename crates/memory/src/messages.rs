//! Structured message-taking persistence (T-053; ADR-007, ADR-009).
//!
//! [`save_message`] writes one `messages` row per call in a transaction:
//! it requires the existing consent-note `calls` row (T-038), copies that
//! `consent_note` onto the message, scrubs reason and callback preference
//! through [`PiiVault::scrub_text`] and refuses any surviving raw-number run
//! (G8). It also syncs the digest hook by raising `calls.urgency_max` with
//! `GREATEST(...)` so the daily digest's notable list (T-057) surfaces the
//! call. Reading back is available through [`message_by_call_sid`].

use ports::pii_vault::{PiiVault, TenantId};
use serde::Serialize;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::calls::{MAX_CONSENT_NOTE_CHARS, MAX_URGENCY};
use crate::labels::validate_alias;
use crate::{has_raw_digit_run, Error};

/// Maximum characters accepted for a captured reason or callback preference.
pub const MAX_MESSAGE_FIELD_CHARS: usize = 1_024;
/// Maximum characters accepted in a contact label.
const MAX_LABEL_CHARS: usize = 64;
/// Maximum masked-number length.
const MAX_MASKED_CHARS: usize = 32;
/// Maximum call-session identifier length.
const MAX_CALL_SID_CHARS: usize = 128;

/// New structured message ready to persist for one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMessage {
    /// Provider call identifier whose consent row already exists.
    pub call_sid: String,
    /// Caller alias token (`CALLER-n`).
    pub alias: String,
    /// Contact label, when known (no raw digit run).
    pub label: Option<String>,
    /// Masked caller number (for example `97xxxx3435`).
    pub masked: String,
    /// Caller's reason — scrubbed before SQL.
    pub reason: String,
    /// Caller's callback preference — scrubbed before SQL.
    pub callback_pref: String,
    /// Highest urgency scored (0 none, 1 low, 2 medium, 3 high).
    pub urgency: u8,
}

/// Stored message row (PII-safe: scrubbed fields + consent note).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageRecord {
    /// Message row id.
    pub id: Uuid,
    /// Owning call id.
    pub call_id: Uuid,
    /// Provider call identifier.
    pub call_sid: String,
    /// Caller alias token.
    pub alias: String,
    /// Contact label, when known.
    pub label: Option<String>,
    /// Masked caller number.
    pub masked: String,
    /// Scrubbed caller reason.
    pub reason: String,
    /// Scrubbed callback preference.
    pub callback_pref: String,
    /// Highest urgency value 0..=3.
    pub urgency: i32,
    /// Consent disclosure note copied from the call row.
    pub consent_note: String,
    /// Creation time rendered by Postgres as text.
    pub created_at: String,
}

/// Persists one structured message for a tenant's call and raises the call's
/// `urgency_max` digest hook. Idempotent per `(tenant_id, call_id)` (upsert).
/// Missing consent-note call → [`Error::CallNotFound`]; raw numbers in
/// scrubbed text → [`Error::UnscrubbedText`].
pub async fn save_message(
    pool: &PgPool,
    vault: &dyn PiiVault,
    tenant: TenantId,
    message: &NewMessage,
) -> Result<MessageRecord, Error> {
    validate_identity(message)?;
    let reason = scrub_field(vault, tenant, &message.reason).await?;
    let callback_pref = scrub_field(vault, tenant, &message.callback_pref).await?;
    let urgency = i32::from(message.urgency);

    let mut tx = pool.begin().await?;
    let call = sqlx::query(
        "SELECT id, alias, consent_note FROM calls \
         WHERE tenant_id = $1 AND call_sid = $2 FOR UPDATE",
    )
    .bind(tenant.as_uuid())
    .bind(&message.call_sid)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::CallNotFound)?;
    let call_id: Uuid = call.try_get("id")?;
    let call_alias: String = call.try_get("alias")?;
    if call_alias != message.alias {
        return Err(Error::InvalidMessageField("alias"));
    }
    let consent_note: String = call.try_get("consent_note")?;
    let consent_trimmed = consent_note.trim();
    if consent_trimmed.is_empty() || consent_trimmed.chars().count() > MAX_CONSENT_NOTE_CHARS {
        return Err(Error::InvalidMessageField("consent_note"));
    }
    if has_raw_digit_run(consent_trimmed) {
        return Err(Error::RawNumberRejected);
    }

    let row = sqlx::query(
        "INSERT INTO messages \
            (tenant_id, call_id, alias, label, masked, reason, callback_pref, urgency, consent_note) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
         ON CONFLICT (tenant_id, call_id) DO UPDATE SET \
            alias = EXCLUDED.alias, \
            label = EXCLUDED.label, \
            masked = EXCLUDED.masked, \
            reason = EXCLUDED.reason, \
            callback_pref = EXCLUDED.callback_pref, \
            urgency = EXCLUDED.urgency, \
            consent_note = EXCLUDED.consent_note \
         RETURNING id, call_id, alias, label, masked, reason, callback_pref, urgency, \
                   consent_note, created_at::text AS created_at",
    )
    .bind(tenant.as_uuid())
    .bind(call_id)
    .bind(&message.alias)
    .bind(&message.label)
    .bind(&message.masked)
    .bind(&reason)
    .bind(&callback_pref)
    .bind(urgency)
    .bind(consent_trimmed)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE calls SET urgency_max = GREATEST(urgency_max, $2) \
         WHERE tenant_id = $1 AND id = $3",
    )
    .bind(tenant.as_uuid())
    .bind(urgency)
    .bind(call_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    message_from_row(&row, &message.call_sid)
}

/// Fetches a call's stored message by provider `call_sid`, if any.
pub async fn message_by_call_sid(
    pool: &PgPool,
    tenant: TenantId,
    call_sid: &str,
) -> Result<Option<MessageRecord>, Error> {
    let row = sqlx::query(
        "SELECT m.id, m.call_id, c.call_sid, m.alias, m.label, m.masked, m.reason, \
                m.callback_pref, m.urgency, m.consent_note, m.created_at::text AS created_at \
         FROM messages m \
         JOIN calls c ON c.id = m.call_id AND c.tenant_id = m.tenant_id \
         WHERE m.tenant_id = $1 AND c.call_sid = $2",
    )
    .bind(tenant.as_uuid())
    .bind(call_sid)
    .fetch_optional(pool)
    .await?;
    match row {
        Some(row) => {
            let stored_call_sid: String = row.try_get("call_sid")?;
            Ok(Some(message_from_row(&row, &stored_call_sid)?))
        }
        None => Ok(None),
    }
}

fn validate_identity(message: &NewMessage) -> Result<(), Error> {
    let call_sid = message.call_sid.as_str();
    if call_sid.is_empty()
        || call_sid != call_sid.trim()
        || call_sid.chars().count() > MAX_CALL_SID_CHARS
        || call_sid
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(Error::InvalidMessageField("call_sid"));
    }
    validate_alias(&message.alias)?;
    if let Some(label) = &message.label {
        let trimmed = label.trim();
        if trimmed.is_empty()
            || trimmed.chars().count() > MAX_LABEL_CHARS
            || has_raw_digit_run(trimmed)
        {
            return Err(Error::InvalidMessageField("label"));
        }
    }
    if message.masked.is_empty()
        || message.masked.chars().count() > MAX_MASKED_CHARS
        || has_raw_digit_run(&message.masked)
    {
        return Err(Error::InvalidMessageField("masked"));
    }
    if message.urgency > MAX_URGENCY {
        return Err(Error::InvalidMessageField("urgency"));
    }
    Ok(())
}

async fn scrub_field(vault: &dyn PiiVault, tenant: TenantId, text: &str) -> Result<String, Error> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_MESSAGE_FIELD_CHARS {
        return Err(Error::InvalidMessageField("message_text"));
    }
    let masked = vault.scrub_text(tenant, trimmed).await?;
    if has_raw_digit_run(&masked) {
        return Err(Error::UnscrubbedText);
    }
    let masked = masked.trim();
    if masked.is_empty() || masked.chars().count() > MAX_MESSAGE_FIELD_CHARS {
        return Err(Error::InvalidMessageField("message_text"));
    }
    Ok(masked.to_owned())
}

fn message_from_row(row: &PgRow, call_sid: &str) -> Result<MessageRecord, Error> {
    Ok(MessageRecord {
        id: row.try_get("id")?,
        call_id: row.try_get("call_id")?,
        call_sid: call_sid.to_owned(),
        alias: row.try_get("alias")?,
        label: row.try_get("label")?,
        masked: row.try_get("masked")?,
        reason: row.try_get("reason")?,
        callback_pref: row.try_get("callback_pref")?,
        urgency: row.try_get("urgency")?,
        consent_note: row.try_get("consent_note")?,
        created_at: row.try_get("created_at")?,
    })
}
