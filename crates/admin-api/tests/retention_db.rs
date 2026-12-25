//! E2E test for the nightly retention job + Health API (T-059): fixed-clock
//! `run_once` deletes exactly the expired calls/transcripts/history rows and
//! delivered outbox rows for the tenant, and `GET /health` (authenticated)
//! surfaces the last-run timestamp + counts. Skips without `DATABASE_URL`.

use std::sync::Arc;

use admin_api::retention_job::{run_once, CleanupConfig};
use admin_api::{router, AppState, Config};
use axum::body::to_bytes;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use jiff::Timestamp;
use ports::pii_vault::TenantId;
use router::vault::MasterKey;
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const MASTER_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ADMIN_PASSWORD: &str = "test-admin-pass-987";

async fn get_health(
    app: &Router,
    bearer: Option<&str>,
) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
    let mut builder = Request::builder().method(Method::GET).uri("/health");
    if let Some(token) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let request = builder.body(axum::body::Body::empty())?;
    let response = match app.clone().oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok((status, value))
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
async fn retention_job_and_health_e2e() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, 'retention-api-test')")
        .bind(tenant)
        .execute(&pool)
        .await?;

    // Expired call (40 days before `now`) with one transcript.
    let old_call: Uuid = sqlx::query_scalar(
        "INSERT INTO calls (tenant_id, call_sid, alias, consent_note, started_at) \
         VALUES ($1, $2, 'CALLER-1', 'recorded by AI assistant', \
                 '2026-11-13T12:00:00Z'::timestamptz) RETURNING id",
    )
    .bind(tenant)
    .bind(format!("CA-T059-{}", Uuid::new_v4()))
    .fetch_one(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO transcripts (tenant_id, call_id, role, text_masked, ts) \
         VALUES ($1, $2, 'caller', 'old transcript', '2026-11-13T12:01:00Z'::timestamptz)",
    )
    .bind(tenant)
    .bind(old_call)
    .execute(&pool)
    .await?;
    // Fresh call (1 day before `now`) with one transcript.
    let fresh_call: Uuid = sqlx::query_scalar(
        "INSERT INTO calls (tenant_id, call_sid, alias, consent_note, started_at) \
         VALUES ($1, $2, 'CALLER-2', 'recorded by AI assistant', \
                 '2026-12-22T12:00:00Z'::timestamptz) RETURNING id",
    )
    .bind(tenant)
    .bind(format!("CA-T059-{}", Uuid::new_v4()))
    .fetch_one(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO transcripts (tenant_id, call_id, role, text_masked, ts) \
         VALUES ($1, $2, 'caller', 'fresh transcript', '2026-12-22T12:01:00Z'::timestamptz)",
    )
    .bind(tenant)
    .bind(fresh_call)
    .execute(&pool)
    .await?;
    // History: expired + fresh; outbox: one delivered + one undelivered.
    sqlx::query(
        "INSERT INTO caller_history (tenant_id, alias, summary, ts) VALUES \
         ($1, 'CALLER-1', 'old summary', '2026-11-13T12:00:00Z'::timestamptz), \
         ($1, 'CALLER-2', 'fresh summary', '2026-12-22T12:00:00Z'::timestamptz)",
    )
    .bind(tenant)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO events_outbox (tenant_id, kind, payload, delivered) VALUES \
         ($1, 'call_ended', '{}'::jsonb, true), ($1, 'call_ended', '{}'::jsonb, false)",
    )
    .bind(tenant)
    .execute(&pool)
    .await?;

    let master = MasterKey::from_base64(MASTER_B64)?;
    let state =
        Arc::new(AppState::new(pool.clone(), master, Config::new(ADMIN_PASSWORD, tenant)).await?);
    let app = router(state);

    // Health requires auth; before any run retention is null.
    let (status, _) = get_health(&app, None).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = get_health(&app, Some(ADMIN_PASSWORD)).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert!(body["retention"].is_null(), "no run recorded yet");
    assert!(
        body["watchdog"].is_null(),
        "no gateway health URL configured in test config"
    );

    let now = "2026-12-23T12:00:00Z".parse::<Timestamp>()?;
    let config = CleanupConfig::new(30);
    assert_eq!(config.days(), 30);
    let report = run_once(&pool, TenantId::new(tenant), &config, now).await?;
    assert_eq!(report.run_at, now);
    assert_eq!(report.calls_deleted, 1);
    assert_eq!(report.transcripts_deleted, 1);
    assert_eq!(report.history_deleted, 1);
    assert_eq!(report.outbox_deleted, 1);

    // Fresh call/transcript/history and the undelivered outbox row survive.
    let calls_left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM calls WHERE tenant_id = $1")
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
    let history_left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM caller_history WHERE tenant_id = $1")
            .bind(tenant)
            .fetch_one(&pool)
            .await?;
    assert_eq!(history_left, 1);
    let outbox_left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events_outbox WHERE tenant_id = $1 AND delivered = false",
    )
    .bind(tenant)
    .fetch_one(&pool)
    .await?;
    assert_eq!(outbox_left, 1);

    // Health now shows last-run timestamp + counts.
    let (status, body) = get_health(&app, Some(ADMIN_PASSWORD)).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["retention"]["last_run_at"], now.to_string());
    assert_eq!(body["retention"]["calls_deleted"], 1);
    assert_eq!(body["retention"]["transcripts_deleted"], 1);
    assert_eq!(body["retention"]["history_deleted"], 1);
    assert_eq!(body["retention"]["outbox_deleted"], 1);

    cleanup(&pool, tenant).await?;
    Ok(())
}
