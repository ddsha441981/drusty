//! E2E HTTP tests for the short-lived voice-room token endpoint (T-088):
//! auth guards, room-scoped mint response, active-call guard, invalid TTL
//! config, unconfigured state and token log redaction. Skips without
//! `DATABASE_URL`.

use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use admin_api::{router, AppState, Config};
use axum::body::to_bytes;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use livekit_adapter::{Client as LiveKitClient, Config as LiveKitConfig};
use router::vault::MasterKey;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const MASTER_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ADMIN_PASSWORD: &str = "test-admin-pass-987";
const LIVEKIT_URL: &str = "wss://example.livekit.cloud";
const LIVEKIT_KEY: &str = "test-key-0001";

static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();

#[derive(Clone)]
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

fn capture_logs() -> &'static Arc<Mutex<Vec<u8>>> {
    LOGS.get_or_init(|| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let writer = Capture(buf.clone());
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
        buf
    })
}

fn captured_text() -> String {
    let Some(buf) = LOGS.get() else {
        return String::new();
    };
    match buf.lock() {
        Ok(inner) => String::from_utf8_lossy(&inner).into_owned(),
        Err(_) => String::new(),
    }
}

async fn send(
    app: &Router,
    uri: &str,
    bearer: Option<&str>,
    cookie: Option<&str>,
    body: Option<Value>,
) -> Result<(StatusCode, Option<String>, Value), Box<dyn std::error::Error>> {
    let mut builder = Request::builder().method(Method::POST).uri(uri);
    if let Some(token) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(value) = cookie {
        builder = builder.header(header::COOKIE, value);
    }
    let payload = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            axum::body::Body::from(serde_json::to_vec(&value)?)
        }
        None => axum::body::Body::empty(),
    };
    let response = match app.clone().oneshot(builder.body(payload)?).await {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let status = response.status();
    let set_cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    let json: Value = serde_json::from_slice(&bytes)?;
    Ok((status, set_cookie, json))
}

fn cookie_pair(set_cookie: &str) -> String {
    set_cookie
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn livekit_config() -> Result<LiveKitConfig, Box<dyn std::error::Error>> {
    Ok(LiveKitConfig::new(
        LIVEKIT_URL,
        LIVEKIT_KEY,
        "test-signing-value",
    )?)
}

async fn insert_call(
    pool: &PgPool,
    tenant: Uuid,
    tag: &str,
) -> Result<(Uuid, String), Box<dyn std::error::Error>> {
    let call_sid = format!("CA-T088-{tag}-{}", Uuid::new_v4());
    let call_id: Uuid = sqlx::query_scalar(
        "INSERT INTO calls (tenant_id, call_sid, alias, consent_note) \
         VALUES ($1, $2, 'CALLER-8', 'recorded by AI assistant') RETURNING id",
    )
    .bind(tenant)
    .bind(&call_sid)
    .fetch_one(pool)
    .await?;
    Ok((call_id, call_sid))
}

async fn app_with_room(
    pool: &PgPool,
    config: Config,
) -> Result<Router, Box<dyn std::error::Error>> {
    let master = MasterKey::from_base64(MASTER_B64)?;
    let state = AppState::new(pool.clone(), master, config)
        .await?
        .with_voice_room(Arc::new(LiveKitClient::new(livekit_config()?)), LIVEKIT_URL);
    Ok(router(Arc::new(state)))
}

#[tokio::test]
async fn voice_token_endpoint_e2e_guards_and_redaction() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let _ = capture_logs();
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind("voice-token-test")
        .execute(&pool)
        .await?;
    let (call_id, call_sid) = insert_call(&pool, tenant, "A").await?;
    let app = app_with_room(&pool, Config::new(ADMIN_PASSWORD, tenant)).await?;
    let uri = format!("/calls/{call_id}/voice-token");
    let expected_room = format!("call-{call_sid}");

    // Unauthenticated → 401.
    let (status, _, body) = send(&app, &uri, None, None, None).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "unauthorized");

    // Panel session cookie (same auth as /auth/session) → 200.
    let (status, set_cookie, _) = send(
        &app,
        "/auth/login",
        None,
        None,
        Some(json!({ "password": ADMIN_PASSWORD })),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let Some(set_cookie) = set_cookie else {
        return Ok(());
    };
    let cookie = cookie_pair(&set_cookie);
    let (status, _, body) = send(&app, &uri, None, Some(&cookie), None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["room"], expected_room);

    // Bearer auth → 200 with room-scoped short-lived token shape.
    let (status, _, body) = send(&app, &uri, Some(ADMIN_PASSWORD), None, None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["room"], expected_room);
    assert_eq!(body["url"], LIVEKIT_URL);
    assert_eq!(body["expires_in"], 90);
    let Some(token) = body["token"].as_str() else {
        return Ok(());
    };
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3);
    let Some(payload_b64) = parts.get(1) else {
        return Ok(());
    };
    let payload_bytes = URL_SAFE_NO_PAD.decode(payload_b64)?;
    let payload: Value = serde_json::from_slice(&payload_bytes)?;
    assert_eq!(payload["sub"], "owner");
    assert_eq!(payload["iss"], LIVEKIT_KEY);
    assert_eq!(payload["video"]["room"], expected_room);
    assert_eq!(payload["video"]["roomJoin"], true);
    assert_eq!(payload["video"]["canPublish"], true);
    assert_eq!(payload["video"]["canSubscribe"], true);
    let exp = payload["exp"].as_u64().unwrap_or(0);
    let nbf = payload["nbf"].as_u64().unwrap_or(0);
    assert_eq!(exp.saturating_sub(nbf), 90);

    // Token never appears in logs; the mint log line does (no token value).
    let logs = captured_text();
    assert!(logs.contains("voice room token minted"));
    assert!(!logs.contains(token));

    // Unknown call → 404.
    let unknown_uri = format!("/calls/{}/voice-token", Uuid::new_v4());
    let (status, _, body) = send(&app, &unknown_uri, Some(ADMIN_PASSWORD), None, None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "call not found");

    // Ended call → 409.
    let (ended_id, _) = insert_call(&pool, tenant, "B").await?;
    sqlx::query("UPDATE calls SET ended_at = now() WHERE id = $1")
        .bind(ended_id)
        .execute(&pool)
        .await?;
    let ended_uri = format!("/calls/{ended_id}/voice-token");
    let (status, _, body) = send(&app, &ended_uri, Some(ADMIN_PASSWORD), None, None).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "call not active");

    // Invalid TTL config → adapter rejects, 500 and no token leaked.
    let bad_ttl_app = app_with_room(
        &pool,
        Config::new(ADMIN_PASSWORD, tenant).with_voice_token_ttl(Duration::from_secs(30)),
    )
    .await?;
    let (status, _, body) = send(&bad_ttl_app, &uri, Some(ADMIN_PASSWORD), None, None).await?;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body["error"], "internal error");
    assert!(body.get("token").is_none());

    // No voice-room adapter attached → 503.
    let master = MasterKey::from_base64(MASTER_B64)?;
    let plain_state =
        AppState::new(pool.clone(), master, Config::new(ADMIN_PASSWORD, tenant)).await?;
    let plain_app = router(Arc::new(plain_state));
    let (status, _, body) = send(&plain_app, &uri, Some(ADMIN_PASSWORD), None, None).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "voice room not configured");

    Ok(())
}
