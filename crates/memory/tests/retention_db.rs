//! E2E test for retention + orphan cleanup (T-059): with fixed reference
//! time `now`, rows older than the retention window are deleted (calls,
//! their transcripts, caller_history), blank-alias history orphans and
//! delivered outbox rows are pruned, fresh rows and undelivered outbox rows
//! survive, other tenants are untouched, and the run is recorded for the
//! Health API (`latest_run`). Skips without `DATABASE_URL`.

use jiff::Timestamp;
use memory::{enforce, latest_run, CleanupReport, DEFAULT_RETENTION_DAYS};
use ports::pii_vault::TenantId;
use sqlx::PgPool;
use uuid::Uuid;

fn ts(text: &str) -> Result<Timestamp, jiff::Error> {
    text.parse::<Timestamp>()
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

async fn insert_call(pool: &PgPool, tenant: Uuid, started_at: &str) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO calls (tenant_id, call_sid, alias, mode, consent_note, started_at) \
         VALUES ($1, $2, 'CALLER-1', 'normal', 'recorded by AI assistant', $3::timestamptz) \
         RETURNING id",
    )
    .bind(tenant)
    .bind(format!("CA-T059-{}", Uuid::new_v4()))
    .bind(started_at)
    .fetch_one(pool)
    .await
}

async fn insert_transcript(
    pool: &PgPool,
    tenant: Uuid,
    call_id: Uuid,
    ts_text: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO transcripts (tenant_id, call_id, role, text_masked, ts) \
         VALUES ($1, $2, 'caller', 'hello there', $3::timestamptz)",
    )
    .bind(tenant)
    .bind(call_id)
    .bind(ts_text)
    .execute(pool)
    .await?;
    Ok(())
}

async fn insert_history(
    pool: &PgPool,
    tenant: Uuid,
    alias: &str,
    ts_text: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO caller_history (tenant_id, alias, summary, ts) \
         VALUES ($1, $2, 'summary text', $3::timestamptz)",
    )
    .bind(tenant)
    .bind(alias)
    .bind(ts_text)
    .execute(pool)
    .await?;
    Ok(())
}

async fn insert_outbox(pool: &PgPool, tenant: Uuid, delivered: bool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO events_outbox (tenant_id, kind, payload, delivered) \
         VALUES ($1, 'call_ended', '{}'::jsonb, $2)",
    )
    .bind(tenant)
    .bind(delivered)
    .execute(pool)
    .await?;
    Ok(())
}

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    for table in [
        "retention_runs",
        "events_outbox",
        "transcripts",
        "caller_history",
        "calls",
    ] {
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
async fn retention_deletes_expired_and_orphans_only() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = seed_tenant(&pool, "retention-test").await?;
    let other = seed_tenant(&pool, "retention-test-other").await?;
    let tenant_id = TenantId::new(tenant);

    // Fixed reference clock; 30-day cutoff = 2026-11-23T12:00:00Z.
    let now = ts("2026-12-23T12:00:00Z")?;

    // Expired call: started one second before the cutoff, 2 transcripts.
    let old_call = insert_call(&pool, tenant, "2026-11-23T11:59:59Z").await?;
    insert_transcript(&pool, tenant, old_call, "2026-11-23T12:00:00Z").await?;
    insert_transcript(&pool, tenant, old_call, "2026-11-23T12:01:00Z").await?;
    // Fresh call: started exactly at the cutoff with 1 transcript.
    let fresh_call = insert_call(&pool, tenant, "2026-11-23T12:00:00Z").await?;
    insert_transcript(&pool, tenant, fresh_call, "2026-11-23T12:05:00Z").await?;

    // History: expired row, fresh row, blank-alias orphan (fresh ts).
    insert_history(&pool, tenant, "CALLER-1", "2026-11-23T11:59:59Z").await?;
    insert_history(&pool, tenant, "CALLER-1", "2026-12-22T12:00:00Z").await?;
    insert_history(&pool, tenant, "   ", "2026-12-23T11:00:00Z").await?;

    // Outbox: one delivered (pruned), one undelivered (kept).
    insert_outbox(&pool, tenant, true).await?;
    insert_outbox(&pool, tenant, false).await?;

    // Other tenant's expired call must stay untouched.
    let other_old_call = insert_call(&pool, other, "2026-01-01T00:00:00Z").await?;

    // Zero days is rejected before any SQL runs.
    assert!(matches!(
        enforce(&pool, tenant_id, 0, now).await,
        Err(memory::Error::InvalidRetentionDays)
    ));
    assert_eq!(latest_run(&pool, tenant_id).await?, None);

    let report = enforce(&pool, tenant_id, DEFAULT_RETENTION_DAYS, now).await?;
    assert_eq!(
        report,
        CleanupReport {
            run_at: now,
            calls_deleted: 1,
            transcripts_deleted: 2,
            history_deleted: 2,
            outbox_deleted: 1,
        }
    );

    // Fresh call + its transcript + fresh history + undelivered outbox stay.
    let calls_left: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM calls WHERE tenant_id = $1 ORDER BY started_at")
            .bind(tenant)
            .fetch_all(&pool)
            .await?;
    assert_eq!(calls_left, vec![fresh_call]);
    let transcripts_left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM transcripts WHERE tenant_id = $1")
            .bind(tenant)
            .fetch_one(&pool)
            .await?;
    assert_eq!(transcripts_left, 1);
    let history_left: Vec<String> = sqlx::query_scalar(
        "SELECT summary FROM caller_history WHERE tenant_id = $1 AND ts > $2::timestamptz",
    )
    .bind(tenant)
    .bind("2026-12-01T00:00:00Z")
    .fetch_all(&pool)
    .await?;
    assert_eq!(history_left.len(), 1);
    let history_total: i64 =
        sqlx::query_scalar("SELECT count(*) FROM caller_history WHERE tenant_id = $1")
            .bind(tenant)
            .fetch_one(&pool)
            .await?;
    assert_eq!(history_total, 1, "expired and blank-alias rows removed");
    let outbox_left: Vec<bool> =
        sqlx::query_scalar("SELECT delivered FROM events_outbox WHERE tenant_id = $1")
            .bind(tenant)
            .fetch_all(&pool)
            .await?;
    assert_eq!(outbox_left, vec![false]);

    // Tenant isolation: other tenant's expired call survives.
    let other_calls: i64 = sqlx::query_scalar("SELECT count(*) FROM calls WHERE tenant_id = $1")
        .bind(other)
        .fetch_one(&pool)
        .await?;
    assert_eq!(other_calls, 1);
    assert!(other_old_call != fresh_call);

    // The run is recorded and readable for the Health API.
    let latest = latest_run(&pool, tenant_id).await?;
    assert_eq!(latest, Some(report));
    assert_eq!(latest_run(&pool, TenantId::new(other)).await?, None);

    cleanup(&pool, tenant).await?;
    cleanup(&pool, other).await?;
    Ok(())
}
