//! E2E tests for T-063 backend support: `GET /modes` (all modes incl.
//! disabled, prompt version), `PUT /modes/{name}` (partial edit, validation,
//! disable) with registry hot-reload write-through — an edit is visible to
//! the next call's mode snapshot and the disabled mode leaves the snapshot.
//! Skips when `DATABASE_URL` is unset.

use std::sync::Arc;

use admin_api::{router, AppState, Config};
use axum::body::to_bytes;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use policy::{prompt_version, render_mode_prompt, AvailabilityConfig, ModeKind};
use router::vault::MasterKey;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const MASTER_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ADMIN_PASSWORD: &str = "test-admin-pass-987";
const INTERVIEW_PROMPT: &str = "You are drusty in Interview mode (fixture prompt).";
const INTERVIEW_CARD: &str = "Redacted resume card: {{resume_redacted}}.";
const NEW_PROMPT: &str = "You are drusty in Interview mode — EDITED prompt v2.";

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
        "DELETE FROM modes WHERE tenant_id = $1",
        "DELETE FROM tenants WHERE id = $1",
    ] {
        sqlx::query(statement).bind(tenant).execute(pool).await?;
    }
    Ok(())
}

async fn seed_mode(
    pool: &PgPool,
    tenant: Uuid,
    name: &str,
    prompt: &str,
    card: &str,
    detail_sharing: &str,
) -> Result<(), sqlx::Error> {
    let policy = json!({
        "detail_sharing": detail_sharing,
        "transfer": "owner_approval",
        "take_message": true,
        "schedule_callback": true,
        "caller_memory_depth": 2,
    });
    sqlx::query(
        "INSERT INTO modes (tenant_id, name, system_prompt, voice, rate, language_mix, \
         policy, context_card) VALUES ($1, $2, $3, 'english-formal', 1.0, 'english', \
         $4::jsonb, $5)",
    )
    .bind(tenant)
    .bind(name)
    .bind(prompt)
    .bind(policy.to_string())
    .bind(card)
    .execute(pool)
    .await?;
    Ok(())
}

#[tokio::test]
async fn modes_edit_hot_reloads_and_disable_removes_from_snapshot(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind("modes-api-test")
        .execute(&pool)
        .await?;
    seed_mode(
        &pool,
        tenant,
        "interview",
        INTERVIEW_PROMPT,
        INTERVIEW_CARD,
        "availability_only",
    )
    .await?;
    seed_mode(&pool, tenant, "spam", "Spam prompt.", "No context.", "none").await?;
    let master = MasterKey::from_base64(MASTER_B64)?;
    let config = Config::new(ADMIN_PASSWORD, tenant);
    let state = Arc::new(AppState::new(pool.clone(), master, config).await?);
    let app = router(state.clone());
    let bearer = Some(ADMIN_PASSWORD);

    // Auth is required on both endpoints.
    for (method, uri, body) in [
        (Method::GET, "/modes", None),
        (
            Method::PUT,
            "/modes/interview",
            Some(json!({ "enabled": false })),
        ),
    ] {
        let (status, _) = send(&app, method, uri, None, body).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri} without bearer");
    }

    // List: both rows in name order, prompt version matches the policy hash.
    let (status, bytes) = send(&app, Method::GET, "/modes", bearer, None).await?;
    assert_eq!(status, StatusCode::OK);
    let body = parse(&bytes)?;
    let modes = body["modes"].as_array().ok_or("modes array")?;
    assert_eq!(modes.len(), 2);
    assert_eq!(modes[0]["name"], "interview");
    assert_eq!(modes[0]["persona_name"], "drusty");
    assert_eq!(modes[0]["system_prompt"], INTERVIEW_PROMPT);
    assert_eq!(modes[0]["context_card"], INTERVIEW_CARD);
    assert_eq!(modes[0]["voice"], "english-formal");
    assert_eq!(modes[0]["rate"], 1.0);
    assert_eq!(modes[0]["language_mix"], "english");
    assert_eq!(modes[0]["policy"]["detail_sharing"], "availability_only");
    assert_eq!(modes[0]["policy"]["transfer"], "owner_approval");
    assert_eq!(modes[0]["policy"]["take_message"], true);
    assert_eq!(modes[0]["policy"]["caller_memory_depth"], 2);
    assert_eq!(modes[0]["enabled"], true);
    assert_eq!(
        modes[0]["prompt_version"],
        prompt_version(INTERVIEW_PROMPT, INTERVIEW_CARD)
    );
    assert!(modes[0]["updated_at"]
        .as_str()
        .is_some_and(|ts| ts.ends_with('Z') && ts.contains('T')));
    assert_eq!(modes[1]["name"], "spam");
    assert_eq!(modes[1]["policy"]["detail_sharing"], "none");

    let old_version = prompt_version(INTERVIEW_PROMPT, INTERVIEW_CARD);
    let new_version = prompt_version(NEW_PROMPT, INTERVIEW_CARD);
    assert_ne!(old_version, new_version);
    let mut rx = state.subscribe_modes();

    // Edit prompt: response carries the new version, registry hot-reloads and
    // the next call's rendered prompt contains the edit.
    let (status, bytes) = send(
        &app,
        Method::PUT,
        "/modes/interview",
        bearer,
        Some(json!({ "system_prompt": NEW_PROMPT })),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let updated = parse(&bytes)?;
    assert_eq!(updated["system_prompt"], NEW_PROMPT);
    assert_eq!(updated["prompt_version"], new_version);
    assert_eq!(updated["enabled"], true);
    rx.changed().await?;
    let snapshot = rx.borrow_and_update().clone();
    let interview = snapshot.get(ModeKind::Interview).ok_or("interview mode")?;
    assert_eq!(interview.system_prompt, NEW_PROMPT);
    let availability = AvailabilityConfig::from_json(&json!({ "state": "busy" }))?;
    let rendered = render_mode_prompt(interview, &availability)?;
    assert!(
        rendered.contains(NEW_PROMPT),
        "next call prompt missing edit"
    );
    assert!(!rendered.contains(INTERVIEW_PROMPT));

    // Voice/rate/mix/policy/persona/context edits persist and are validated.
    let (status, bytes) = send(
        &app,
        Method::PUT,
        "/modes/interview",
        bearer,
        Some(json!({
            "persona_name": "Ava",
            "voice": "english-warm",
            "rate": 1.25,
            "language_mix": "hindi",
            "context_card": "New card {{availability}}.",
            "policy": {
                "detail_sharing": "full",
                "transfer": "never",
                "take_message": false,
                "schedule_callback": true,
                "caller_memory_depth": 3
            }
        })),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let updated = parse(&bytes)?;
    assert_eq!(updated["persona_name"], "Ava");
    assert_eq!(updated["voice"], "english-warm");
    assert_eq!(updated["rate"], 1.25);
    assert_eq!(updated["language_mix"], "hindi");
    assert_eq!(updated["context_card"], "New card {{availability}}.");
    assert_eq!(updated["policy"]["detail_sharing"], "full");
    assert_eq!(updated["policy"]["transfer"], "never");
    assert_eq!(updated["policy"]["take_message"], false);
    assert_eq!(updated["policy"]["caller_memory_depth"], 3);
    assert_eq!(
        updated["prompt_version"],
        prompt_version(NEW_PROMPT, "New card {{availability}}.")
    );
    rx.changed().await?;
    let snapshot = rx.borrow_and_update().clone();
    assert_eq!(snapshot.len(), 2);
    let interview = snapshot.get(ModeKind::Interview).ok_or("interview mode")?;
    assert_eq!(interview.persona_name, "Ava");
    assert_eq!(interview.policy.caller_memory_depth, 3);

    // Validation matrix: every bad edit is 400 and leaves the registry alone.
    for (body, needle) in [
        (json!({ "system_prompt": "   " }), "empty"),
        (json!({ "voice": "" }), "empty"),
        (json!({ "persona_name": "" }), "empty"),
        (json!({ "context_card": " " }), "empty"),
        (json!({ "rate": 3.0 }), "rate"),
        (json!({ "language_mix": "klingon" }), "language mix"),
        (json!({ "policy": { "detail_sharing": "none" } }), "policy"),
        (
            json!({ "policy": {
                "detail_sharing": "none", "transfer": "never", "take_message": true,
                "schedule_callback": true, "caller_memory_depth": 9
            } }),
            "policy",
        ),
        (json!({}), "no fields"),
    ] {
        let (status, bytes) =
            send(&app, Method::PUT, "/modes/interview", bearer, Some(body)).await?;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        let body = parse(&bytes)?;
        let message = body["error"].as_str().unwrap_or_default();
        assert!(
            message.contains(needle),
            "message {message:?} lacks {needle:?}"
        );
    }
    assert!(
        !rx.has_changed()?,
        "failed validation reloaded the registry"
    );
    let (status, _) = send(
        &app,
        Method::PUT,
        "/modes/ghost",
        bearer,
        Some(json!({ "enabled": false })),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Disable: the mode leaves the registry snapshot (skipped by shuffle
    // candidates) but stays visible in GET /modes as disabled.
    let (status, bytes) = send(
        &app,
        Method::PUT,
        "/modes/spam",
        bearer,
        Some(json!({ "enabled": false })),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let updated = parse(&bytes)?;
    assert_eq!(updated["enabled"], false);
    rx.changed().await?;
    let snapshot = rx.borrow_and_update().clone();
    assert_eq!(snapshot.len(), 1);
    assert!(snapshot.get(ModeKind::Spam).is_none());
    assert!(snapshot.get(ModeKind::Interview).is_some());
    let (status, bytes) = send(&app, Method::GET, "/modes", bearer, None).await?;
    assert_eq!(status, StatusCode::OK);
    let body = parse(&bytes)?;
    let modes = body["modes"].as_array().ok_or("modes array")?;
    assert_eq!(modes.len(), 2);
    assert_eq!(modes[1]["name"], "spam");
    assert_eq!(modes[1]["enabled"], false);

    // Re-enable brings it back into the registry snapshot.
    let (status, _) = send(
        &app,
        Method::PUT,
        "/modes/spam",
        bearer,
        Some(json!({ "enabled": true })),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    rx.changed().await?;
    let snapshot = rx.borrow_and_update().clone();
    assert_eq!(snapshot.len(), 2);
    assert!(snapshot.get(ModeKind::Spam).is_some());

    cleanup(&pool, tenant).await?;
    Ok(())
}
