//! DB-backed vault CRUD + at-rest ciphertext check (T-016).
//!
//! Needs `DATABASE_URL` with the migrations applied (CI postgres service);
//! the test skips itself when `DATABASE_URL` is unset.

use base64::Engine;
use router::vault::{Error, KeyStore, MasterKey, SecretKey};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

const PERSONAL_TENANT: &str = "00000000-0000-0000-0000-000000000001";
const PLAINTEXT: &str = "sk-test-PLAINTEXT-1234567890-abcd";

async fn insert_provider(pool: &PgPool, tenant: Uuid) -> Result<Uuid, sqlx::Error> {
    let name = format!("vault-test-{}", Uuid::new_v4());
    let row: PgRow = sqlx::query(
        "INSERT INTO providers (tenant_id, name, base_url, kind) \
         VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(tenant)
    .bind(name)
    .bind("https://example.test")
    .bind("llm")
    .fetch_one(pool)
    .await?;
    row.try_get("id")
}

async fn raw_key_enc(pool: &PgPool, id: Uuid) -> Result<Vec<u8>, sqlx::Error> {
    let row: PgRow = sqlx::query("SELECT key_enc FROM keys WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await?;
    row.try_get("key_enc")
}

fn master_with(byte: u8) -> Result<MasterKey, String> {
    let raw = base64::engine::general_purpose::STANDARD.encode([byte; 32]);
    MasterKey::from_base64(&raw).map_err(|err| err.to_string())
}

#[tokio::test]
async fn vault_db_round_trip_hides_plaintext_at_rest() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::parse_str(PERSONAL_TENANT)?;
    let provider_id = insert_provider(&pool, tenant).await?;
    let store = KeyStore::new(pool.clone(), master_with(5)?);
    let wrong = KeyStore::new(pool.clone(), master_with(6)?);
    let secret = SecretKey::new(PLAINTEXT);

    // Create → masked view.
    let created = store
        .create(tenant, provider_id, "primary", &secret)
        .await?;
    assert_eq!(created.provider_id, provider_id);
    assert_eq!(created.tenant_id, tenant);
    assert_eq!(created.label, "primary");
    assert_eq!(created.masked, "****abcd");
    assert!(created.enabled);

    // API-level masked contract: JSON carries only the mask.
    let json = serde_json::to_string(&created)?;
    assert!(json.contains("\"masked\":\"****abcd\""), "json: {json}");
    assert!(!json.contains("PLAINTEXT"), "json: {json}");
    assert!(!json.contains("key_enc"), "json: {json}");

    // At-rest bytes: ciphertext only, no plaintext key anywhere in the blob.
    let blob = raw_key_enc(&pool, created.id).await?;
    assert!(!blob
        .windows(PLAINTEXT.len())
        .any(|w| w == PLAINTEXT.as_bytes()));
    assert_ne!(blob.as_slice(), PLAINTEXT.as_bytes());
    assert!(blob.len() > 12);

    // Reveal round-trips the exact secret.
    let revealed = store.reveal(tenant, created.id).await?;
    assert_eq!(revealed.expose(), PLAINTEXT);

    // Wrong master key cannot decrypt.
    assert!(matches!(
        wrong.reveal(tenant, created.id).await,
        Err(Error::Decrypt)
    ));

    // Tenant scoping: another tenant sees nothing.
    let other_tenant = Uuid::from_u128(0xffff_ffff_ffff_ffff_ffff_ffff_ffff_fffe);
    assert!(matches!(
        store.get(other_tenant, created.id).await,
        Err(Error::NotFound)
    ));

    // List shows the masked view.
    let listed = store.list(tenant).await?;
    assert!(listed
        .iter()
        .any(|k| k.id == created.id && k.masked == "****abcd"));

    // Update enabled flag, then delete.
    let disabled = store.set_enabled(tenant, created.id, false).await?;
    assert!(!disabled.enabled);
    assert_eq!(disabled.masked, "****abcd");
    assert!(store.delete(tenant, created.id).await?);
    assert!(matches!(
        store.get(tenant, created.id).await,
        Err(Error::NotFound)
    ));
    assert!(!store.delete(tenant, created.id).await?);

    // Cleanup the test provider row.
    let _ = sqlx::query("DELETE FROM providers WHERE id = $1")
        .bind(provider_id)
        .execute(&pool)
        .await;
    Ok(())
}
