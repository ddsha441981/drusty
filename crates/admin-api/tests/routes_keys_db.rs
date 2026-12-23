//! E2E tests for T-062 backend support: per-key health (`GET /keys/health`
//! with masked keys + counters + cooldown), provider edit (`PUT /providers/{id}`)
//! and per-task route priority reorder (`GET /routes`, `PUT /routes/{task}/order`)
//! with persistence + router hot-reload. Skips when `DATABASE_URL` is unset.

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

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    for statement in [
        "DELETE FROM routes WHERE tenant_id = $1",
        "DELETE FROM keys WHERE tenant_id = $1",
        "DELETE FROM providers WHERE tenant_id = $1",
        "DELETE FROM tenants WHERE id = $1",
    ] {
        sqlx::query(statement).bind(tenant).execute(pool).await?;
    }
    Ok(())
}

#[tokio::test]
async fn routes_reorder_persists_reloads_and_key_health_is_masked(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind("routes-keys-api-test")
        .execute(&pool)
        .await?;
    let master = MasterKey::from_base64(MASTER_B64)?;
    let config = Config::new(ADMIN_PASSWORD, tenant);
    let state = Arc::new(AppState::new(pool.clone(), master, config).await?);
    let app = router(state.clone());

    // Auth is required on every new endpoint.
    for (method, uri, body) in [
        (Method::GET, "/keys/health", None),
        (Method::GET, "/routes", None),
        (
            Method::PUT,
            "/routes/brain/order",
            Some(json!({ "route_ids": [] })),
        ),
    ] {
        let (status, _) = send(&app, method, uri, None, body).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri} accepted anonymous");
    }

    let secret_a = "secret-primary-aaaa-1111";
    let secret_b = "secret-backup-bbbb-2222";
    let (status, body) = send(
        &app,
        Method::POST,
        "/providers",
        Some(ADMIN_PASSWORD),
        Some(json!({
            "name": "primary-llm",
            "base_url": "https://primary.test/v1",
            "kind": "openai-compatible",
            "priority": 10,
            "weight": 1,
            "secret": secret_a,
            "label": "primary"
        })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED);
    let provider_a = Uuid::parse_str(
        parse(&body)?["id"]
            .as_str()
            .ok_or("missing provider a id")?,
    )?;
    let (status, body) = send(
        &app,
        Method::POST,
        "/providers",
        Some(ADMIN_PASSWORD),
        Some(json!({
            "name": "backup-llm",
            "base_url": "https://backup.test/v1",
            "kind": "openai-compatible",
            "priority": 100,
            "weight": 1,
            "secret": secret_b,
            "label": "backup"
        })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED);
    let provider_b = Uuid::parse_str(
        parse(&body)?["id"]
            .as_str()
            .ok_or("missing provider b id")?,
    )?;

    // Seed brain routes: A level 1, B level 2 (effective order A then B).
    let mut route_ids = Vec::new();
    for (level, provider) in [(1, provider_a), (2, provider_b)] {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO routes (tenant_id, task, level, provider_id, model, params) \
             VALUES ($1, 'brain', $2, $3, 'test-model', '{}'::jsonb) RETURNING id",
        )
        .bind(tenant)
        .bind(level)
        .bind(provider)
        .fetch_one(&pool)
        .await?;
        route_ids.push(id);
    }
    let (route_a, route_b) = (route_ids[0], route_ids[1]);

    // GET /routes lists effective order: A then B.
    let (status, body) = send(&app, Method::GET, "/routes", Some(ADMIN_PASSWORD), None).await?;
    assert_eq!(status, StatusCode::OK);
    let listed = parse(&body)?;
    let rows = listed["routes"].as_array().cloned().unwrap_or_default();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], route_a.to_string());
    assert_eq!(rows[0]["provider_name"], "primary-llm");
    assert_eq!(rows[0]["priority"], 10);
    assert_eq!(rows[1]["id"], route_b.to_string());

    // Validation: unknown task, duplicates, mismatched ids all → 400.
    let (status, _) = send(
        &app,
        Method::PUT,
        "/routes/unknown/order",
        Some(ADMIN_PASSWORD),
        Some(json!({ "route_ids": [route_a, route_b] })),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(
        &app,
        Method::PUT,
        "/routes/brain/order",
        Some(ADMIN_PASSWORD),
        Some(json!({ "route_ids": [route_a, route_a] })),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(
        &app,
        Method::PUT,
        "/routes/brain/order",
        Some(ADMIN_PASSWORD),
        Some(json!({ "route_ids": [route_a] })),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(
        &app,
        Method::PUT,
        "/routes/brain/order",
        Some(ADMIN_PASSWORD),
        Some(json!({ "route_ids": [route_a, Uuid::new_v4()] })),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Reorder: drag B before A → persisted levels/priorities + hot reload.
    let Some(mut rx) = state.subscribe_routes(Task::Brain) else {
        return Err("brain route store missing".into());
    };
    let (status, body) = send(
        &app,
        Method::PUT,
        "/routes/brain/order",
        Some(ADMIN_PASSWORD),
        Some(json!({ "route_ids": [route_b, route_a] })),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let reordered = parse(&body)?;
    let rows = reordered["routes"].as_array().cloned().unwrap_or_default();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], route_b.to_string());
    assert_eq!(rows[0]["level"], 1);
    assert_eq!(rows[0]["priority"], 1);
    assert_eq!(rows[1]["id"], route_a.to_string());
    assert_eq!(rows[1]["level"], 2);
    assert_eq!(rows[1]["priority"], 2);

    // Router hot-reload notified subscribers with the new failover order.
    let changed = tokio::time::timeout(Duration::from_secs(2), rx.changed()).await;
    assert!(
        matches!(changed, Ok(Ok(()))),
        "reorder did not notify routes"
    );
    let snapshot_providers: Vec<Uuid> = rx.borrow().iter().map(|e| e.provider_id).collect();
    assert_eq!(snapshot_providers, vec![provider_b, provider_a]);

    // DB persistence: levels + priorities.
    let db_levels: Vec<(Uuid, i32)> = sqlx::query_as(
        "SELECT id, level FROM routes WHERE tenant_id = $1 AND task = 'brain' ORDER BY level",
    )
    .bind(tenant)
    .fetch_all(&pool)
    .await?;
    assert_eq!(db_levels, vec![(route_b, 1), (route_a, 2)]);
    let priority_b: i32 =
        sqlx::query_scalar("SELECT priority FROM providers WHERE id = $1 AND tenant_id = $2")
            .bind(provider_b)
            .bind(tenant)
            .fetch_one(&pool)
            .await?;
    assert_eq!(priority_b, 1);

    // Fresh AppState (restart) loads the persisted order from the DB.
    let fresh_master = MasterKey::from_base64(MASTER_B64)?;
    let fresh = Arc::new(
        AppState::new(
            pool.clone(),
            fresh_master,
            Config::new(ADMIN_PASSWORD, tenant),
        )
        .await?,
    );
    let Some(fresh_rx) = fresh.subscribe_routes(Task::Brain) else {
        return Err("fresh brain route store missing".into());
    };
    let fresh_order: Vec<Uuid> = fresh_rx.borrow().iter().map(|e| e.provider_id).collect();
    assert_eq!(fresh_order, vec![provider_b, provider_a]);

    // Provider edit: rename + weight, reload, conflict, 404, empty body.
    let (status, body) = send(
        &app,
        Method::PUT,
        &format!("/providers/{provider_b}"),
        Some(ADMIN_PASSWORD),
        Some(json!({ "name": "backup-renamed", "weight": 3 })),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let edited = parse(&body)?;
    assert_eq!(edited["name"], "backup-renamed");
    assert_eq!(edited["weight"], 3);
    assert_eq!(edited["priority"], 1);
    assert!(!String::from_utf8_lossy(&body).contains(secret_b));
    let (status, _) = send(
        &app,
        Method::PUT,
        &format!("/providers/{provider_b}"),
        Some(ADMIN_PASSWORD),
        Some(json!({ "name": "primary-llm" })),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = send(
        &app,
        Method::PUT,
        &format!("/providers/{}", Uuid::new_v4()),
        Some(ADMIN_PASSWORD),
        Some(json!({ "name": "ghost" })),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(
        &app,
        Method::PUT,
        &format!("/providers/{provider_b}"),
        Some(ADMIN_PASSWORD),
        Some(json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Key health: masked keys with zero counters initially.
    let (status, body) = send(
        &app,
        Method::GET,
        "/keys/health",
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8_lossy(&body).into_owned();
    assert!(!text.contains(secret_a), "health leaked secret a");
    assert!(!text.contains(secret_b), "health leaked secret b");
    let health = parse(&body)?;
    let keys = health["keys"].as_array().cloned().unwrap_or_default();
    assert_eq!(keys.len(), 2);
    let key_a = keys
        .iter()
        .find(|k| k["provider_id"] == provider_a.to_string())
        .ok_or("missing key a health")?;
    assert_eq!(key_a["masked"], "****1111");
    assert_eq!(key_a["requests"], 0);
    assert_eq!(key_a["errors"], 0);
    assert!(key_a["cooldown_until"].is_null());
    let key_a_id = Uuid::parse_str(key_a["id"].as_str().ok_or("missing key a id")?)?;

    // Counters: one success, one rate-limited error, success clears cooldown.
    let store = router::vault::KeyStore::new(pool.clone(), MasterKey::from_base64(MASTER_B64)?);
    store.record_request(tenant, key_a_id).await?;
    store.record_error(tenant, key_a_id, Some(60)).await?;
    let (status, body) = send(
        &app,
        Method::GET,
        "/keys/health",
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let health = parse(&body)?;
    let key_a = health["keys"]
        .as_array()
        .and_then(|items| items.iter().find(|k| k["id"] == key_a_id.to_string()))
        .cloned()
        .ok_or("missing key a after counters")?;
    assert_eq!(key_a["requests"], 1);
    assert_eq!(key_a["errors"], 1);
    assert!(
        key_a["cooldown_until"].is_string(),
        "rate-limit cooldown missing: {}",
        key_a["cooldown_until"]
    );
    store.record_request(tenant, key_a_id).await?;
    let health = store.health(tenant).await?;
    let key_a = health
        .iter()
        .find(|k| k.key.id == key_a_id)
        .ok_or("missing key a in store health")?;
    assert_eq!(key_a.requests, 2);
    assert_eq!(key_a.errors, 1);
    assert!(key_a.cooldown_until.is_none());

    cleanup(&pool, tenant).await?;
    Ok(())
}
