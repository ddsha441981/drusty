//! E2E HTTP tests for the feedback endpoints (T-058): auth, rating
//! validation, 404 on unknown call, prompt-version keying (changes when the
//! mode prompt changes), re-rating and the stats endpoint. Skips without
//! `DATABASE_URL`.

use std::sync::Arc;

use admin_api::{router, AppState, Config};
use axum::body::to_bytes;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use policy::prompt_version;
use router::vault::MasterKey;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const MASTER_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ADMIN_PASSWORD: &str = "test-admin-pass-987";
const PROMPT_A: &str = "You are drusty, the owner's AI call secretary. Version A.";
const PROMPT_B: &str = "You are drusty, the owner's AI call secretary. Version B.";
const CONTEXT_CARD: &str = "Owner availability: {{availability}}.";

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<&Value>,
) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let request = match body {
        Some(value) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(value.to_string()))?,
        None => builder.body(axum::body::Body::empty())?,
    };
    let response = match app.clone().oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok((status, value))
}

async fn insert_call(pool: &PgPool, tenant: Uuid, mode: &str) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO calls (tenant_id, call_sid, alias, mode, consent_note) \
         VALUES ($1, $2, 'CALLER-1', $3, 'recorded by AI assistant') RETURNING id",
    )
    .bind(tenant)
    .bind(format!("CA-T058-{}", Uuid::new_v4()))
    .bind(mode)
    .fetch_one(pool)
    .await
}

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    for table in ["call_feedback", "calls", "modes"] {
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
async fn feedback_endpoints_e2e_version_keying_and_stats() -> Result<(), Box<dyn std::error::Error>>
{
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, 'feedback-api-test')")
        .bind(tenant)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO modes (tenant_id, name, system_prompt, voice, rate, language_mix, policy, \
         context_card) VALUES ($1, 'normal', $2, 'hinglish-neutral', 1.0, 'hinglish', \
         '{\"detail_sharing\":\"availability_only\",\"transfer\":\"owner_approval\",\
         \"take_message\":true,\"schedule_callback\":true}'::jsonb, $3)",
    )
    .bind(tenant)
    .bind(PROMPT_A)
    .bind(CONTEXT_CARD)
    .execute(&pool)
    .await?;

    let call_a = insert_call(&pool, tenant, "normal").await?;
    let call_b = insert_call(&pool, tenant, "normal").await?;
    let call_legacy = insert_call(&pool, tenant, "legacy").await?;

    let master = MasterKey::from_base64(MASTER_B64)?;
    let state =
        Arc::new(AppState::new(pool.clone(), master, Config::new(ADMIN_PASSWORD, tenant)).await?);
    let app = router(state);

    let version_a = prompt_version(PROMPT_A, CONTEXT_CARD);
    let version_b = prompt_version(PROMPT_B, CONTEXT_CARD);
    let sentinel = prompt_version("", "");
    assert_ne!(version_a, version_b);

    let feedback_uri = format!("/calls/{call_a}/feedback");
    let up = json!({ "rating": "up" });

    // Auth required on both endpoints.
    let (status, _) = send(&app, Method::POST, &feedback_uri, None, Some(&up)).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(&app, Method::GET, "/feedback/stats", None, None).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Invalid rating → 400.
    let (status, body) = send(
        &app,
        Method::POST,
        &feedback_uri,
        Some(ADMIN_PASSWORD),
        Some(&json!({ "rating": "meh" })),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid rating");

    // Unknown call → 404.
    let unknown_uri = format!("/calls/{}/feedback", Uuid::new_v4());
    let (status, body) = send(
        &app,
        Method::POST,
        &unknown_uri,
        Some(ADMIN_PASSWORD),
        Some(&up),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "call not found");

    // Rate call A up → stored under prompt version A.
    let (status, body) = send(
        &app,
        Method::POST,
        &feedback_uri,
        Some(ADMIN_PASSWORD),
        Some(&up),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "call_id": call_a,
            "mode": "normal",
            "prompt_version": version_a,
            "rating": "up",
        })
    );

    // Compare-and-swap prompt: same mode, new prompt → new version key.
    sqlx::query("UPDATE modes SET system_prompt = $1 WHERE tenant_id = $2 AND name = 'normal'")
        .bind(PROMPT_B)
        .bind(tenant)
        .execute(&pool)
        .await?;
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/calls/{call_b}/feedback"),
        Some(ADMIN_PASSWORD),
        Some(&json!({ "rating": "down" })),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["prompt_version"], version_b);
    assert_eq!(body["rating"], "down");

    // Call whose mode has no config row → sentinel version key.
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/calls/{call_legacy}/feedback"),
        Some(ADMIN_PASSWORD),
        Some(&up),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "call_id": call_legacy,
            "mode": "legacy",
            "prompt_version": sentinel,
            "rating": "up",
        })
    );

    // Stats: three (mode, version) buckets + monthly rollup.
    let (status, body) = send(
        &app,
        Method::GET,
        "/feedback/stats",
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let modes = body["modes"].as_array().ok_or("modes array")?;
    assert_eq!(modes.len(), 3);
    let bucket = |mode: &str, version: &str| -> Option<Value> {
        modes
            .iter()
            .find(|m| m["mode"] == mode && m["prompt_version"] == version)
            .cloned()
    };
    assert_eq!(
        bucket("normal", &version_a),
        Some(json!({
            "mode": "normal", "prompt_version": version_a,
            "up": 1, "down": 0, "total": 1, "up_rate_bps": 10_000,
        }))
    );
    assert_eq!(
        bucket("normal", &version_b),
        Some(json!({
            "mode": "normal", "prompt_version": version_b,
            "up": 0, "down": 1, "total": 1, "up_rate_bps": 0,
        }))
    );
    assert_eq!(
        bucket("legacy", &sentinel),
        Some(json!({
            "mode": "legacy", "prompt_version": sentinel,
            "up": 1, "down": 0, "total": 1, "up_rate_bps": 10_000,
        }))
    );
    let current_month: String = sqlx::query_scalar(
        "SELECT to_char(date_trunc('month', now() AT TIME ZONE 'UTC'), 'YYYY-MM')",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        body["monthly"],
        json!([{
            "month": current_month, "up": 2, "down": 1, "total": 3,
        }])
    );

    // Re-rating call A after the prompt change refiles it under version B.
    let (status, body) = send(
        &app,
        Method::POST,
        &feedback_uri,
        Some(ADMIN_PASSWORD),
        Some(&json!({ "rating": "down" })),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["prompt_version"], version_b);
    assert_eq!(body["rating"], "down");
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM call_feedback WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_one(&pool)
        .await?;
    assert_eq!(rows, 3);
    let (_, body) = send(
        &app,
        Method::GET,
        "/feedback/stats",
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    let modes = body["modes"].as_array().ok_or("modes array")?;
    let version_b_bucket = modes
        .iter()
        .find(|m| m["mode"] == "normal" && m["prompt_version"] == version_b)
        .ok_or("version b bucket")?;
    assert_eq!(
        *version_b_bucket,
        json!({
            "mode": "normal", "prompt_version": version_b,
            "up": 0, "down": 2, "total": 2, "up_rate_bps": 0,
        })
    );

    cleanup(&pool, tenant).await?;
    Ok(())
}
