//! Integration test for call feedback storage, prompt-version keying and
//! outcome stats math against Postgres (T-058). Skips without `DATABASE_URL`.

use memory::{
    outcome_stats, save_rating, Error, ModeOutcome, MonthlyOutcome, Rating, StoredRating,
};
use ports::pii_vault::TenantId;
use sqlx::PgPool;
use uuid::Uuid;

fn test_tenant() -> TenantId {
    TenantId::new(Uuid::from_u128(0x580))
}

async fn cleanup(pool: &PgPool) {
    let tenant = test_tenant().as_uuid();
    let _ = sqlx::query("DELETE FROM call_feedback WHERE tenant_id = $1")
        .bind(tenant)
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM transcripts WHERE tenant_id = $1")
        .bind(tenant)
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM calls WHERE tenant_id = $1")
        .bind(tenant)
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(pool)
        .await;
}

async fn insert_call(pool: &PgPool, tenant: Uuid, mode: &str) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO calls (tenant_id, call_sid, alias, mode, consent_note) \
         VALUES ($1, $2, 'CALLER-1', $3, 'recorded by AI assistant') RETURNING id",
    )
    .bind(tenant)
    .bind(format!("CA-T058-{}", Uuid::new_v4()))
    .bind(mode)
    .fetch_one(pool)
    .await
}

#[tokio::test]
async fn feedback_storage_versioning_and_outcome_stats() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    cleanup(&pool).await;
    let tenant = test_tenant();
    let tenant_uuid = tenant.as_uuid();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, 'feedback-test')")
        .bind(tenant_uuid)
        .execute(&pool)
        .await?;

    let normal1 = insert_call(&pool, tenant_uuid, "normal").await?;
    let normal2 = insert_call(&pool, tenant_uuid, "normal").await?;
    let normal3 = insert_call(&pool, tenant_uuid, "normal").await?;
    let anonymous = insert_call(&pool, tenant_uuid, "anonymous").await?;

    // First rating stores mode from the call row + the given prompt version.
    let stored = save_rating(&pool, tenant, normal1, "v-normal-1", Rating::Up).await?;
    assert_eq!(
        stored,
        StoredRating {
            call_id: normal1,
            mode: "normal".to_owned(),
            prompt_version: "v-normal-1".to_owned(),
            rating: Rating::Up,
        }
    );
    save_rating(&pool, tenant, normal2, "v-normal-1", Rating::Up).await?;
    save_rating(&pool, tenant, normal3, "v-normal-1", Rating::Down).await?;
    save_rating(&pool, tenant, anonymous, "v-anon-1", Rating::Down).await?;

    // Re-rating upserts the one row per call (no duplicate rows).
    let re_rated = save_rating(&pool, tenant, normal3, "v-normal-1", Rating::Up).await?;
    assert_eq!(re_rated.rating, Rating::Up);
    let row_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM call_feedback WHERE tenant_id = $1")
            .bind(tenant_uuid)
            .fetch_one(&pool)
            .await?;
    assert_eq!(row_count, 4);

    let stats = outcome_stats(&pool, tenant).await?;
    assert_eq!(
        stats.modes,
        vec![
            ModeOutcome::new("anonymous".to_owned(), "v-anon-1".to_owned(), 0, 1),
            ModeOutcome::new("normal".to_owned(), "v-normal-1".to_owned(), 3, 0),
        ]
    );

    // Changing the prompt version key files new ratings in a fresh bucket.
    save_rating(&pool, tenant, normal2, "v-normal-2", Rating::Up).await?;
    save_rating(&pool, tenant, normal3, "v-normal-1", Rating::Down).await?;
    let stats = outcome_stats(&pool, tenant).await?;
    assert_eq!(
        stats.modes,
        vec![
            ModeOutcome::new("anonymous".to_owned(), "v-anon-1".to_owned(), 0, 1),
            ModeOutcome::new("normal".to_owned(), "v-normal-1".to_owned(), 1, 1),
            ModeOutcome::new("normal".to_owned(), "v-normal-2".to_owned(), 1, 0),
        ]
    );
    let v1 = &stats.modes[1];
    assert_eq!((v1.total, v1.up_rate_bps), (2, 5_000));
    let v2 = &stats.modes[2];
    assert_eq!((v2.total, v2.up_rate_bps), (1, 10_000));

    // Monthly rollup: backdate two rows to 2025-11, keep two in the current month.
    sqlx::query("UPDATE call_feedback SET created_at = '2025-11-05T10:00:00Z' WHERE call_id = $1")
        .bind(normal1)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE call_feedback SET created_at = '2025-11-20T10:00:00Z' WHERE call_id = $1")
        .bind(anonymous)
        .execute(&pool)
        .await?;
    let current_month: String = sqlx::query_scalar(
        "SELECT to_char(date_trunc('month', now() AT TIME ZONE 'UTC'), 'YYYY-MM')",
    )
    .fetch_one(&pool)
    .await?;
    let stats = outcome_stats(&pool, tenant).await?;
    assert_eq!(
        stats.monthly,
        vec![
            MonthlyOutcome::new("2025-11".to_owned(), 1, 1),
            MonthlyOutcome::new(current_month, 1, 1),
        ]
    );

    // Unknown call and foreign tenant are both CallNotFound.
    assert!(matches!(
        save_rating(&pool, tenant, Uuid::new_v4(), "v", Rating::Up).await,
        Err(Error::CallNotFound)
    ));
    let other_tenant = TenantId::new(Uuid::new_v4());
    assert!(matches!(
        save_rating(&pool, other_tenant, normal1, "v", Rating::Up).await,
        Err(Error::CallNotFound)
    ));
    assert!(outcome_stats(&pool, other_tenant).await?.modes.is_empty());

    cleanup(&pool).await;
    Ok(())
}
