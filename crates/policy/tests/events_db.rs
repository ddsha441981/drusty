//! Integration test for the outbox consumer + owner push pipeline (T-047):
//! events appended to `events_outbox` are drained in order, marked delivered,
//! broadcast, and rendered into greeting + mode-update pushes delivered to a
//! fake FCM within the 1 s budget. Skips without `DATABASE_URL`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use domain_core::{DomainEvent, Mode};
use fcm::FakeFcm;
use policy::{
    run_outbox_consumer, CallContext, CallEvent, EventBus, NotificationDispatcher, Outbox,
};
use ports::pii_vault::TenantId;
use sqlx::PgPool;
use uuid::Uuid;

const CALL_SID: &str = "CA-T047-TEST";

fn personal_tenant() -> TenantId {
    TenantId::new(Uuid::from_u128(1))
}

fn context() -> Option<CallContext> {
    CallContext::new(
        CALL_SID,
        "CALLER-4",
        Some("Family".to_owned()),
        "97xxxx3435",
    )
    .ok()
}

async fn cleanup(pool: &PgPool) {
    let _ = sqlx::query("DELETE FROM events_outbox WHERE payload->'context'->>'call_sid' = $1")
        .bind(CALL_SID)
        .execute(pool)
        .await;
}

async fn wait_for(fake: &FakeFcm, count: usize, within: Duration) -> Option<Duration> {
    let started = Instant::now();
    loop {
        if fake.sent().len() >= count {
            return Some(started.elapsed());
        }
        if started.elapsed() > within {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn outbox_drains_in_order_skips_malformed_and_pushes_within_one_second(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    cleanup(&pool).await;

    let Some(ctx) = context() else {
        return Ok(());
    };
    let outbox = Outbox::new(pool.clone());

    // Malformed row must be marked delivered and skipped, never poison the queue.
    let malformed_id: String = sqlx::query_scalar(
        "INSERT INTO events_outbox (tenant_id, kind, payload) \
         VALUES ($1::uuid, 'call_started', '{}'::jsonb) RETURNING id::text",
    )
    .bind(personal_tenant().as_uuid().to_string())
    .fetch_one(&pool)
    .await?;

    let greeting = CallEvent::from_domain(&ctx, DomainEvent::CallStarted);
    outbox.append(personal_tenant(), &greeting).await?;
    let update = CallEvent::from_domain(&ctx, DomainEvent::ModeDetected(Mode::Interview));
    outbox.append(personal_tenant(), &update).await?;

    // Ordered drain returns the two valid events and marks all rows delivered.
    let drained = outbox.drain_once(32).await?;
    assert_eq!(drained.len(), 2, "malformed row must be skipped");
    assert!(drained
        .first()
        .is_some_and(|item| item.event.kind.as_str() == "call_started"));
    assert!(drained
        .get(1)
        .is_some_and(|item| item.event.kind.as_str() == "mode_detected"));
    assert!(outbox.drain_once(32).await?.is_empty());
    let malformed_delivered: bool =
        sqlx::query_scalar("SELECT delivered FROM events_outbox WHERE id = $1::uuid")
            .bind(&malformed_id)
            .fetch_one(&pool)
            .await?;
    assert!(malformed_delivered);
    let _ = sqlx::query("DELETE FROM events_outbox WHERE id = $1::uuid")
        .bind(&malformed_id)
        .execute(&pool)
        .await;

    // Full e2e: outbox -> consumer loop -> bus -> dispatcher -> fake FCM.
    let bus = EventBus::new(16);
    let fake = Arc::new(FakeFcm::new());
    let consumer = tokio::spawn(run_outbox_consumer(
        Outbox::new(pool.clone()),
        bus.clone(),
        Duration::from_millis(25),
    ));
    let dispatcher = tokio::spawn(NotificationDispatcher::new(fake.clone()).run(bus.subscribe()));

    let started = Instant::now();
    outbox.append(personal_tenant(), &greeting).await?;
    let first = wait_for(&fake, 1, Duration::from_secs(1)).await;
    assert!(first.is_some(), "greeting push exceeded 1 s");
    assert!(started.elapsed() <= Duration::from_secs(1));
    outbox.append(personal_tenant(), &update).await?;
    let second = wait_for(&fake, 2, Duration::from_secs(1)).await;
    assert!(second.is_some(), "mode update push exceeded 1 s");

    let sent = fake.sent();
    assert_eq!(sent.len(), 2);
    if let [first, second] = sent.as_slice() {
        assert_eq!(first.title, "Incoming call");
        assert_eq!(first.body, "Family · CALLER-4 · 97xxxx3435");
        assert_eq!(first.data.get("update").map(String::as_str), Some("false"));
        assert_eq!(second.call_sid, CALL_SID);
        assert_eq!(second.title, "Incoming call — mode: Interview");
        assert_eq!(second.data.get("update").map(String::as_str), Some("true"));
        assert_eq!(
            second.data.get("mode").map(String::as_str),
            Some("interview")
        );
    }

    consumer.abort();
    dispatcher.abort();
    cleanup(&pool).await;
    Ok(())
}
