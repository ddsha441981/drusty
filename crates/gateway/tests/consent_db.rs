//! Integration test for consent greeting + timestamped consent note (T-038):
//! a signed inbound webhook serves the config greeting in TwiML and persists
//! a `calls` row with a timestamped `consent_note`; retries keep the first
//! note; the migration enforces NOT NULL + non-blank. Skips without
//! `DATABASE_URL`.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use gateway::config::{Config, Store};
use gateway::identity::MemoryLabels;
use gateway::webhook::{router, InboundState, DEFAULT_OWNER_APP_IDENTITY};
use ports::telephony::AppIdentity;
use sqlx::{PgPool, Row};
use tower::ServiceExt;
use uuid::Uuid;

const TOKEN: &str = "test-auth-token-0123456789";
const ACCOUNT_SID: &str = "AC00000000000000000000000000000001";
const CALL_SID: &str = "CA1234567890abcdef1234567890abcdef";
const PUBLIC_URL: &str = "https://gateway.test";
const VALID_SIG: &str = "P9FaGMtn/CjXcH+isXacTTZRhQ8=";
const TENANT: Uuid = Uuid::from_u128(1);

fn state(pool: PgPool) -> Result<InboundState, Box<dyn std::error::Error>> {
    let twilio_config = twilio::Config::new(ACCOUNT_SID, TOKEN)
        .ok()
        .ok_or("twilio config")?;
    Ok(InboundState {
        telephony: Arc::new(twilio::Client::new(twilio_config)),
        auth_token: TOKEN.to_owned(),
        account_sid: ACCOUNT_SID.to_owned(),
        public_url: PUBLIC_URL.to_owned(),
        owner_number: None,
        owner_app_identity: AppIdentity::new(DEFAULT_OWNER_APP_IDENTITY),
        pii: Some(Arc::new(pii_guard::MemoryVault::new())),
        labels: Arc::new(MemoryLabels::new()),
        config: Arc::new(Store::new(Config::code_defaults())),
        flow: Arc::new(policy::ToggleStore::new(policy::ToggleState::On)),
        pool: Some(pool),
    })
}

async fn post_inbound(state: InboundState) -> Result<(StatusCode, String), String> {
    let params = BTreeMap::from([
        ("AccountSid", ACCOUNT_SID),
        ("CallSid", CALL_SID),
        ("CallStatus", "ringing"),
        ("From", "+919876543210"),
        ("To", "+911234567890"),
    ]);
    let body = form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params.iter())
        .finish();
    let request = Request::builder()
        .method("POST")
        .uri("/telephony/voice/inbound")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(twilio::signature::SIGNATURE_HEADER, VALID_SIG)
        .body(Body::from(body))
        .map_err(|e| e.to_string())?;
    let response = router(state)
        .oneshot(request)
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 256 * 1024)
        .await
        .map_err(|e| e.to_string())?;
    Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
}

async fn cleanup(pool: &PgPool) {
    let _ = sqlx::query("DELETE FROM calls WHERE tenant_id = $1 AND call_sid = $2")
        .bind(TENANT)
        .bind(CALL_SID)
        .execute(pool)
        .await;
}

#[tokio::test]
async fn consent_greeting_and_timestamped_note_persisted() -> Result<(), Box<dyn std::error::Error>>
{
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    cleanup(&pool).await;

    // Schema: consent_note NOT NULL + non-blank check from 0003 migration.
    let nullable: String = sqlx::query_scalar(
        "SELECT is_nullable FROM information_schema.columns \
         WHERE table_name = 'calls' AND column_name = 'consent_note'",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(nullable, "NO");
    let blank = sqlx::query(
        "INSERT INTO calls (tenant_id, call_sid, alias, consent_note) VALUES ($1, $2, $3, '   ')",
    )
    .bind(TENANT)
    .bind(format!("CA-blank-{}", Uuid::new_v4().simple()))
    .bind("CALLER-0")
    .execute(&pool)
    .await;
    assert!(blank.is_err(), "blank consent_note must be rejected");

    // Signed inbound call → greeting served + row persisted.
    let (status, body) = post_inbound(state(pool.clone())?).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.starts_with(&format!(
            "<Response><Say language=\"hi-IN\">{}</Say><Connect><Stream",
            gateway::config::DEFAULT_GREETING
        )),
        "greeting missing: {body}"
    );
    let row = sqlx::query(
        "SELECT alias, consent_note, mode, flow FROM calls \
         WHERE tenant_id = $1 AND call_sid = $2",
    )
    .bind(TENANT)
    .bind(CALL_SID)
    .fetch_one(&pool)
    .await?;
    let alias: String = row.try_get("alias")?;
    let note: String = row.try_get("consent_note")?;
    let mode: String = row.try_get("mode")?;
    let flow: String = row.try_get("flow")?;
    assert_eq!(alias, "CALLER-1");
    assert_eq!(mode, "anonymous");
    assert_eq!(flow, "direct");
    let prefix = gateway::consent::CONSENT_NOTE_PREFIX;
    assert!(note.starts_with(prefix), "note: {note}");
    let Some(ts) = note.strip_prefix(prefix) else {
        return Err("missing timestamp prefix".into());
    };
    assert_eq!(ts.len(), 20, "timestamp: {ts}");
    assert!(ts.ends_with('Z'), "timestamp: {ts}");
    assert!(
        ts.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            10 => b == b'T',
            13 | 16 => b == b':',
            19 => b == b'Z',
            _ => b.is_ascii_digit(),
        }),
        "timestamp format: {ts}"
    );
    assert!(!note.contains("9876543210"), "raw number in note: {note}");

    // Retried webhook: single row, first consent note preserved.
    sqlx::query(
        "UPDATE calls SET consent_note = 'first-note' WHERE tenant_id = $1 AND call_sid = $2",
    )
    .bind(TENANT)
    .bind(CALL_SID)
    .execute(&pool)
    .await?;
    let (status, _) = post_inbound(state(pool.clone())?).await?;
    assert_eq!(status, StatusCode::OK);
    let (count, persisted): (i64, String) = sqlx::query_as(
        "SELECT count(*) OVER (), consent_note FROM calls \
         WHERE tenant_id = $1 AND call_sid = $2",
    )
    .bind(TENANT)
    .bind(CALL_SID)
    .fetch_one(&pool)
    .await?;
    assert_eq!(count, 1);
    assert_eq!(persisted, "first-note");

    cleanup(&pool).await;
    Ok(())
}
