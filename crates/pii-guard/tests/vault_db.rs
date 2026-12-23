//! Round-trip, scrubbing, tenant isolation and at-rest ciphertext checks for
//! the PII vault (T-033). DB tests skip themselves when `DATABASE_URL` is
//! unset; the in-memory tests always run.

use base64::Engine;
use pii_guard::{CallerAlias, Error, Label, MasterKey, MemoryVault, PiiVault, TenantId, Vault};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

const RAW: &str = "9876543210";
const RAW_TWO: &str = "+919812345678";

fn master_with(byte: u8) -> Result<MasterKey, Error> {
    let encoded = base64::engine::general_purpose::STANDARD.encode([byte; 32]);
    MasterKey::from_base64(&encoded)
}

#[tokio::test]
async fn memory_vault_round_trip_and_isolation() -> Result<(), Box<dyn std::error::Error>> {
    let vault = MemoryVault::new();
    let tenant = TenantId::new(Uuid::from_u128(1));
    let other = TenantId::new(Uuid::from_u128(2));

    let alias = vault
        .tokenize(tenant, RAW, Some(Label::new("Bhai")))
        .await?;
    assert_eq!(alias.as_str(), "CALLER-1");
    assert_eq!(vault.resolve(tenant, &alias).await?, RAW);

    // Same number → same alias (idempotent).
    let again = vault.tokenize(tenant, RAW, None).await?;
    assert_eq!(again, alias);
    let second = vault.tokenize(tenant, RAW_TWO, None).await?;
    assert_eq!(second.as_str(), "CALLER-2");

    // Invalid input is rejected without echoing the number.
    assert!(matches!(
        vault.tokenize(tenant, "12345", None).await,
        Err(Error::InvalidNumber)
    ));

    // Tenant isolation and unknown alias.
    assert!(matches!(
        vault.resolve(other, &alias).await,
        Err(Error::UnknownAlias)
    ));
    let other_alias = vault.tokenize(other, RAW, None).await?;
    assert_eq!(other_alias.as_str(), "CALLER-1");
    assert_eq!(vault.resolve(other, &other_alias).await?, RAW);

    // Scrubbing masks 10-digit runs and leaves text intact.
    let scrubbed = vault.scrub_text(tenant, "Call 9876543210 now").await?;
    assert_eq!(scrubbed, "Call 98xxxx3210 now");
    Ok(())
}

async fn raw_enc_real(pool: &PgPool, tenant: Uuid, alias: &str) -> Result<Vec<u8>, sqlx::Error> {
    let row: PgRow =
        sqlx::query("SELECT enc_real FROM pii_map WHERE tenant_id = $1 AND alias = $2")
            .bind(tenant)
            .bind(alias)
            .fetch_one(pool)
            .await?;
    row.try_get("enc_real")
}

#[tokio::test]
async fn vault_db_round_trip_and_no_plaintext_at_rest() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant_uuid = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant_uuid)
        .bind("pii-guard-test")
        .execute(&pool)
        .await?;
    let tenant = TenantId::new(tenant_uuid);
    let other = TenantId::new(Uuid::new_v4());
    let vault = Vault::new(pool.clone(), master_with(7)?);
    let wrong_key = Vault::new(pool.clone(), master_with(8)?);

    // Tokenize is idempotent and allocates CALLER-n per tenant.
    let alias = vault
        .tokenize(tenant, RAW, Some(Label::new("Bhai")))
        .await?;
    assert_eq!(alias.as_str(), "CALLER-1");
    let again = vault.tokenize(tenant, RAW, None).await?;
    assert_eq!(again, alias);
    let second = vault.tokenize(tenant, RAW_TWO, None).await?;
    assert_eq!(second.as_str(), "CALLER-2");

    // Resolve round-trips the exact raw number.
    assert_eq!(vault.resolve(tenant, &alias).await?, RAW);
    assert_eq!(vault.resolve(tenant, &second).await?, RAW_TWO);

    // No plaintext at rest: enc_real is a nonce‖ciphertext blob with no raw
    // bytes anywhere in it, and the wrong master key cannot decrypt.
    let blob = raw_enc_real(&pool, tenant_uuid, alias.as_str()).await?;
    assert!(blob.len() > 12);
    assert!(!blob.windows(RAW.len()).any(|w| w == RAW.as_bytes()));
    assert_ne!(blob.as_slice(), RAW.as_bytes());
    assert!(matches!(
        wrong_key.resolve(tenant, &alias).await,
        Err(Error::Decrypt)
    ));

    // Tenant scoping: another tenant cannot resolve this alias.
    assert!(matches!(
        vault.resolve(other, &alias).await,
        Err(Error::UnknownAlias)
    ));

    // Scrubbing through the DB-backed vault.
    let scrubbed = vault.scrub_text(tenant, "Call 9876543210 now").await?;
    assert_eq!(scrubbed, "Call 98xxxx3210 now");
    assert!(!scrubbed.contains(RAW));

    // Unknown / malformed aliases behave typed.
    assert!(matches!(
        vault.tokenize(tenant, "abc", None).await,
        Err(Error::InvalidNumber)
    ));
    assert!(matches!(
        vault
            .resolve(tenant, &CallerAlias::new("CALLER-9999"))
            .await,
        Err(Error::UnknownAlias)
    ));

    // Cleanup test rows.
    let _ = sqlx::query("DELETE FROM pii_map WHERE tenant_id = $1")
        .bind(tenant_uuid)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant_uuid)
        .execute(&pool)
        .await;
    Ok(())
}
