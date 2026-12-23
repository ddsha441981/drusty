//! G8 PII-in-storage integration test (T-037): scrubbed transcript writes,
//! DB dump grep, schema re-id / raw column absence, and owner export auth.
//! Skips when `DATABASE_URL` is unset.

use std::sync::Arc;

use memory::{export_call, Error, TranscriptRole, TranscriptStore};
use pii_guard::MemoryVault;
use ports::pii_vault::{CallerAlias, Error as VaultError, Label, PiiVault, TenantId};
use sqlx::PgPool;
use uuid::Uuid;

const RAW_NUMBERS: &[&str] = &[
    "9876543210",
    "98765 43210",
    "98765-43210",
    "+91 98765 43210",
    "09876543210",
    "87654 32109",
];

const FIXTURES: &[(TranscriptRole, &str)] = &[
    (
        TranscriptRole::Caller,
        "Mera number 9876543210 hai, callback karna.",
    ),
    (
        TranscriptRole::Assistant,
        "Main CALLER-1 ke saath baat kar raha hoon, number +91 98765 43210.",
    ),
    (
        TranscriptRole::Caller,
        "Office 98765-43210 ya 09876543210 try karo.",
    ),
    (
        TranscriptRole::Caller,
        "OTP sirf 12345 hai, number 87654 32109 hai.",
    ),
];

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

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM calls WHERE tenant_id = $1")
        .bind(tenant)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
async fn g8_scrubbed_transcripts_dump_and_export() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant_uuid = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant_uuid)
        .bind("memory-g8-test")
        .execute(&pool)
        .await?;
    let tenant = TenantId::new(tenant_uuid);

    let call_id: Uuid = sqlx::query_scalar(
        "INSERT INTO calls (tenant_id, call_sid, alias, consent_note) \
         VALUES ($1, $2, 'CALLER-1', 'recorded by AI assistant') RETURNING id",
    )
    .bind(tenant_uuid)
    .bind(format!("CA{}", Uuid::new_v4()))
    .fetch_one(&pool)
    .await?;

    let vault = Arc::new(MemoryVault::new());
    let tokenized = vault.tokenize(tenant, "9876543210", None).await;
    assert!(tokenized.is_ok(), "tokenize failed: {tokenized:?}");

    let store = TranscriptStore::new(pool.clone(), vault.clone());
    for (role, text) in FIXTURES {
        let appended = store.append(tenant, call_id, *role, text).await;
        assert!(appended.is_ok(), "append failed: {appended:?}");
        if let Ok(row) = appended {
            assert!(!has_ten_digit_run(&row.text_masked));
            for raw in RAW_NUMBERS {
                assert!(
                    !row.text_masked.contains(raw),
                    "raw number leaked into stored row: {}",
                    row.text_masked
                );
            }
        }
    }

    // G8: SELECT text_masked + full row dump contain zero raw sequences.
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT text_masked FROM transcripts WHERE tenant_id = $1 ORDER BY ts, id",
    )
    .bind(tenant_uuid)
    .fetch_all(&pool)
    .await?;
    assert_eq!(rows.len(), FIXTURES.len());
    // Dump every stored text column. UUID/timestamp metadata columns are
    // excluded because a random hex UUID segment can contain a 10-digit run.
    let dump: Vec<String> = sqlx::query_scalar(
        "SELECT role || '|' || text_masked \
         FROM transcripts WHERE tenant_id = $1",
    )
    .bind(tenant_uuid)
    .fetch_all(&pool)
    .await?;
    for row in &rows {
        assert!(!has_ten_digit_run(row), "raw run in text_masked: {row}");
    }
    for line in &dump {
        assert!(!has_ten_digit_run(line), "raw run in dump: {line}");
        for raw in RAW_NUMBERS {
            assert!(!line.contains(raw), "raw number in dump: {line}");
        }
    }
    assert!(rows.iter().any(|text| text.contains("98xxxx3210")));
    assert!(rows.iter().any(|text| text.contains("CALLER-1")));

    // Re-id map / raw columns are absent from the public schema.
    let suspicious_columns: Vec<String> = sqlx::query_scalar(
        "SELECT table_name || '.' || column_name FROM information_schema.columns \
         WHERE table_schema = 'public' \
           AND (column_name ILIKE '%raw%' OR column_name ILIKE '%reid%' OR column_name ILIKE '%re_id%')",
    )
    .fetch_all(&pool)
    .await?;
    assert!(
        suspicious_columns.is_empty(),
        "suspicious columns: {suspicious_columns:?}"
    );
    let reid_tables: Vec<String> = sqlx::query_scalar(
        "SELECT tablename FROM pg_tables \
         WHERE schemaname = 'public' AND (tablename ILIKE '%reid%' OR tablename ILIKE '%re_id%')",
    )
    .fetch_all(&pool)
    .await?;
    assert!(
        reid_tables.is_empty(),
        "re-id tables present: {reid_tables:?}"
    );

    // Unauthenticated export: masked only, no resolved raw digits.
    let masked_export = export_call(&pool, tenant, call_id, false, Some(vault.as_ref())).await?;
    assert!(masked_export.masked);
    assert_eq!(masked_export.alias, "CALLER-1");
    assert_eq!(masked_export.transcripts.len(), FIXTURES.len());
    for line in &masked_export.transcripts {
        assert!(
            !has_ten_digit_run(&line.text),
            "raw in unauth export: {}",
            line.text
        );
        assert!(
            !line.text.contains("9876543210"),
            "raw in unauth export: {}",
            line.text
        );
    }
    assert!(masked_export
        .transcripts
        .iter()
        .any(|line| line.text.contains("CALLER-1")));

    // Authenticated export without a vault still stays masked.
    let no_vault_export = export_call(&pool, tenant, call_id, true, None).await?;
    assert!(no_vault_export.masked);
    assert!(no_vault_export
        .transcripts
        .iter()
        .all(|line| !line.text.contains("9876543210")));

    // Authenticated owner export resolves CALLER-1 through the vault.
    let owner_export = export_call(&pool, tenant, call_id, true, Some(vault.as_ref())).await?;
    assert!(!owner_export.masked);
    assert!(owner_export
        .transcripts
        .iter()
        .any(|line| line.text.contains("9876543210")));
    assert!(owner_export
        .transcripts
        .iter()
        .all(|line| !line.text.contains("CALLER-1")));

    // Unknown call is a typed not-found error.
    let missing = export_call(&pool, tenant, Uuid::new_v4(), false, None).await;
    assert!(matches!(missing, Err(Error::CallNotFound)));

    cleanup(&pool, tenant_uuid).await?;
    Ok(())
}

struct RawVault;

#[async_trait::async_trait]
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

#[tokio::test]
async fn g8_unscrubbed_vault_output_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant_uuid = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant_uuid)
        .bind("memory-g8-refuse-test")
        .execute(&pool)
        .await?;
    let tenant = TenantId::new(tenant_uuid);
    let call_id: Uuid = sqlx::query_scalar(
        "INSERT INTO calls (tenant_id, call_sid, alias, consent_note) \
         VALUES ($1, $2, 'CALLER-1', 'recorded by AI assistant') RETURNING id",
    )
    .bind(tenant_uuid)
    .bind(format!("CB{}", Uuid::new_v4()))
    .fetch_one(&pool)
    .await?;
    let store = TranscriptStore::new(pool.clone(), Arc::new(RawVault));
    let result = store
        .append(tenant, call_id, TranscriptRole::Caller, "call 9876543210")
        .await;
    assert!(matches!(result, Err(Error::UnscrubbedText)));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM transcripts WHERE call_id = $1")
        .bind(call_id)
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 0);
    cleanup(&pool, tenant_uuid).await?;
    Ok(())
}
