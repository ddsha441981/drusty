//! E2E HTTP tests for the call action endpoints (T-048): auth, state guards
//! (invalid state → 409), idempotency keys, double-accept idempotent, and the
//! control channel feeding a mock session `select!` loop. Skips without
//! `DATABASE_URL`.

use std::sync::Arc;
use std::time::Duration;

use admin_api::{router, AppState, Config};
use axum::body::to_bytes;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use domain_core::{CallSession, CallState, Mode, Trigger};
use policy::{ControlChannel, ControlledSession};
use router::vault::MasterKey;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const MASTER_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ADMIN_PASSWORD: &str = "test-admin-pass-987";

async fn post(
    app: &Router,
    uri: &str,
    bearer: Option<&str>,
    idempotency_key: Option<&str>,
) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
    let mut builder = Request::builder().method(Method::POST).uri(uri);
    if let Some(token) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(key) = idempotency_key {
        builder = builder.header("Idempotency-Key", key);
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
    let body: Value = serde_json::from_slice(&bytes)?;
    Ok((status, body))
}

fn conversing_session() -> ControlledSession {
    let (session, _) = CallSession::start();
    let mut controlled = ControlledSession::new(session);
    let _ = controlled.apply_trigger(Trigger::GreetingComplete);
    let _ = controlled.apply_trigger(Trigger::ModeClassified(Mode::Normal));
    controlled
}

fn spawn_mock_session(mut channel: ControlChannel) -> tokio::task::JoinHandle<CallState> {
    tokio::spawn(async move {
        let mut session = conversing_session();
        let mut ticker = tokio::time::interval(Duration::from_millis(50));
        loop {
            tokio::select! {
                keep = channel.serve(&mut session) => {
                    if !keep {
                        break;
                    }
                }
                _ = ticker.tick() => {}
            }
        }
        session.state()
    })
}

async fn insert_call(
    pool: &PgPool,
    tenant: Uuid,
    tag: &str,
) -> Result<(Uuid, String), Box<dyn std::error::Error>> {
    let call_sid = format!("CA-T048-{tag}-{}", Uuid::new_v4());
    let call_id: Uuid = sqlx::query_scalar(
        "INSERT INTO calls (tenant_id, call_sid, alias, consent_note) \
         VALUES ($1, $2, 'CALLER-4', 'recorded by AI assistant') RETURNING id",
    )
    .bind(tenant)
    .bind(&call_sid)
    .fetch_one(pool)
    .await?;
    Ok((call_id, call_sid))
}

#[tokio::test]
async fn action_endpoints_e2e_guards_idempotency_and_status_matrix(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind("actions-api-test")
        .execute(&pool)
        .await?;
    let (call_id, call_sid) = insert_call(&pool, tenant, "A").await?;

    let master = MasterKey::from_base64(MASTER_B64)?;
    let config = Config::new(ADMIN_PASSWORD, tenant);
    let state = Arc::new(AppState::new(pool.clone(), master, config).await?);
    let app = router(state.clone());

    let (channel, _sender) = state.controls().register(call_sid.clone());
    let session = spawn_mock_session(channel);

    // Auth required on action endpoints.
    let accept_uri = format!("/calls/{call_id}/accept");
    let (status, _) = post(&app, &accept_uri, None, None).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Unknown call → 404.
    let unknown = format!("/calls/{}/accept", Uuid::new_v4());
    let (status, body) = post(&app, &unknown, Some(ADMIN_PASSWORD), None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "call not found");

    // Accept applied → 200 transferring + transfer_requested event.
    let (status, body) = post(&app, &accept_uri, Some(ADMIN_PASSWORD), None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "action": "accept",
            "status": "applied",
            "state": "transferring",
            "events": ["transfer_requested"],
        })
    );

    // Double-accept is idempotent (duplicate, no new transition).
    let (status, body) = post(&app, &accept_uri, Some(ADMIN_PASSWORD), None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "duplicate");
    assert_eq!(body["state"], "transferring");
    assert_eq!(body["events"], json!([]));

    // Declining from Transferring ends the call.
    let decline_uri = format!("/calls/{call_id}/decline");
    let (status, body) = post(
        &app,
        &decline_uri,
        Some(ADMIN_PASSWORD),
        Some("decline-key-1"),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "action": "decline",
            "status": "applied",
            "state": "ended",
            "events": ["call_ended"],
        })
    );

    // Same idempotency key replays the cached 200 even though the call ended.
    let (status, replay) = post(
        &app,
        &decline_uri,
        Some(ADMIN_PASSWORD),
        Some("decline-key-1"),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replay, body);

    // Ended state → 409 invalid state for accept and take-message.
    let (status, body) = post(&app, &accept_uri, Some(ADMIN_PASSWORD), None).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "invalid state");
    assert_eq!(body["state"], "ended");
    assert_eq!(body["action"], "accept");
    let take_uri = format!("/calls/{call_id}/take-message");
    let (status, body) = post(&app, &take_uri, Some(ADMIN_PASSWORD), None).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "invalid state");
    assert_eq!(body["action"], "take-message");

    // Bad idempotency key rejected with 400.
    let (status, body) = post(&app, &accept_uri, Some(ADMIN_PASSWORD), Some("  ")).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid idempotency key");

    // Call row without a live session → 409 call not live.
    let (offline_id, _) = insert_call(&pool, tenant, "OFFLINE").await?;
    let offline_uri = format!("/calls/{offline_id}/take-message");
    let (status, body) = post(&app, &offline_uri, Some(ADMIN_PASSWORD), None).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "call not live");

    // Take-message on a fresh live call → applied TakingMessage, repeat duplicate.
    let (call2_id, call2_sid) = insert_call(&pool, tenant, "B").await?;
    let (channel2, _sender2) = state.controls().register(call2_sid);
    let session2 = spawn_mock_session(channel2);
    let take2 = format!("/calls/{call2_id}/take-message");
    let (status, body) = post(&app, &take2, Some(ADMIN_PASSWORD), None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["action"], "take-message");
    assert_eq!(body["status"], "applied");
    assert_eq!(body["state"], "taking_message");
    let (status, body) = post(&app, &take2, Some(ADMIN_PASSWORD), None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "duplicate");
    assert_eq!(body["state"], "taking_message");

    session.abort();
    session2.abort();
    state.controls().unregister(&call_sid);
    let _ = sqlx::query("DELETE FROM calls WHERE tenant_id = $1")
        .bind(tenant)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(&pool)
        .await;
    Ok(())
}
