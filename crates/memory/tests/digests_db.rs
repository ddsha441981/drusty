//! Integration test for the daily digest aggregation query (T-057): window
//! filtering, mode/reason counts and notable calls. Skips without
//! `DATABASE_URL`.

use memory::{daily_stats, DailyStats, NotableCall};
use ports::pii_vault::TenantId;
use sqlx::PgPool;
use uuid::Uuid;

fn test_tenant() -> TenantId {
    TenantId::new(Uuid::from_u128(0x570))
}

async fn cleanup(pool: &PgPool) {
    let tenant = test_tenant().as_uuid();
    let _ = sqlx::query("DELETE FROM calls WHERE tenant_id = $1")
        .bind(tenant)
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(pool)
        .await;
}

#[allow(clippy::too_many_arguments)]
async fn insert_call(
    pool: &PgPool,
    tenant: Uuid,
    mode: &str,
    started_at: &str,
    urgency_max: i32,
    reason: Option<&str>,
    summary: Option<&str>,
    action_items: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO calls (tenant_id, call_sid, alias, mode, started_at, consent_note, \
         urgency_max, reason, summary, action_items) \
         VALUES ($1, $2, 'CALLER-4', $3, $4::timestamptz, 'recorded by AI assistant', \
                 $5, $6, $7, $8::jsonb)",
    )
    .bind(tenant)
    .bind(format!("CA-T057-{}", Uuid::new_v4()))
    .bind(mode)
    .bind(started_at)
    .bind(urgency_max)
    .bind(reason)
    .bind(summary)
    .bind(action_items)
    .execute(pool)
    .await?;
    Ok(())
}

#[tokio::test]
async fn daily_stats_aggregates_only_window_calls() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    cleanup(&pool).await;
    let tenant = test_tenant();
    let tenant_uuid = tenant.as_uuid();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name, tz) VALUES ($1, $1, 'digest-test', 'Asia/Kolkata')")
        .bind(tenant_uuid)
        .execute(&pool)
        .await?;

    // Window: IST day 2026-12-23 = [2026-12-22T18:30:00Z, 2026-12-23T18:30:00Z).
    insert_call(
        &pool,
        tenant_uuid,
        "normal",
        "2026-12-22T18:30:00Z",
        0,
        None,
        None,
        "[]",
    )
    .await?;
    insert_call(
        &pool,
        tenant_uuid,
        "interview",
        "2026-12-23T05:00:00Z",
        3,
        Some("job offer"),
        Some("HR called about the DevOps role."),
        "[\"Call back HR\",\"Share slot\"]",
    )
    .await?;
    insert_call(
        &pool,
        tenant_uuid,
        "interview",
        "2026-12-23T12:00:00Z",
        1,
        Some("job offer"),
        None,
        "[]",
    )
    .await?;
    insert_call(
        &pool,
        tenant_uuid,
        "normal",
        "2026-12-23T18:29:59Z",
        2,
        None,
        None,
        "[]",
    )
    .await?;
    // Outside the window: before and at the exclusive end.
    insert_call(
        &pool,
        tenant_uuid,
        "normal",
        "2026-12-22T18:29:59Z",
        3,
        Some("spam"),
        None,
        "[]",
    )
    .await?;
    insert_call(
        &pool,
        tenant_uuid,
        "anonymous",
        "2026-12-23T18:30:00Z",
        3,
        None,
        None,
        "[]",
    )
    .await?;

    let start = "2026-12-22T18:30:00Z".parse()?;
    let end = "2026-12-23T18:30:00Z".parse()?;
    let stats = daily_stats(&pool, tenant, start, end).await?;

    let mut expected_modes = std::collections::BTreeMap::new();
    expected_modes.insert("interview".to_owned(), 2);
    expected_modes.insert("normal".to_owned(), 2);
    let mut expected_reasons = std::collections::BTreeMap::new();
    expected_reasons.insert("job offer".to_owned(), 2);
    assert_eq!(
        stats,
        DailyStats {
            total_calls: 4,
            by_mode: expected_modes,
            by_reason: expected_reasons,
            notable: vec![
                NotableCall {
                    alias: "CALLER-4".to_owned(),
                    mode: "interview".to_owned(),
                    urgency_max: 3,
                    summary: Some("HR called about the DevOps role.".to_owned()),
                    action_items: vec!["Call back HR".to_owned(), "Share slot".to_owned()],
                },
                NotableCall {
                    alias: "CALLER-4".to_owned(),
                    mode: "normal".to_owned(),
                    urgency_max: 2,
                    summary: None,
                    action_items: Vec::new(),
                },
            ],
        }
    );

    // Empty window: zeroed stats.
    let empty_start = "2020-01-01T00:00:00Z".parse()?;
    let empty_end = "2020-01-02T00:00:00Z".parse()?;
    let empty = daily_stats(&pool, tenant, empty_start, empty_end).await?;
    assert_eq!(empty, DailyStats::default());

    cleanup(&pool).await;
    Ok(())
}
