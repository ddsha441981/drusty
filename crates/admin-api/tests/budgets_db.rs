//! E2E tests for T-065 backend: `GET /budgets` (config + spend vs caps from
//! usage_log) and `PUT /budgets` (validation, persistence, hot-reload of the
//! shared BudgetStore that T-077 enforcement will consume). Skips when
//! `DATABASE_URL` is unset.

use std::sync::Arc;

use admin_api::{router, AppState, Config};
use axum::body::to_bytes;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use ports::pii_vault::TenantId;
use router::budget::{self, BreachAction, Caps};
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

fn approx(value: &Value, expected: f64) -> bool {
    value
        .as_f64()
        .map(|actual| (actual - expected).abs() < 1e-9)
        .unwrap_or(false)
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

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    for statement in [
        "DELETE FROM budget_config WHERE tenant_id = $1",
        "DELETE FROM usage_log WHERE tenant_id = $1",
        "DELETE FROM tenants WHERE id = $1",
    ] {
        sqlx::query(statement).bind(tenant).execute(pool).await?;
    }
    Ok(())
}

async fn insert_usage(
    pool: &PgPool,
    tenant: Uuid,
    task: &str,
    cost: &str,
    previous_month: bool,
) -> Result<(), sqlx::Error> {
    let ts_sql = if previous_month {
        "date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' - interval '1 hour'"
    } else {
        "now()"
    };
    let statement = format!(
        "INSERT INTO usage_log (tenant_id, task, model, in_tok, out_tok, cost_est, ts) \
         VALUES ($1, $2, 'qwen/qwen3.7-flash', 100, 50, $3::numeric, {ts_sql})"
    );
    sqlx::query(&statement)
        .bind(tenant)
        .bind(task)
        .bind(cost)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
async fn budgets_get_auth_defaults_and_spend_snapshot() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = seed_tenant(&pool, "budgets-get-test").await?;
    let master = MasterKey::from_base64(MASTER_B64)?;
    let state =
        Arc::new(AppState::new(pool.clone(), master, Config::new(ADMIN_PASSWORD, tenant)).await?);
    let app = router(state);
    let bearer = Some(ADMIN_PASSWORD);

    for (method, body) in [
        (Method::GET, None),
        (
            Method::PUT,
            Some(json!({ "alert_threshold": 0.8, "breach_action": "degrade_ladder" })),
        ),
    ] {
        let label = method.clone();
        let (status, _) = send(&app, method, "/budgets", None, body).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{label} without bearer");
    }

    // Defaults: no row yet -> 80% threshold, degrade ladder, no caps, zero spend.
    let (status, bytes) = send(&app, Method::GET, "/budgets", bearer, None).await?;
    assert_eq!(status, StatusCode::OK);
    let body = parse(&bytes)?;
    assert!(approx(&body["config"]["alert_threshold"], 0.8));
    assert_eq!(body["config"]["breach_action"], "degrade_ladder");
    assert!(body["config"]["tenant_caps"]["daily_usd"].is_null());
    assert!(body["config"]["tenant_caps"]["monthly_usd"].is_null());
    assert_eq!(body["config"]["task_caps"], json!({}));
    assert_eq!(
        body["tasks"],
        json!(["brain", "classify", "summary", "embed"])
    );
    assert!(approx(&body["spend"]["daily_spent_usd"], 0.0));
    assert!(approx(&body["spend"]["monthly_spent_usd"], 0.0));
    assert_eq!(body["spend"]["tasks"], json!([]));
    assert!(body["spend"]["day"]
        .as_str()
        .map(|s| s.len() == 10)
        .unwrap_or(false));
    assert!(body["spend"]["month"]
        .as_str()
        .map(|s| s.len() == 7)
        .unwrap_or(false));

    // Current-day rows count toward daily + monthly; last-month rows monthly only
    // (they are before this month's start, so they fall outside both windows).
    insert_usage(&pool, tenant, "brain", "1.5", false).await?;
    insert_usage(&pool, tenant, "summary", "0.25", false).await?;
    insert_usage(&pool, tenant, "brain", "10", true).await?;

    let (status, bytes) = send(&app, Method::GET, "/budgets", bearer, None).await?;
    assert_eq!(status, StatusCode::OK);
    let body = parse(&bytes)?;
    assert!(approx(&body["spend"]["daily_spent_usd"], 1.75));
    assert!(approx(&body["spend"]["monthly_spent_usd"], 1.75));
    let tasks = body["spend"]["tasks"].as_array().map(Vec::len).unwrap_or(0);
    assert_eq!(tasks, 2);
    assert_eq!(body["spend"]["tasks"][0]["task"], "brain");
    assert!(approx(&body["spend"]["tasks"][0]["daily_spent_usd"], 1.5));
    assert!(approx(&body["spend"]["tasks"][0]["monthly_spent_usd"], 1.5));
    assert_eq!(body["spend"]["tasks"][1]["task"], "summary");
    assert!(approx(&body["spend"]["tasks"][1]["daily_spent_usd"], 0.25));
    assert!(approx(
        &body["spend"]["tasks"][1]["monthly_spent_usd"],
        0.25
    ));

    cleanup(&pool, tenant).await?;
    Ok(())
}

#[tokio::test]
async fn budgets_put_validates_hot_reloads_and_persists() -> Result<(), Box<dyn std::error::Error>>
{
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = seed_tenant(&pool, "budgets-put-test").await?;
    let state = Arc::new(
        AppState::new(
            pool.clone(),
            MasterKey::from_base64(MASTER_B64)?,
            Config::new(ADMIN_PASSWORD, tenant),
        )
        .await?,
    );
    let app = router(state.clone());
    let bearer = Some(ADMIN_PASSWORD);
    let mut rx = state.subscribe_budget();

    // Validation matrix: every invalid config is a 400 and changes nothing.
    let invalid = [
        (
            json!({ "alert_threshold": 0.0, "breach_action": "degrade_ladder" }),
            "alert threshold must be between 0 and 1 (exclusive)",
        ),
        (
            json!({ "alert_threshold": 1.0, "breach_action": "degrade_ladder" }),
            "alert threshold must be between 0 and 1 (exclusive)",
        ),
        (
            json!({ "alert_threshold": -0.3, "breach_action": "degrade_ladder" }),
            "alert threshold must be between 0 and 1 (exclusive)",
        ),
        (
            json!({ "alert_threshold": 0.8, "breach_action": "nuke" }),
            "breach action must be degrade_ladder, message_only or alert_only",
        ),
        (
            json!({
                "alert_threshold": 0.8,
                "breach_action": "degrade_ladder",
                "tenant_caps": { "daily_usd": 0.0 }
            }),
            "cap for tenant must be a positive amount",
        ),
        (
            json!({
                "alert_threshold": 0.8,
                "breach_action": "degrade_ladder",
                "tenant_caps": { "monthly_usd": -5.0 }
            }),
            "cap for tenant must be a positive amount",
        ),
        (
            json!({
                "alert_threshold": 0.8,
                "breach_action": "degrade_ladder",
                "task_caps": { "brain": { "daily_usd": 0.0 } }
            }),
            "cap for brain must be a positive amount",
        ),
        (
            json!({
                "alert_threshold": 0.8,
                "breach_action": "degrade_ladder",
                "task_caps": { "brain": { "monthly_usd": -1.0 } }
            }),
            "cap for brain must be a positive amount",
        ),
        (
            json!({
                "alert_threshold": 0.8,
                "breach_action": "degrade_ladder",
                "task_caps": { "voice": { "daily_usd": 1.0 } }
            }),
            "unknown cap task: voice",
        ),
    ];
    for (payload, expected) in invalid {
        let (status, bytes) = send(&app, Method::PUT, "/budgets", bearer, Some(payload)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{expected}");
        assert_eq!(parse(&bytes)?["error"], expected);
        assert!(!rx.has_changed()?, "invalid PUT must not reload the store");
    }
    let (status, bytes) = send(&app, Method::PUT, "/budgets", bearer, Some(json!({}))).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(parse(&bytes)?["error"], "invalid request body");
    let stored =
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM budget_config WHERE tenant_id = $1")
            .bind(tenant)
            .fetch_one(&pool)
            .await?;
    assert_eq!(stored, 0, "rejected PUTs must not persist a row");

    // Valid PUT: persists, reloads the hot store and returns the new view.
    let valid = json!({
        "alert_threshold": 0.75,
        "breach_action": "message_only",
        "tenant_caps": { "daily_usd": 5.0, "monthly_usd": 40.0 },
        "task_caps": {
            "brain": { "daily_usd": 2.0 },
            "summary": { "monthly_usd": 10.0 }
        }
    });
    let (status, bytes) = send(&app, Method::PUT, "/budgets", bearer, Some(valid)).await?;
    assert_eq!(status, StatusCode::OK);
    let body = parse(&bytes)?;
    assert!(approx(&body["config"]["alert_threshold"], 0.75));
    assert_eq!(body["config"]["breach_action"], "message_only");
    assert!(approx(&body["config"]["tenant_caps"]["daily_usd"], 5.0));
    assert!(approx(&body["config"]["tenant_caps"]["monthly_usd"], 40.0));
    assert!(approx(
        &body["config"]["task_caps"]["brain"]["daily_usd"],
        2.0
    ));
    assert!(body["config"]["task_caps"]["brain"]["monthly_usd"].is_null());
    assert!(approx(
        &body["config"]["task_caps"]["summary"]["monthly_usd"],
        10.0
    ));
    assert!(body["config"]["task_caps"]["summary"]["daily_usd"].is_null());

    assert!(rx.has_changed()?, "valid PUT must reload the store");
    let snapshot = rx.borrow_and_update().clone();
    assert_eq!(snapshot.breach_action, BreachAction::MessageOnly);
    assert!((snapshot.alert_threshold - 0.75).abs() < 1e-9);
    assert_eq!(
        snapshot.tenant_caps,
        Caps {
            daily_usd: Some(5.0),
            monthly_usd: Some(40.0),
        }
    );
    assert_eq!(
        snapshot.task_caps.get("brain"),
        Some(&Caps {
            daily_usd: Some(2.0),
            monthly_usd: None,
        })
    );
    assert_eq!(
        snapshot.task_caps.get("summary"),
        Some(&Caps {
            daily_usd: None,
            monthly_usd: Some(10.0),
        })
    );

    // Persisted to budget_config and reloaded identically by a fresh AppState.
    let loaded = budget::load(&pool, TenantId::new(tenant)).await?;
    assert_eq!(loaded, *snapshot);
    let fresh_state = Arc::new(
        AppState::new(
            pool.clone(),
            MasterKey::from_base64(MASTER_B64)?,
            Config::new(ADMIN_PASSWORD, tenant),
        )
        .await?,
    );
    assert_eq!(*fresh_state.current_budget(), *snapshot);
    let fresh_app = router(fresh_state);
    let (status, bytes) = send(&fresh_app, Method::GET, "/budgets", bearer, None).await?;
    assert_eq!(status, StatusCode::OK);
    let body = parse(&bytes)?;
    assert_eq!(body["config"]["breach_action"], "message_only");
    assert!(approx(&body["config"]["tenant_caps"]["daily_usd"], 5.0));

    // Clearing caps with nulls works and hot-reloads again.
    let cleared = json!({
        "alert_threshold": 0.8,
        "breach_action": "alert_only",
        "tenant_caps": { "daily_usd": null, "monthly_usd": null }
    });
    let (status, bytes) = send(&app, Method::PUT, "/budgets", bearer, Some(cleared)).await?;
    assert_eq!(status, StatusCode::OK);
    let body = parse(&bytes)?;
    assert_eq!(body["config"]["breach_action"], "alert_only");
    assert!(body["config"]["tenant_caps"]["daily_usd"].is_null());
    assert_eq!(body["config"]["task_caps"], json!({}));
    assert!(rx.has_changed()?);
    let snapshot = rx.borrow_and_update().clone();
    assert_eq!(snapshot.breach_action, BreachAction::AlertOnly);
    assert!(snapshot.tenant_caps.is_empty());
    assert!(snapshot.task_caps.is_empty());

    cleanup(&pool, tenant).await?;
    Ok(())
}

#[tokio::test]
async fn budgets_spend_view_includes_voice_room_without_changing_caps(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = seed_tenant(&pool, "budgets-voice-room-test").await?;
    let master = MasterKey::from_base64(MASTER_B64)?;
    let state =
        Arc::new(AppState::new(pool.clone(), master, Config::new(ADMIN_PASSWORD, tenant)).await?);
    let app = router(state);
    let bearer = Some(ADMIN_PASSWORD);

    insert_usage(&pool, tenant, "brain", "1.5", false).await?;
    insert_usage(&pool, tenant, "voice_room", "0.04", false).await?;

    let (status, bytes) = send(&app, Method::GET, "/budgets", bearer, None).await?;
    assert_eq!(status, StatusCode::OK);
    let body = parse(&bytes)?;
    // Per-task cap slugs stay brain/classify/summary/embed — existing caps
    // validation and panel form are unchanged.
    assert_eq!(
        body["tasks"],
        json!(["brain", "classify", "summary", "embed"])
    );
    // Dynamic spend breakdown includes voice_room rows (T-090).
    let tasks = body["spend"]["tasks"]
        .as_array()
        .ok_or("spend tasks array")?;
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0]["task"], "brain");
    assert_eq!(tasks[1]["task"], "voice_room");
    assert!(approx(&tasks[1]["daily_spent_usd"], 0.04));
    assert!(approx(&tasks[1]["monthly_spent_usd"], 0.04));
    assert!(approx(&body["spend"]["monthly_spent_usd"], 1.54));

    cleanup(&pool, tenant).await?;
    Ok(())
}
