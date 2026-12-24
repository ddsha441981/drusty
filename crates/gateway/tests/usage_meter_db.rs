//! DB e2e for T-090 voice-room participant-minute metering: `PgMeter` writes
//! `usage_log` rows (task `voice_room`, model `livekit`, `in_tok` =
//! participant-minutes, `cost_est` = overage above the monthly free quota),
//! links `calls.id` when present, and warns once per threshold crossing.
//! Skips when `DATABASE_URL` is unset.

use std::io::Write;
use std::sync::{Arc, Mutex};

use gateway::usage_meter::{self, PgMeter, Recorded, Settings, MODEL, TASK};
use ports::pii_vault::TenantId;
use sqlx::{PgPool, Row};
use uuid::Uuid;

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut inner) = self.0.lock() {
            inner.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture_logs() -> Capture {
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(move || writer.clone())
        .finish();
    let _ = tracing::subscriber::set_global_default(subscriber);
    capture
}

fn captured_text(capture: &Capture) -> String {
    capture
        .0
        .lock()
        .map(|inner| String::from_utf8_lossy(&inner).into_owned())
        .unwrap_or_default()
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

async fn cleanup(pool: &PgPool, tenant: Uuid) {
    for statement in [
        "DELETE FROM usage_log WHERE tenant_id = $1",
        "DELETE FROM calls WHERE tenant_id = $1",
        "DELETE FROM tenants WHERE id = $1",
    ] {
        let _ = sqlx::query(statement).bind(tenant).execute(pool).await;
    }
}

fn approx(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() < 1e-9
}

#[tokio::test]
async fn voice_room_usage_rows_participant_minutes_cost_and_thresholds(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let capture = capture_logs();
    let pool = PgPool::connect(&database_url).await?;
    let tenant = seed_tenant(&pool, "usage-meter-db-test").await?;
    let tenant_id = TenantId::new(tenant);

    let call_sid = format!("CA-{}", Uuid::new_v4().simple());
    let call_id: Uuid = sqlx::query_scalar(
        "INSERT INTO calls (tenant_id, call_sid, alias, consent_note)          VALUES ($1, $2, 'CALLER-1', 'AI recording disclosed in test') RETURNING id",
    )
    .bind(tenant)
    .bind(&call_sid)
    .fetch_one(&pool)
    .await?;

    // Free quota 5 min → 80% = 4, 100% = 5; overage $0.02/min.
    let settings = Settings {
        overage_usd_per_minute: 0.02,
        free_monthly_minutes: 5,
    };
    let meter = PgMeter::new(pool.clone(), settings);

    // Session 1: 2 participants × 120 s = 4 participant-minutes (crosses 80%,
    // links the call row, within free quota → cost 0).
    let first = meter.record_usage(tenant_id, &call_sid, 240_000).await?;
    let Some(Recorded {
        minutes: first_minutes,
        cost_usd: first_cost,
        crossed: first_crossed,
    }) = first
    else {
        cleanup(&pool, tenant).await;
        return Err("first session must be recorded".into());
    };
    assert_eq!(first_minutes, 4);
    assert!(approx(first_cost, 0.0));
    assert_eq!(first_crossed.len(), 1);
    assert_eq!(first_crossed[0].percent, 80);

    // Session 2: 2 participants × 60 s = 2 participant-minutes (crosses 100%;
    // 1 minute over the free quota → $0.02; unknown call → call_id NULL).
    let unknown_call = format!("CA-unknown-{}", Uuid::new_v4().simple());
    let second = meter
        .record_usage(tenant_id, &unknown_call, 120_000)
        .await?;
    let Some(Recorded {
        minutes: second_minutes,
        cost_usd: second_cost,
        crossed: second_crossed,
    }) = second
    else {
        cleanup(&pool, tenant).await;
        return Err("second session must be recorded".into());
    };
    assert_eq!(second_minutes, 2);
    assert!(approx(second_cost, 0.02));
    assert_eq!(second_crossed.len(), 1);
    assert_eq!(second_crossed[0].percent, 100);

    // Session 3: 1 participant × 30 s rounds up to 1 minute, fully overage.
    let third = meter.record_usage(tenant_id, &unknown_call, 30_000).await?;
    let Some(Recorded {
        minutes: third_minutes,
        cost_usd: third_cost,
        crossed: third_crossed,
    }) = third
    else {
        cleanup(&pool, tenant).await;
        return Err("third session must be recorded".into());
    };
    assert_eq!(third_minutes, 1);
    assert!(approx(third_cost, 0.02));
    assert!(third_crossed.is_empty(), "thresholds warn once per month");

    // Session 4: 10 s rounds to 0 minutes → nothing written.
    assert!(meter
        .record_usage(tenant_id, &unknown_call, 10_000)
        .await?
        .is_none());

    // Rows in usage_log.
    let rows = sqlx::query(
        "SELECT task, model, in_tok, out_tok, latency_ms, cost_est::float8 AS cost, call_id \
         FROM usage_log WHERE tenant_id = $1 ORDER BY in_tok, cost_est",
    )
    .bind(tenant)
    .fetch_all(&pool)
    .await?;
    assert_eq!(rows.len(), 3, "zero-minute session must not insert a row");
    let mut total_minutes = 0_i64;
    for row in &rows {
        let task: String = row.try_get("task")?;
        let model: String = row.try_get("model")?;
        let in_tok: i32 = row.try_get("in_tok")?;
        let out_tok: i32 = row.try_get("out_tok")?;
        let latency_ms: i32 = row.try_get("latency_ms")?;
        assert_eq!(task, TASK);
        assert_eq!(model, MODEL);
        assert_eq!(out_tok, 0);
        assert_eq!(latency_ms, 0);
        total_minutes += i64::from(in_tok);
    }
    assert_eq!(total_minutes, 7);

    let linked = sqlx::query(
        "SELECT in_tok, cost_est::float8 AS cost FROM usage_log \
         WHERE tenant_id = $1 AND call_id = $2",
    )
    .bind(tenant)
    .bind(call_id)
    .fetch_all(&pool)
    .await?;
    assert_eq!(linked.len(), 1);
    let linked_in: i32 = linked[0].try_get("in_tok")?;
    let linked_cost: f64 = linked[0].try_get("cost")?;
    assert_eq!(linked_in, 4);
    assert!(approx(linked_cost, 0.0));

    let unlinked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint FROM usage_log WHERE tenant_id = $1 AND call_id IS NULL",
    )
    .bind(tenant)
    .fetch_one(&pool)
    .await?;
    assert_eq!(unlinked, 2);

    // Monthly participant-minutes sum matches what the near-cap check reads.
    let monthly: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(in_tok), 0)::bigint FROM usage_log \
         WHERE tenant_id = $1 AND task = $2 \
           AND ts >= date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'",
    )
    .bind(tenant)
    .bind(TASK)
    .fetch_one(&pool)
    .await?;
    assert_eq!(monthly, 7);

    // Near-cap warning logged exactly once per threshold crossing.
    let logs = captured_text(&capture);
    assert_eq!(logs.matches("\"threshold_percent\":80").count(), 1);
    assert_eq!(logs.matches("\"threshold_percent\":100").count(), 1);
    assert!(logs.contains("voice room monthly usage near free cap"));
    assert!(logs.contains("voice room monthly free cap reached"));
    assert!(logs.contains("voice room usage recorded"));

    // Participant-minutes helper agrees with the stored rows.
    assert_eq!(usage_meter::participant_minutes(240_000), 4);

    cleanup(&pool, tenant).await;
    Ok(())
}
