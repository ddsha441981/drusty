//! E2E test for the daily consolidated digest push (T-057): fixed-clock
//! `dispatch_daily` aggregates only the tenant-local day window (IST midnight
//! to midnight), maps urgency to labels, builds the payload shape and sends
//! it through the Notify port; zero-call days send "No calls today";
//! `tenant_timezone` reads `tenants.tz` with default fallback. Skips without
//! `DATABASE_URL`.

use std::sync::Arc;

use admin_api::digests::{dispatch_daily, tenant_timezone};
use fcm::FakeFcm;
use jiff::Timestamp;
use policy::{DEFAULT_DIGEST_TZ, EVENT_DAILY};
use ports::pii_vault::TenantId;
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

fn ts(text: &str) -> Result<Timestamp, jiff::Error> {
    text.parse::<Timestamp>()
}

#[allow(clippy::too_many_arguments)]
async fn insert_call(
    pool: &PgPool,
    tenant: Uuid,
    alias: &str,
    mode: &str,
    started_at: &str,
    urgency_max: i32,
    reason: Option<&str>,
    summary: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO calls (tenant_id, call_sid, alias, mode, consent_note, started_at, \
         urgency_max, reason, summary) \
         VALUES ($1, $2, $3, $4, 'recorded by AI assistant', $5::timestamptz, $6, $7, $8)",
    )
    .bind(tenant)
    .bind(format!("CA-T057-{}", Uuid::new_v4()))
    .bind(alias)
    .bind(mode)
    .bind(started_at)
    .bind(urgency_max)
    .bind(reason)
    .bind(summary)
    .execute(pool)
    .await?;
    Ok(())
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
async fn daily_digest_payload_and_day_window_e2e() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO tenants (id, tenant_id, name, tz) \
         VALUES ($1, $1, 'digest-api-test', 'Asia/Kolkata')",
    )
    .bind(tenant)
    .execute(&pool)
    .await?;
    let tenant_id = TenantId::new(tenant);

    // Fixed clock: 2026-06-15 12:00 UTC = 17:30 IST. IST day window is
    // [2026-06-14T18:30:00Z, 2026-06-15T18:30:00Z).
    let now = ts("2026-06-15T12:00:00Z")?;

    // Inside the window: boundaries included, urgent call carries summary.
    insert_call(
        &pool,
        tenant,
        "CALLER-1",
        "normal",
        "2026-06-14T18:30:00Z",
        0,
        None,
        None,
    )
    .await?;
    insert_call(
        &pool,
        tenant,
        "CALLER-2",
        "interview",
        "2026-06-15T09:00:00Z",
        3,
        Some("job offer"),
        Some("HR called about the DevOps role."),
    )
    .await?;
    insert_call(
        &pool,
        tenant,
        "CALLER-3",
        "normal",
        "2026-06-15T18:29:59Z",
        2,
        None,
        None,
    )
    .await?;
    // Outside the window: previous day's last second and next day's first
    // second, both notable — must be excluded from every aggregate.
    insert_call(
        &pool,
        tenant,
        "CALLER-4",
        "normal",
        "2026-06-14T18:29:59Z",
        3,
        Some("job offer"),
        Some("Previous day call."),
    )
    .await?;
    insert_call(
        &pool,
        tenant,
        "CALLER-5",
        "anonymous",
        "2026-06-15T18:30:00Z",
        3,
        None,
        Some("Next day call."),
    )
    .await?;

    // tenant_timezone reads the stored column; unknown tenant falls back.
    assert_eq!(tenant_timezone(&pool, tenant).await?, "Asia/Kolkata");
    assert_eq!(
        tenant_timezone(&pool, Uuid::new_v4()).await?,
        DEFAULT_DIGEST_TZ
    );

    let fake = Arc::new(FakeFcm::new());
    let sent = dispatch_daily(&pool, fake.as_ref(), tenant_id, "Asia/Kolkata", now).await?;

    assert_eq!(sent.tenant_id, tenant_id);
    assert_eq!(sent.title, "Daily digest — 2026-06-15");
    assert_eq!(sent.call_sid, "digest-2026-06-15");
    assert_eq!(
        sent.body,
        "3 calls · interview 1, normal 2 · reasons: job offer 1 · 2 notable"
    );
    assert_eq!(
        sent.data.get("event").map(String::as_str),
        Some(EVENT_DAILY)
    );
    assert_eq!(
        sent.data.get("date").map(String::as_str),
        Some("2026-06-15")
    );
    assert_eq!(sent.data.get("call_count").map(String::as_str), Some("3"));
    assert_eq!(
        sent.data.get("notable_count").map(String::as_str),
        Some("2")
    );
    let mode_counts: Value = serde_json::from_str(
        sent.data
            .get("mode_counts")
            .map(String::as_str)
            .unwrap_or(""),
    )?;
    assert_eq!(mode_counts, json!({ "interview": 1, "normal": 2 }));
    let reason_counts: Value = serde_json::from_str(
        sent.data
            .get("reason_counts")
            .map(String::as_str)
            .unwrap_or(""),
    )?;
    assert_eq!(reason_counts, json!({ "job offer": 1 }));
    let notable: Value =
        serde_json::from_str(sent.data.get("notable").map(String::as_str).unwrap_or(""))?;
    assert_eq!(
        notable,
        json!([
            {
                "alias": "CALLER-2",
                "mode": "interview",
                "urgency": "high",
                "summary": "HR called about the DevOps role."
            },
            { "alias": "CALLER-3", "mode": "normal", "urgency": "medium" }
        ])
    );
    let recorded = fake.sent();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0], sent, "delivered payload matches returned one");

    // Zero-call day: quiet-digest body and zero counts.
    let quiet_now = ts("2020-01-01T12:00:00Z")?;
    let quiet = dispatch_daily(&pool, fake.as_ref(), tenant_id, "Asia/Kolkata", quiet_now).await?;
    assert_eq!(quiet.title, "Daily digest — 2020-01-01");
    assert_eq!(quiet.call_sid, "digest-2020-01-01");
    assert_eq!(quiet.body, "No calls today");
    assert_eq!(quiet.data.get("call_count").map(String::as_str), Some("0"));
    assert_eq!(
        quiet.data.get("notable_count").map(String::as_str),
        Some("0")
    );
    assert_eq!(quiet.data.get("notable").map(String::as_str), Some("[]"));
    assert_eq!(fake.sent().len(), 2);

    // Tokyo tenant view of the same instant is a different local day.
    let tokyo_now = ts("2026-06-15T16:00:00Z")?;
    let tokyo = dispatch_daily(&pool, fake.as_ref(), tenant_id, "Asia/Tokyo", tokyo_now).await?;
    assert_eq!(tokyo.title, "Daily digest — 2026-06-16");
    assert_eq!(tokyo.call_sid, "digest-2026-06-16");
    // Tokyo window [2026-06-15T15:00Z, 2026-06-16T15:00Z) picks up the
    // two late-UTC calls from the IST next day.
    assert_eq!(tokyo.body, "2 calls · anonymous 1, normal 1 · 2 notable");

    // Invalid timezone is a typed schedule error, nothing is sent.
    let err = dispatch_daily(&pool, fake.as_ref(), tenant_id, "Not/AZone", now).await;
    assert!(err.is_err(), "invalid timezone must fail");
    assert_eq!(fake.sent().len(), 3);

    cleanup(&pool, tenant).await?;
    Ok(())
}
