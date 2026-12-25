//! Integration test for screening reason capture persistence (T-056): reason
//! stored on the fixture call, scrubbed before SQL, category counts via the
//! `daily_stats` aggregation and typed error paths. Skips without `DATABASE_URL`.

use std::io::Write;

use async_trait::async_trait;
use memory::{call_by_sid, daily_stats, set_call_reason, Error, MAX_REASON_CHARS};
use pii_guard::MemoryVault;
use ports::pii_vault::{CallerAlias, Error as VaultError, Label, PiiVault, TenantId};
use sqlx::PgPool;
use uuid::Uuid;

struct RawVault;

#[async_trait]
impl PiiVault for RawVault {
    async fn tokenize(
        &self,
        _tenant: TenantId,
        _raw: &str,
        _label: Option<Label>,
    ) -> Result<CallerAlias, VaultError> {
        Err(VaultError::InvalidNumber)
    }

    async fn resolve(&self, _tenant: TenantId, _alias: &CallerAlias) -> Result<String, VaultError> {
        Err(VaultError::UnknownAlias)
    }

    async fn scrub_text(&self, _tenant: TenantId, text: &str) -> Result<String, VaultError> {
        Ok(text.to_owned())
    }
}

fn write_line(line: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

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
    started_at: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO calls (tenant_id, call_sid, alias, mode, started_at, consent_note) \
         VALUES ($1, $2, 'CALLER-1', 'normal', $3::timestamptz, \
                 'AI recording disclosed in greeting')",
    )
    .bind(tenant)
    .bind(call_sid)
    .bind(started_at)
    .execute(pool)
    .await?;
    Ok(())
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

#[tokio::test]
async fn fixture_call_reason_persists_and_aggregation_counts_categories(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant_uuid = seed_tenant(&pool, "reason-capture-test").await?;
    let tenant = TenantId::new(tenant_uuid);
    let vault = MemoryVault::new();
    let tokenized = vault.tokenize(tenant, "9876543210", None).await;
    assert!(tokenized.is_ok(), "tokenize failed: {tokenized:?}");

    let call_one = format!("CA056A{}", Uuid::new_v4());
    let call_two = format!("CA056B{}", Uuid::new_v4());
    let call_three = format!("CA056C{}", Uuid::new_v4());
    insert_consent_call(&pool, tenant_uuid, &call_one, "2026-12-23T10:00:00Z").await?;
    insert_consent_call(&pool, tenant_uuid, &call_two, "2026-12-23T11:00:00Z").await?;
    insert_consent_call(&pool, tenant_uuid, &call_three, "2026-12-23T12:00:00Z").await?;

    let record = set_call_reason(&pool, &vault, tenant, &call_one, " interview ").await?;
    assert_eq!(record.call_sid, call_one);
    assert_eq!(record.reason.as_deref(), Some("interview"));
    set_call_reason(&pool, &vault, tenant, &call_two, "interview").await?;
    set_call_reason(&pool, &vault, tenant, &call_three, "family").await?;

    let fetched = call_by_sid(&pool, tenant, &call_one).await?;
    assert_eq!(
        fetched.and_then(|call| call.reason),
        Some("interview".to_owned())
    );

    let start = "2026-12-23T00:00:00Z".parse::<jiff::Timestamp>()?;
    let end = "2026-12-24T00:00:00Z".parse::<jiff::Timestamp>()?;
    let stats = daily_stats(&pool, tenant, start, end).await?;
    assert_eq!(stats.total_calls, 3);
    assert_eq!(stats.by_reason.get("interview"), Some(&2));
    assert_eq!(stats.by_reason.get("family"), Some(&1));
    assert_eq!(stats.by_reason.len(), 2);
    write_line(&format!(
        "reason fixture call: call_sid={} reason={:?}",
        record.call_sid,
        record.reason.as_deref().unwrap_or("")
    ));
    write_line(&format!(
        "reason aggregation: {}",
        serde_json::to_string(&stats.by_reason)?
    ));

    // Free-text reason with a raw number is scrubbed before SQL.
    let scrubbed = set_call_reason(
        &pool,
        &vault,
        tenant,
        &call_three,
        "Payment due today, call 9876543210",
    )
    .await?;
    let stored = scrubbed.reason.unwrap_or_default();
    assert!(!stored.contains("9876543210"));
    assert!(stored.contains("98xxxx3210"));
    assert!(!has_ten_digit_run(&stored));
    write_line(&format!("reason scrubbed: {stored:?}"));

    cleanup(&pool, tenant_uuid).await;
    Ok(())
}

#[tokio::test]
async fn reason_validation_rejects_missing_call_raw_text_and_bad_fields(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant_uuid = seed_tenant(&pool, "reason-validation-test").await?;
    let tenant = TenantId::new(tenant_uuid);
    let vault = MemoryVault::new();
    let call_sid = format!("CA056V{}", Uuid::new_v4());
    insert_consent_call(&pool, tenant_uuid, &call_sid, "2026-12-23T10:00:00Z").await?;

    assert!(matches!(
        set_call_reason(&pool, &vault, tenant, "CA-MISSING", "interview").await,
        Err(Error::CallNotFound)
    ));
    assert!(matches!(
        set_call_reason(&pool, &vault, tenant, &call_sid, "   ").await,
        Err(Error::InvalidSessionField("reason"))
    ));
    let too_long = "a".repeat(MAX_REASON_CHARS + 1);
    assert!(matches!(
        set_call_reason(&pool, &vault, tenant, &call_sid, &too_long).await,
        Err(Error::InvalidSessionField("reason"))
    ));
    assert!(matches!(
        set_call_reason(&pool, &RawVault, tenant, &call_sid, "call 9876543210").await,
        Err(Error::UnscrubbedText)
    ));
    let unchanged = call_by_sid(&pool, tenant, &call_sid).await?;
    assert_eq!(unchanged.and_then(|call| call.reason), None);

    cleanup(&pool, tenant_uuid).await;
    Ok(())
}
