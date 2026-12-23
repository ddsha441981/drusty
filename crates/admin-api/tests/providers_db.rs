//! E2E tests for the `/providers` REST API (T-022): single-user auth, masked
//! key contract, add→list→rotate→disable flow, test-ping health, and route
//! hot-reload on mutation. Skips when `DATABASE_URL` is unset.

use std::sync::Arc;
use std::time::Duration;

use admin_api::{router, AppState, Config};
use axum::body::to_bytes;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use ports::Task;
use router::vault::MasterKey;
use serde_json::{json, Value};
use sqlx::PgPool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tower::ServiceExt;
use uuid::Uuid;

const MASTER_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ADMIN_PASSWORD: &str = "test-admin-pass-987";

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> Result<(StatusCode, Vec<u8>), Box<dyn std::error::Error>> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            axum::body::Body::from(value.to_string())
        }
        None => axum::body::Body::empty(),
    };
    let response = match app.clone().oneshot(builder.body(body)?).await {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    Ok((status, bytes.to_vec()))
}

fn parse(bytes: &[u8]) -> Result<Value, Box<dyn std::error::Error>> {
    Ok(serde_json::from_slice(bytes)?)
}

fn contains_secret(bytes: &[u8], secret: &str) -> bool {
    String::from_utf8_lossy(bytes).contains(secret)
}

async fn spawn_models_mock(
    statuses: Vec<u16>,
) -> Result<(String, oneshot::Receiver<String>), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let mut tx = Some(tx);
        for status in statuses {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            loop {
                match socket.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        request.extend_from_slice(&buf[..read]);
                        if request.windows(4).any(|window| window == b"\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
            if let Some(sender) = tx.take() {
                let _ = sender.send(String::from_utf8_lossy(&request).into_owned());
            }
            let (reason, body) = if status == 200 {
                ("OK", r#"{"data":[]}"#)
            } else {
                ("Service Unavailable", r#"{"error":"down"}"#)
            };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    Ok((format!("http://{addr}/v1"), rx))
}

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM routes WHERE tenant_id = $1")
        .bind(tenant)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM keys WHERE tenant_id = $1")
        .bind(tenant)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM providers WHERE tenant_id = $1")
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
async fn providers_db_e2e_add_list_rotate_disable_masked_ping_and_reload(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind("providers-api-test")
        .execute(&pool)
        .await?;

    let (mock_url, auth_rx) = spawn_models_mock(vec![200, 503]).await?;
    let master = MasterKey::from_base64(MASTER_B64)?;
    let config = Config::new(ADMIN_PASSWORD, tenant).with_ping_timeout(Duration::from_secs(2));
    let state = Arc::new(AppState::new(pool.clone(), master, config).await?);
    let app = router(state.clone());

    let secret = "test-secret-original-1234";
    let rotated = "test-secret-rotated-5678";

    // Auth middleware: missing and wrong bearer are rejected.
    let (status, body) = send(&app, Method::GET, "/providers", None, None).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(contains_secret(&body, "unauthorized"));
    let (status, _) = send(&app, Method::GET, "/providers", Some("wrong-pass"), None).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = send(&app, Method::GET, "/providers", Some(ADMIN_PASSWORD), None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(parse(&body)?["providers"].as_array().map(Vec::len), Some(0));

    // Add provider with initial key.
    let (status, body) = send(
        &app,
        Method::POST,
        "/providers",
        Some(ADMIN_PASSWORD),
        Some(json!({
            "name": "openrouter",
            "base_url": mock_url,
            "kind": "openai-compatible",
            "priority": 10,
            "weight": 2,
            "secret": secret,
            "label": "primary"
        })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED);
    assert!(
        !contains_secret(&body, secret),
        "add response leaked secret"
    );
    let added = parse(&body)?;
    let Some(provider_id_text) = added["id"].as_str() else {
        return Err("add response missing provider id".into());
    };
    let provider_id = Uuid::parse_str(provider_id_text)?;
    assert_eq!(added["enabled"], true);
    assert_eq!(added["priority"], 10);
    assert_eq!(added["weight"], 2);
    assert_eq!(added["status"], "unknown");
    assert_eq!(added["keys"][0]["masked"], "****1234");
    assert_eq!(added["keys"].as_array().map(Vec::len), Some(1));

    // Duplicate provider name maps to 409.
    let (status, _) = send(
        &app,
        Method::POST,
        "/providers",
        Some(ADMIN_PASSWORD),
        Some(json!({
            "name": "openrouter",
            "base_url": mock_url,
            "kind": "openai-compatible"
        })),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);

    // Seed a brain route so the route store snapshot changes on reload.
    sqlx::query(
        "INSERT INTO routes (tenant_id, task, level, provider_id, model, params) \
         VALUES ($1, 'brain', 1, $2, 'test-model', '{}'::jsonb)",
    )
    .bind(tenant)
    .bind(provider_id)
    .execute(&pool)
    .await?;
    let Some(mut rx) = state.subscribe_routes(Task::Brain) else {
        return Err("brain route store missing".into());
    };

    // Rotate: new key active, old key disabled, watch notified with route.
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/providers/{provider_id}/rotate"),
        Some(ADMIN_PASSWORD),
        Some(json!({ "secret": rotated, "label": "rotated" })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED);
    assert!(!contains_secret(&body, rotated), "rotate leaked secret");
    assert!(!contains_secret(&body, secret), "rotate leaked old secret");
    let rotated_json = parse(&body)?;
    assert_eq!(rotated_json["masked"], "****5678");
    assert_eq!(rotated_json["label"], "rotated");
    let reloaded = tokio::time::timeout(Duration::from_secs(2), rx.changed()).await;
    let snapshot_models: Vec<String> = rx
        .borrow()
        .iter()
        .map(|entry| entry.model.clone())
        .collect();
    assert!(
        matches!(reloaded, Ok(Ok(()))),
        "rotate did not reload routes"
    );
    assert_eq!(snapshot_models, vec!["test-model".to_owned()]);

    // List: masked keys only, old disabled, new enabled.
    let (status, body) = send(&app, Method::GET, "/providers", Some(ADMIN_PASSWORD), None).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!contains_secret(&body, secret));
    assert!(!contains_secret(&body, rotated));
    let listed = parse(&body)?;
    let keys = listed["providers"][0]["keys"]
        .as_array()
        .map(|items| items.to_vec())
        .unwrap_or_default();
    assert_eq!(keys.len(), 2);
    let old_enabled = keys
        .iter()
        .find(|key| key["masked"] == "****1234")
        .and_then(|key| key["enabled"].as_bool());
    let new_enabled = keys
        .iter()
        .find(|key| key["masked"] == "****5678")
        .and_then(|key| key["enabled"].as_bool());
    assert_eq!(old_enabled, Some(false));
    assert_eq!(new_enabled, Some(true));

    // Disable: provider excluded, routes reloaded to empty, still masked.
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/providers/{provider_id}/disable"),
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!contains_secret(&body, secret));
    assert!(!contains_secret(&body, rotated));
    let disabled = parse(&body)?;
    assert_eq!(disabled["enabled"], false);
    let reloaded = tokio::time::timeout(Duration::from_secs(2), rx.changed()).await;
    assert!(
        matches!(reloaded, Ok(Ok(()))),
        "disable did not reload routes"
    );
    assert!(rx.borrow().is_empty(), "disabled provider still in routes");

    // Ping: healthy on 200, unhealthy on 503; active (rotated) key is sent.
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/providers/{provider_id}/ping"),
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let first_ping = parse(&body)?;
    assert_eq!(first_ping["ok"], true);
    assert_eq!(first_ping["http_status"], 200);
    let request = auth_rx.await?;
    assert!(
        request.contains(&format!("Bearer {rotated}")),
        "ping did not use active rotated key"
    );
    assert!(!request.contains(secret), "ping used disabled old key");

    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/providers/{provider_id}/ping"),
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let second_ping = parse(&body)?;
    assert_eq!(second_ping["ok"], false);
    assert_eq!(second_ping["http_status"], 503);

    let (status, body) = send(&app, Method::GET, "/providers", Some(ADMIN_PASSWORD), None).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!contains_secret(&body, rotated));
    let after_ping = parse(&body)?;
    assert_eq!(after_ping["providers"][0]["status"], "unhealthy");

    // Unknown provider → 404.
    let missing = Uuid::new_v4();
    let (status, _) = send(
        &app,
        Method::POST,
        &format!("/providers/{missing}/ping"),
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    cleanup(&pool, tenant).await?;
    Ok(())
}
