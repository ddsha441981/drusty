//! E2E test for the Health page API (T-066): `GET /health` returns seeded
//! retention counts, gateway watchdog snapshot, rolling per-stage latency
//! p50/p95 from `usage_log`, breaker status/events and the UTC-day cost
//! series. Skips when `DATABASE_URL` is unset.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Instant;

use admin_api::{router, AppState, Config};
use axum::body::to_bytes;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use router::vault::MasterKey;
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const MASTER_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ADMIN_PASSWORD: &str = "test-admin-pass-987";

fn spawn_gateway_stub(body: &'static str) -> Option<String> {
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let addr = listener.local_addr().ok()?;
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut request = Vec::new();
            let mut buf = [0_u8; 512];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    Some(format!("http://{addr}/health"))
}

async fn get_health(
    app: &Router,
    bearer: Option<&str>,
) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
    let mut builder = Request::builder().method(Method::GET).uri("/health");
    if let Some(token) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = match app
        .clone()
        .oneshot(builder.body(axum::body::Body::empty())?)
        .await
    {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok((status, value))
}

fn approx(value: &Value, expected: f64) -> bool {
    value
        .as_f64()
        .map(|actual| (actual - expected).abs() < 1e-6)
        .unwrap_or(false)
}

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    for statement in [
        "DELETE FROM retention_runs WHERE tenant_id = $1",
        "DELETE FROM usage_log WHERE tenant_id = $1",
        "DELETE FROM providers WHERE tenant_id = $1",
        "DELETE FROM tenants WHERE id = $1",
    ] {
        sqlx::query(statement).bind(tenant).execute(pool).await?;
    }
    Ok(())
}

#[tokio::test]
async fn health_snapshot_surfaces_seeded_latency_breakers_watchdog_retention_usage(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, 'health-api-test')")
        .bind(tenant)
        .execute(&pool)
        .await?;
    let provider = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO providers (id, tenant_id, name, base_url, kind, priority, weight, enabled) \
         VALUES ($1, $2, 'seeded-openrouter', 'https://example.test/v1', \
                 'openai-compatible', 10, 1, true)",
    )
    .bind(provider)
    .bind(tenant)
    .execute(&pool)
    .await?;

    // Today's UTC rows supply latency samples (positive only) and cost; the
    // zero-latency row is metered cost only. One row two days ago sits outside
    // the 24 h latency window but inside the 14-day cost series.
    sqlx::query(
        "INSERT INTO usage_log \
         (tenant_id, ts, task, model, in_tok, out_tok, cost_est, latency_ms) VALUES \
         ($1, date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' + interval '1 minute', 'brain', 'mock', 10, 5, 0.25, 100), \
         ($1, date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' + interval '2 minutes', 'brain', 'mock', 10, 5, 0.25, 300), \
         ($1, date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' + interval '3 minutes', 'brain', 'mock', 10, 5, 0.25, 500), \
         ($1, date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' + interval '4 minutes', 'summary', 'mock', 10, 5, 0.50, 900), \
         ($1, date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' + interval '5 minutes', 'brain', 'mock', 10, 5, 0.10, 0), \
         ($1, date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' - interval '2 days' + interval '12 hours', 'brain', 'mock', 10, 5, 2.00, 200)",
    )
    .bind(tenant)
    .execute(&pool)
    .await?;

    sqlx::query(
        "INSERT INTO retention_runs \
         (tenant_id, run_at, calls_deleted, transcripts_deleted, history_deleted, outbox_deleted) \
         VALUES ($1, '2026-12-26T03:00:00Z'::timestamptz, 2, 3, 4, 5)",
    )
    .bind(tenant)
    .execute(&pool)
    .await?;

    let gateway_body = r#"{"status":"ok","version":"0.1.0","watchdog":{"state":"pass_through","p95_ms":3500,"samples":100,"budget_ms":3000,"window":100,"sustain_ms":120000,"events":[{"kind":"pass_through_entered","p95_ms":3500,"budget_ms":3000,"at_ms":130000}]}}"#;
    let gateway_url = spawn_gateway_stub(gateway_body);

    let master = MasterKey::from_base64(MASTER_B64)?;
    let mut config = Config::new(ADMIN_PASSWORD, tenant);
    if let Some(url) = gateway_url {
        config = config.with_gateway_health_url(url);
    }
    let state = Arc::new(AppState::new(pool.clone(), master, config).await?);
    let now = Instant::now();
    for _ in 0..3 {
        state.breaker().record_failure_at(provider, now);
    }
    let app = router(Arc::clone(&state));

    let (status, body) = get_health(&app, Some(ADMIN_PASSWORD)).await?;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["status"], "ok");
    assert!(body["generated_at"]
        .as_str()
        .and_then(|value| value.parse::<jiff::Timestamp>().ok())
        .is_some());

    // Retention last-run counts from T-059.
    assert_eq!(body["retention"]["last_run_at"], "2026-12-26T03:00:00Z");
    assert_eq!(body["retention"]["calls_deleted"], 2);
    assert_eq!(body["retention"]["transcripts_deleted"], 3);
    assert_eq!(body["retention"]["history_deleted"], 4);
    assert_eq!(body["retention"]["outbox_deleted"], 5);

    // Gateway watchdog passthrough.
    assert_eq!(body["watchdog"]["state"], "pass_through");
    assert_eq!(body["watchdog"]["p95_ms"], 3500);
    assert_eq!(
        body["watchdog"]["events"][0]["kind"],
        "pass_through_entered"
    );

    // Rolling 24 h p50/p95 per task, ordered by stage; zero latency excluded.
    assert_eq!(body["latency"]["window_hours"], 24);
    let stages = body["latency"]["stages"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(stages.len(), 2, "body: {body}");
    assert_eq!(stages[0]["stage"], "brain");
    assert!(approx(&stages[0]["p50_ms"], 300.0));
    assert!(approx(&stages[0]["p95_ms"], 480.0));
    assert_eq!(stages[0]["samples"], 3);
    assert_eq!(stages[1]["stage"], "summary");
    assert!(approx(&stages[1]["p50_ms"], 900.0));
    assert!(approx(&stages[1]["p95_ms"], 900.0));
    assert_eq!(stages[1]["samples"], 1);

    // Breaker status + event carry the provider name, kind and retry time.
    assert_eq!(
        body["breakers"]["statuses"][0]["provider_id"],
        provider.to_string()
    );
    assert_eq!(
        body["breakers"]["statuses"][0]["provider"],
        "seeded-openrouter"
    );
    assert_eq!(body["breakers"]["statuses"][0]["state"], "open");
    assert_eq!(body["breakers"]["statuses"][0]["consecutive_failures"], 3);
    assert_eq!(body["breakers"]["statuses"][0]["probe_in_flight"], false);
    assert!(body["breakers"]["statuses"][0]["retry_in_ms"]
        .as_u64()
        .is_some_and(|ms| ms <= 30_000));
    let events = body["breakers"]["events"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(events.len(), 1, "body: {body}");
    assert_eq!(events[0]["provider"], "seeded-openrouter");
    assert_eq!(events[0]["kind"], "opened");
    assert!(events[0]["age_ms"].as_u64().is_some());

    // 14 UTC days including today; today's cost/events and the older row.
    assert_eq!(body["usage"]["window_days"], 14);
    let days = body["usage"]["days"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(days.len(), 14);
    let today: String =
        sqlx::query_scalar("SELECT to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD')")
            .fetch_one(&pool)
            .await?;
    let last = days.last().cloned().unwrap_or(Value::Null);
    assert_eq!(last["day"], today);
    assert!(approx(&last["cost_usd"], 1.35));
    assert_eq!(last["events"], 5);
    let two_days_ago = days
        .get(days.len().saturating_sub(3))
        .cloned()
        .unwrap_or(Value::Null);
    assert!(approx(&two_days_ago["cost_usd"], 2.0));
    assert_eq!(two_days_ago["events"], 1);

    cleanup(&pool, tenant).await?;
    Ok(())
}
