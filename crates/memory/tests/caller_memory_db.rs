//! E2E test for caller memory queries (T-046): `recent_caller_history`
//! returns the latest summaries for one alias newest-first, honours the depth
//! limit (0 returns empty, capped at MAX_CALLER_MEMORY_SUMMARIES), rejects
//! invalid aliases, isolates tenants, and sees rows written by `save_summary`.
//! Skips without `DATABASE_URL`.

use memory::{recent_caller_history, save_summary, CallSummary, MAX_CALLER_MEMORY_SUMMARIES};
use ports::pii_vault::TenantId;
use sqlx::PgPool;
use uuid::Uuid;

async fn seed_tenant(pool: &PgPool, name: &str) -> Result<Uuid, sqlx::Error> {
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind(name)
        .execute(pool)
        .await?;
    Ok(tenant)
}

async fn insert_history(
    pool: &PgPool,
    tenant: Uuid,
    alias: &str,
    summary: &str,
    ts: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO caller_history (tenant_id, alias, summary, ts) \
         VALUES ($1, $2, $3, $4::timestamptz)",
    )
    .bind(tenant)
    .bind(alias)
    .bind(summary)
    .bind(ts)
    .execute(pool)
    .await?;
    Ok(())
}

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    for table in ["caller_history", "calls"] {
        let sql = format!("DELETE FROM {table} WHERE tenant_id = $1");
        sqlx::query(&sql).bind(tenant).execute(pool).await?;
    }
    sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
async fn recent_caller_history_orders_caps_and_isolates() -> Result<(), Box<dyn std::error::Error>>
{
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = seed_tenant(&pool, "caller-memory-test").await?;
    let other = seed_tenant(&pool, "caller-memory-other").await?;
    let tenant_id = TenantId::new(tenant);

    // Six history rows for CALLER-1, oldest to newest, beyond the cap of 5.
    for i in 1..=6 {
        let summary = format!("Caller history summary number {i}.");
        let ts = format!("2026-01-0{i}T10:00:00Z");
        insert_history(&pool, tenant, "CALLER-1", &summary, &ts).await?;
    }
    insert_history(
        &pool,
        tenant,
        "CALLER-2",
        "Other caller summary.",
        "2026-01-09T10:00:00Z",
    )
    .await?;
    insert_history(
        &pool,
        other,
        "CALLER-1",
        "Other tenant summary.",
        "2026-01-09T10:00:00Z",
    )
    .await?;

    // Default depth 2 → the two newest, newest first.
    let two = recent_caller_history(&pool, tenant_id, "CALLER-1", 2).await?;
    assert_eq!(
        two,
        vec![
            "Caller history summary number 6.".to_owned(),
            "Caller history summary number 5.".to_owned()
        ]
    );

    // Depth 0 disables cleanly without returning rows.
    let none = recent_caller_history(&pool, tenant_id, "CALLER-1", 0).await?;
    assert!(none.is_empty());

    // Large limits are capped at MAX_CALLER_MEMORY_SUMMARIES.
    let capped = recent_caller_history(&pool, tenant_id, "CALLER-1", 99).await?;
    assert_eq!(capped.len(), MAX_CALLER_MEMORY_SUMMARIES);
    assert_eq!(
        capped.first().map(String::as_str),
        Some("Caller history summary number 6.")
    );
    assert!(!capped.contains(&"Other tenant summary.".to_owned()));
    assert!(!capped.contains(&"Other caller summary.".to_owned()));

    // Tenant isolation for the same alias in another tenant.
    let other_rows = recent_caller_history(&pool, TenantId::new(other), "CALLER-1", 5).await?;
    assert_eq!(other_rows, vec!["Other tenant summary.".to_owned()]);

    // Invalid alias is rejected before SQL.
    assert!(matches!(
        recent_caller_history(&pool, tenant_id, "9876543210", 2).await,
        Err(memory::Error::InvalidAlias)
    ));

    // A summary stored via save_summary shows up as the newest history row.
    let call_id: Uuid = sqlx::query_scalar(
        "INSERT INTO calls (tenant_id, call_sid, alias, consent_note) \
         VALUES ($1, $2, 'CALLER-1', 'recorded by AI assistant') RETURNING id",
    )
    .bind(tenant)
    .bind(format!("CA-T046-{}", Uuid::new_v4()))
    .fetch_one(&pool)
    .await?;
    let summary = CallSummary {
        summary: "Courier called about parcel delivery; pickup tomorrow.".to_owned(),
        action_items: vec!["Confirm pickup slot".to_owned()],
    };
    assert!(save_summary(&pool, tenant_id, call_id, &summary).await?);
    let latest = recent_caller_history(&pool, tenant_id, "CALLER-1", 1).await?;
    assert_eq!(latest, vec![summary.summary.clone()]);

    cleanup(&pool, tenant).await?;
    cleanup(&pool, other).await?;
    Ok(())
}
