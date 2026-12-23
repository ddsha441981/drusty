//! E2E HTTP tests for T-060 single-user panel auth: login/logout/session
//! cookies with hardening flags, bearer compatibility, failed-login rate limit
//! (429 + Retry-After), and static SPA serving with deep-link fallback. Skips
//! without `DATABASE_URL`.

use std::sync::Arc;

use admin_api::panel_auth::{LOGIN_MAX_FAILURES, SESSION_COOKIE};
use admin_api::{router, AppState, Config};
use axum::body::to_bytes;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use router::vault::MasterKey;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const MASTER_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ADMIN_PASSWORD: &str = "test-admin-pass-987";

struct Reply {
    status: StatusCode,
    cookie: Option<String>,
    retry_after: Option<String>,
    body: Vec<u8>,
}

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    bearer: Option<&str>,
    json_body: Option<Value>,
) -> Result<Reply, Box<dyn std::error::Error>> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(value) = cookie {
        builder = builder.header(header::COOKIE, value);
    }
    let body = match json_body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            axum::body::Body::from(serde_json::to_vec(&value)?)
        }
        None => axum::body::Body::empty(),
    };
    let response = match app.clone().oneshot(builder.body(body)?).await {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let status = response.status();
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    Ok(Reply {
        status,
        cookie,
        retry_after,
        body: bytes.to_vec(),
    })
}

fn cookie_pair(set_cookie: &str) -> String {
    set_cookie
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned()
}

async fn build_app(
    pool: PgPool,
    tenant: Uuid,
    panel_dir: &std::path::Path,
) -> Result<Arc<AppState>, Box<dyn std::error::Error>> {
    let master = MasterKey::from_base64(MASTER_B64)?;
    let config = Config::new(ADMIN_PASSWORD, tenant).with_panel_dir(panel_dir);
    Ok(Arc::new(AppState::new(pool, master, config).await?))
}

async fn new_pool_tenant() -> Result<(PgPool, Uuid), Box<dyn std::error::Error>> {
    let database_url = std::env::var("DATABASE_URL")?;
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind("panel-auth-test")
        .execute(&pool)
        .await?;
    Ok((pool, tenant))
}

fn temp_panel_dir() -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("drusty-panel-{}", Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("assets"))?;
    std::fs::write(
        dir.join("index.html"),
        "<!doctype html><html lang=\"en\"><head><title>drusty panel</title></head><body><div id=\"root\">shell-index</div></body></html>",
    )?;
    std::fs::write(dir.join("assets/app.js"), "console.log('panel');")?;
    Ok(dir)
}

#[tokio::test]
async fn login_cookie_session_logout_and_bearer_compat() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(_) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let (pool, tenant) = new_pool_tenant().await?;
    let panel_dir = temp_panel_dir()?;
    let state = build_app(pool.clone(), tenant, &panel_dir).await?;
    let app = router(state);

    // Unauthenticated: session probe + protected route reject.
    let reply = send(&app, Method::GET, "/auth/session", None, None, None).await?;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    let reply = send(&app, Method::GET, "/providers", None, None, None).await?;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);

    // Bad password → 401, no cookie.
    let reply = send(
        &app,
        Method::POST,
        "/auth/login",
        None,
        None,
        Some(json!({ "password": "wrong-password" })),
    )
    .await?;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert!(reply.cookie.is_none());

    // Empty password → 400.
    let reply = send(
        &app,
        Method::POST,
        "/auth/login",
        None,
        None,
        Some(json!({ "password": "" })),
    )
    .await?;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);

    // Correct password → 200 + hardened cookie.
    let reply = send(
        &app,
        Method::POST,
        "/auth/login",
        None,
        None,
        Some(json!({ "password": ADMIN_PASSWORD })),
    )
    .await?;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body)?,
        json!({ "ok": true })
    );
    let set_cookie = reply.cookie.ok_or("missing set-cookie")?;
    assert!(set_cookie.starts_with(&format!("{SESSION_COOKIE}=")));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("Secure"));
    assert!(set_cookie.contains("SameSite=Strict"));
    assert!(set_cookie.contains("Path=/"));
    let cookie = cookie_pair(&set_cookie);

    // Cookie opens session probe + protected route.
    let reply = send(
        &app,
        Method::GET,
        "/auth/session",
        Some(&cookie),
        None,
        None,
    )
    .await?;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body)?,
        json!({ "authenticated": true })
    );
    let reply = send(&app, Method::GET, "/providers", Some(&cookie), None, None).await?;
    assert_eq!(reply.status, StatusCode::OK);

    // Bearer password still works for API clients.
    let reply = send(
        &app,
        Method::GET,
        "/auth/session",
        None,
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(reply.status, StatusCode::OK);
    let reply = send(
        &app,
        Method::GET,
        "/providers",
        None,
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(reply.status, StatusCode::OK);
    let reply = send(&app, Method::GET, "/providers", None, Some("nope"), None).await?;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);

    // Logout revokes the token and clears the cookie.
    let reply = send(
        &app,
        Method::POST,
        "/auth/logout",
        Some(&cookie),
        None,
        None,
    )
    .await?;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    let cleared = reply.cookie.ok_or("missing clear-cookie")?;
    assert!(cleared.contains("Max-Age=0"));
    let reply = send(
        &app,
        Method::GET,
        "/auth/session",
        Some(&cookie),
        None,
        None,
    )
    .await?;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    let reply = send(&app, Method::GET, "/providers", Some(&cookie), None, None).await?;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);

    let _ = std::fs::remove_dir_all(&panel_dir);
    let _ = sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(&pool)
        .await;
    Ok(())
}

#[tokio::test]
async fn failed_logins_rate_limited_with_retry_after() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(_) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let (pool, tenant) = new_pool_tenant().await?;
    let panel_dir = temp_panel_dir()?;
    let state = build_app(pool.clone(), tenant, &panel_dir).await?;
    let app = router(state);

    for attempt in 0..LOGIN_MAX_FAILURES {
        let reply = send(
            &app,
            Method::POST,
            "/auth/login",
            None,
            None,
            Some(json!({ "password": format!("bad-{attempt}") })),
        )
        .await?;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }

    // Next attempt is blocked even with the right password.
    for password in ["bad-again", ADMIN_PASSWORD] {
        let reply = send(
            &app,
            Method::POST,
            "/auth/login",
            None,
            None,
            Some(json!({ "password": password })),
        )
        .await?;
        assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
        assert!(reply.cookie.is_none());
        let retry_after = reply.retry_after.ok_or("missing retry-after")?;
        let secs: u64 = retry_after.parse()?;
        assert!((1..=60).contains(&secs));
        assert_eq!(
            serde_json::from_slice::<Value>(&reply.body)?,
            json!({ "error": "too many attempts" })
        );
    }

    let _ = std::fs::remove_dir_all(&panel_dir);
    let _ = sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(&pool)
        .await;
    Ok(())
}

#[tokio::test]
async fn static_panel_serves_index_assets_and_deep_links() -> Result<(), Box<dyn std::error::Error>>
{
    let Ok(_) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let (pool, tenant) = new_pool_tenant().await?;
    let panel_dir = temp_panel_dir()?;
    let state = build_app(pool.clone(), tenant, &panel_dir).await?;
    let app = router(state);

    let reply = send(&app, Method::GET, "/", None, None, None).await?;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&reply.body).contains("shell-index"));

    let reply = send(&app, Method::GET, "/assets/app.js", None, None, None).await?;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&reply.body).contains("panel"));

    // Deep client-side route falls back to index.html for SPA routing.
    // (/calls/{id} is now an API route, so pick a path no route pattern matches.)
    let reply = send(&app, Method::GET, "/settings/deep-link", None, None, None).await?;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&reply.body).contains("shell-index"));

    let _ = std::fs::remove_dir_all(&panel_dir);
    let _ = sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(&pool)
        .await;
    Ok(())
}
