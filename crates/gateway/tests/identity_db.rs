//! Integration test for inbound caller tokenization against Postgres (T-034):
//! `Vault` tokenizes the raw number into `CALLER-n`, `PgLabels` resolves the
//! label from `contact_labels`, and the resulting `CallerContext` exposes only
//! alias + label + masked. Skips when `DATABASE_URL` is unset.

use base64::Engine;
use gateway::identity::{resolve_caller, PgLabels};
use pii_guard::{MasterKey, TenantId, Vault};
use sqlx::PgPool;
use uuid::Uuid;

const RAW: &str = "+919876543210";

fn master() -> Result<MasterKey, pii_guard::Error> {
    let encoded = base64::engine::general_purpose::STANDARD.encode([9u8; 32]);
    MasterKey::from_base64(&encoded)
}

#[tokio::test]
async fn caller_tokenized_and_label_resolved_from_contact_labels(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant_uuid = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant_uuid)
        .bind("gateway-identity-test")
        .execute(&pool)
        .await?;
    let tenant = TenantId::new(tenant_uuid);
    let vault = Vault::new(pool.clone(), master()?);
    let labels = PgLabels::new(pool.clone());

    // First call start: number → CALLER-1, masked locally, no label yet.
    let first = resolve_caller(tenant, Some(RAW), Some(&vault), &labels).await;
    assert_eq!(first.alias.as_str(), "CALLER-1");
    assert_eq!(first.label, None);
    assert_eq!(first.masked, "91xxxxxx3210");

    // Label seeded in contact_labels (T-042 sync); next call start resolves it.
    sqlx::query("INSERT INTO contact_labels (tenant_id, alias, label) VALUES ($1, $2, $3)")
        .bind(tenant_uuid)
        .bind(first.alias.as_str())
        .bind("Bhai")
        .execute(&pool)
        .await?;
    let second = resolve_caller(tenant, Some(RAW), Some(&vault), &labels).await;
    assert_eq!(second.alias, first.alias);
    assert_eq!(
        second.label.as_ref().map(ports::pii_vault::Label::as_str),
        Some("Bhai")
    );
    assert_eq!(second.masked, "91xxxxxx3210");

    // Context dump is safe: alias/label/masked only, never raw digits.
    let dump = format!("{second:?}");
    assert!(dump.contains("CALLER-1"), "dump: {dump}");
    assert!(dump.contains("Bhai"), "dump: {dump}");
    assert!(!dump.contains("9876543210"), "raw leaked: {dump}");
    assert!(!dump.contains("+91"), "raw leaked: {dump}");

    // Cleanup test rows.
    let _ = sqlx::query("DELETE FROM contact_labels WHERE tenant_id = $1")
        .bind(tenant_uuid)
        .execute(&pool)
        .await;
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
