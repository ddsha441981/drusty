//! Integration test for message-taking persistence (T-053): complete message
//! row with consent note, PII scrubbing, calls.urgency_max digest hook and
//! error paths. Skips without `DATABASE_URL`.

use std::io::Write;

use async_trait::async_trait;
use memory::{
    daily_stats, message_by_call_sid, save_message, Error, NewMessage, MAX_MESSAGE_FIELD_CHARS,
};
use pii_guard::MemoryVault;
use ports::pii_vault::{CallerAlias, Error as VaultError, Label, PiiVault, TenantId};
use sqlx::PgPool;
use uuid::Uuid;

fn has_ten_digit_run(text: &str) -> bool {
    let mut digits = 0usize;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            digits += 1;
            if digits >= 10 {
                return true;
            }
        } else {
            digits = 0;
        }
    }
    false
}

fn write_line(line: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

async fn seed_tenant(pool: &PgPool, name: &str) -> Result<Uuid, sqlx::Error> {
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind(name)
        .execute(pool)
        .await?;
    Ok(tenant)
}

async fn insert_consent_call(
    pool: &PgPool,
    tenant: Uuid,
    call_sid: &str,
    consent_note: &str,
) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO calls (tenant_id, call_sid, alias, mode, started_at, consent_note) \
         VALUES ($1, $2, 'CALLER-1', 'normal', '2026-12-23T10:00:00Z'::timestamptz, $3) \
         RETURNING id",
    )
    .bind(tenant)
    .bind(call_sid)
    .bind(consent_note)
    .fetch_one(pool)
    .await
}

async fn cleanup(pool: &PgPool, tenant: Uuid) {
    let _ = sqlx::query("DELETE FROM calls WHERE tenant_id = $1")
        .bind(tenant)
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(pool)
        .await;
}

fn fixture(call_sid: &str) -> NewMessage {
    NewMessage {
        call_sid: call_sid.to_owned(),
        alias: "CALLER-1".to_owned(),
        label: Some("Family".to_owned()),
        masked: "97xxxx3435".to_owned(),
        reason: "Payment due today, call me on 9876543210 urgently".to_owned(),
        callback_pref: "After 6 pm at 87654 32109".to_owned(),
        urgency: 3,
    }
}

#[tokio::test]
async fn message_row_is_complete_scrubbed_with_consent_and_digest_hook(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant_uuid = seed_tenant(&pool, "messages-test").await?;
    let tenant = TenantId::new(tenant_uuid);
    let vault = MemoryVault::new();
    let tokenized = vault.tokenize(tenant, "9876543210", None).await;
    assert!(tokenized.is_ok(), "tokenize failed: {tokenized:?}");

    let call_sid = format!("CA053{}", Uuid::new_v4());
    let consent_note = "AI recording disclosed in greeting at 2026-12-23T10:00:00Z";
    let call_id = insert_consent_call(&pool, tenant_uuid, &call_sid, consent_note).await?;
    let mut message = fixture(&call_sid);
    assert!(message.reason.chars().count() <= MAX_MESSAGE_FIELD_CHARS);

    let record = save_message(&pool, &vault, tenant, &message).await?;
    assert_eq!(record.call_id, call_id);
    assert_eq!(record.call_sid, call_sid);
    assert_eq!(record.alias, "CALLER-1");
    assert_eq!(record.label.as_deref(), Some("Family"));
    assert_eq!(record.masked, "97xxxx3435");
    assert_eq!(record.urgency, 3);
    assert_eq!(record.consent_note, consent_note);
    assert!(!record.created_at.is_empty());
    assert!(!record.reason.contains("9876543210"));
    assert!(record.reason.contains("98xxxx3210"));
    assert!(record.reason.contains("urgently"));
    assert!(!record.callback_pref.contains("87654 32109"));
    assert!(record.callback_pref.contains("87xxxx2109"));
    for text in [&record.reason, &record.callback_pref, &record.consent_note] {
        assert!(!has_ten_digit_run(text), "raw digit run: {text}");
    }

    // Stored row matches the returned record (complete structured fields).
    let row = sqlx::query(
        "SELECT call_id, alias, label, masked, reason, callback_pref, urgency, consent_note \
         FROM messages WHERE id = $1",
    )
    .bind(record.id)
    .fetch_one(&pool)
    .await?;
    let stored_call_id: Uuid = sqlx::Row::try_get(&row, "call_id")?;
    let stored_alias: String = sqlx::Row::try_get(&row, "alias")?;
    let stored_label: Option<String> = sqlx::Row::try_get(&row, "label")?;
    let stored_masked: String = sqlx::Row::try_get(&row, "masked")?;
    let stored_reason: String = sqlx::Row::try_get(&row, "reason")?;
    let stored_callback: String = sqlx::Row::try_get(&row, "callback_pref")?;
    let stored_urgency: i32 = sqlx::Row::try_get(&row, "urgency")?;
    let stored_consent: String = sqlx::Row::try_get(&row, "consent_note")?;
    assert_eq!(stored_call_id, call_id);
    assert_eq!(stored_alias, "CALLER-1");
    assert_eq!(stored_label.as_deref(), Some("Family"));
    assert_eq!(stored_masked, "97xxxx3435");
    assert_eq!(stored_reason, record.reason);
    assert_eq!(stored_callback, record.callback_pref);
    assert_eq!(stored_urgency, 3);
    assert_eq!(stored_consent, consent_note);

    // Digest hook: calls.urgency_max raised so daily notable list sees it.
    let urgency_max: i32 =
        sqlx::query_scalar("SELECT urgency_max FROM calls WHERE tenant_id = $1 AND id = $2")
            .bind(tenant_uuid)
            .bind(call_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(urgency_max, 3);
    let start = "2026-12-23T00:00:00Z".parse::<jiff::Timestamp>()?;
    let end = "2026-12-24T00:00:00Z".parse::<jiff::Timestamp>()?;
    let stats = daily_stats(&pool, tenant, start, end).await?;
    assert_eq!(stats.total_calls, 1);
    assert_eq!(stats.notable.len(), 1);
    if let [notable] = stats.notable.as_slice() {
        assert_eq!(notable.alias, "CALLER-1");
        assert_eq!(notable.urgency_max, 3);
    }

    // Read helper returns the same full record.
    assert_eq!(
        message_by_call_sid(&pool, tenant, &call_sid).await?,
        Some(record.clone())
    );
    write_line(&format!("message row: {}", serde_json::to_string(&record)?));

    // Idempotent per call: re-save updates the same row; urgency_max keeps max.
    message.reason = "Updated reason after callback".to_owned();
    message.urgency = 1;
    let updated = save_message(&pool, &vault, tenant, &message).await?;
    assert_eq!(updated.id, record.id);
    assert_eq!(updated.reason, "Updated reason after callback");
    assert_eq!(updated.urgency, 1);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM messages WHERE tenant_id = $1")
        .bind(tenant_uuid)
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 1);
    let urgency_after: i32 =
        sqlx::query_scalar("SELECT urgency_max FROM calls WHERE tenant_id = $1 AND id = $2")
            .bind(tenant_uuid)
            .bind(call_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(urgency_after, 3, "digest hook must keep the max urgency");

    cleanup(&pool, tenant_uuid).await;
    Ok(())
}

struct PassThroughVault;

#[async_trait]
impl PiiVault for PassThroughVault {
    async fn tokenize(
        &self,
        _tenant: TenantId,
        raw: &str,
        _label: Option<Label>,
    ) -> Result<CallerAlias, VaultError> {
        Ok(CallerAlias::new(raw))
    }

    async fn resolve(&self, _tenant: TenantId, alias: &CallerAlias) -> Result<String, VaultError> {
        Ok(alias.as_str().to_owned())
    }

    async fn scrub_text(&self, _tenant: TenantId, text: &str) -> Result<String, VaultError> {
        Ok(text.to_owned())
    }
}

#[tokio::test]
async fn message_validation_rejects_missing_call_raw_text_and_bad_fields(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant_uuid = seed_tenant(&pool, "messages-errors-test").await?;
    let tenant = TenantId::new(tenant_uuid);
    let vault = MemoryVault::new();
    let missing_sid = format!("CA053M{}", Uuid::new_v4());
    let missing = fixture(&missing_sid);
    assert!(matches!(
        save_message(&pool, &vault, tenant, &missing).await,
        Err(Error::CallNotFound)
    ));

    let call_sid = format!("CA053E{}", Uuid::new_v4());
    insert_consent_call(
        &pool,
        tenant_uuid,
        &call_sid,
        "AI recording disclosed in greeting at 2026-12-23T10:00:00Z",
    )
    .await?;
    let mut message = fixture(&call_sid);
    message.urgency = 4;
    assert!(matches!(
        save_message(&pool, &vault, tenant, &message).await,
        Err(Error::InvalidMessageField("urgency"))
    ));
    message.urgency = 3;
    message.masked = "9876543210".to_owned();
    assert!(matches!(
        save_message(&pool, &vault, tenant, &message).await,
        Err(Error::InvalidMessageField("masked"))
    ));
    message.masked = "97xxxx3435".to_owned();
    // PassThroughVault leaves the raw number in place → refused before SQL.
    assert!(matches!(
        save_message(&pool, &PassThroughVault, tenant, &message).await,
        Err(Error::UnscrubbedText)
    ));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM messages WHERE tenant_id = $1")
        .bind(tenant_uuid)
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 0);
    let urgency_max: i32 =
        sqlx::query_scalar("SELECT urgency_max FROM calls WHERE tenant_id = $1 AND call_sid = $2")
            .bind(tenant_uuid)
            .bind(&call_sid)
            .fetch_one(&pool)
            .await?;
    assert_eq!(urgency_max, 0);
    cleanup(&pool, tenant_uuid).await;
    Ok(())
}
