//! Single-user panel session cookies + login rate-limit (T-060; security-privacy §5).
//!
//! Login verifies `ADMIN_PASSWORD` (constant-time, fail-closed), issues an
//! opaque random session token in an `HttpOnly; Secure; SameSite=Strict`
//! cookie and stores token → expiry in memory. Repeated failed logins trip a
//! fixed-window limiter (`LOGIN_MAX_FAILURES` per `LOGIN_WINDOW`) returning
//! 429 + `Retry-After`; a successful login clears the failure window.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use axum::extract::State;
use axum::http::header::{HeaderMap, COOKIE, RETRY_AFTER, SET_COOKIE};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use tokio::time::Instant;
use uuid::Uuid;

use crate::auth::constant_time_eq;
use crate::AppState;

/// Session cookie name.
pub const SESSION_COOKIE: &str = "drusty_session";
/// Session lifetime (12 hours).
pub const SESSION_TTL: Duration = Duration::from_secs(12 * 60 * 60);
/// Failed logins allowed per window before rate limiting kicks in.
pub const LOGIN_MAX_FAILURES: usize = 5;
/// Failure counting window.
pub const LOGIN_WINDOW: Duration = Duration::from_secs(60);
/// Maximum password characters accepted at the boundary.
pub const MAX_PASSWORD_CHARS: usize = 1024;
/// Maximum concurrently stored sessions (oldest-ish creation evicts above cap).
const MAX_SESSIONS: usize = 32;

/// In-memory session table + login failure limiter.
#[derive(Debug, Default)]
pub struct PanelAuth {
    sessions: Mutex<HashMap<String, Instant>>,
    failures: Mutex<VecDeque<Instant>>,
}

impl PanelAuth {
    /// Creates an empty session store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Issues a new opaque session token (two UUIDv4 = 256 random bits).
    pub fn create(&self) -> String {
        let now = Instant::now();
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.retain(|_, expiry| *expiry > now);
            if sessions.len() >= MAX_SESSIONS {
                if let Some(oldest) = sessions
                    .iter()
                    .min_by_key(|(_, expiry)| **expiry)
                    .map(|(token, _)| token.clone())
                {
                    sessions.remove(&oldest);
                }
            }
            sessions.insert(token.clone(), now + SESSION_TTL);
        }
        token
    }

    /// True when `token` maps to a live, unexpired session.
    pub fn validate(&self, token: &str) -> bool {
        let now = Instant::now();
        let Ok(mut sessions) = self.sessions.lock() else {
            return false;
        };
        match sessions.get(token) {
            Some(expiry) if *expiry > now => true,
            Some(_) => {
                sessions.remove(token);
                false
            }
            None => false,
        }
    }

    /// Revokes a session token if present.
    pub fn revoke(&self, token: &str) {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.remove(token);
        }
    }

    /// Records one failed login attempt.
    pub fn record_failure(&self) {
        let now = Instant::now();
        if let Ok(mut failures) = self.failures.lock() {
            prune(&mut failures, now);
            failures.push_back(now);
        }
    }

    /// Clears the failure window (successful login).
    pub fn clear_failures(&self) {
        if let Ok(mut failures) = self.failures.lock() {
            failures.clear();
        }
    }

    /// Returns how long the caller must wait when rate limited.
    pub fn retry_after(&self) -> Option<Duration> {
        let now = Instant::now();
        let Ok(mut failures) = self.failures.lock() else {
            return None;
        };
        prune(&mut failures, now);
        if failures.len() < LOGIN_MAX_FAILURES {
            return None;
        }
        failures
            .front()
            .map(|first| LOGIN_WINDOW.saturating_sub(now.saturating_duration_since(*first)))
    }
}

fn prune(failures: &mut VecDeque<Instant>, now: Instant) {
    while let Some(front) = failures.front() {
        if now.saturating_duration_since(*front) >= LOGIN_WINDOW {
            failures.pop_front();
        } else {
            break;
        }
    }
}

/// Extracts the session token from the `Cookie` header, if present.
pub(crate) fn cookie_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let trimmed = part.trim();
        if let Some(value) = trimmed.strip_prefix(&format!("{SESSION_COOKIE}=")) {
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

/// True when the request carries a live session cookie.
pub(crate) fn session_authorized(state: &AppState, headers: &HeaderMap) -> bool {
    cookie_token(headers).is_some_and(|token| state.sessions().validate(&token))
}

fn session_cookie(token: &str) -> String {
    format!(
        "{SESSION_COOKIE}={token}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age={}",
        SESSION_TTL.as_secs()
    )
}

fn clear_cookie() -> String {
    format!("{SESSION_COOKIE}=; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=0")
}

/// Login request body.
#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    /// Single-user admin password.
    pub password: String,
}

/// `POST /auth/login` — verifies password, applies rate limit, sets session cookie.
pub async fn login(
    State(state): State<std::sync::Arc<AppState>>,
    Json(body): Json<LoginRequest>,
) -> Response {
    if let Some(wait) = state.sessions().retry_after() {
        let secs = wait.as_secs().max(1).to_string();
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(RETRY_AFTER, secs)],
            Json(json!({ "error": "too many attempts" })),
        )
            .into_response();
    }
    if body.password.is_empty() || body.password.chars().count() > MAX_PASSWORD_CHARS {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid password" })),
        )
            .into_response();
    }
    let expected = state.config.admin_password();
    if expected.is_empty() || !constant_time_eq(body.password.as_bytes(), expected.as_bytes()) {
        state.sessions().record_failure();
        tracing::warn!(event = "panel_login_failed", "panel login rejected");
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid credentials" })),
        )
            .into_response();
    }
    state.sessions().clear_failures();
    let token = state.sessions().create();
    tracing::info!(event = "panel_login", "panel session created");
    (
        StatusCode::OK,
        [(SET_COOKIE, session_cookie(&token))],
        Json(json!({ "ok": true })),
    )
        .into_response()
}

/// `POST /auth/logout` — revokes the session cookie when present and clears it.
pub async fn logout(State(state): State<std::sync::Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(token) = cookie_token(&headers) {
        state.sessions().revoke(&token);
    }
    (StatusCode::NO_CONTENT, [(SET_COOKIE, clear_cookie())]).into_response()
}

/// `GET /auth/session` — reports whether the request is authenticated
/// (session cookie or bearer password).
pub async fn status(State(state): State<std::sync::Arc<AppState>>, headers: HeaderMap) -> Response {
    let bearer = crate::auth::headers_authorized(&headers, state.config.admin_password());
    if bearer || session_authorized(&state, &headers) {
        (StatusCode::OK, Json(json!({ "authenticated": true }))).into_response()
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        )
            .into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_token_parses_and_ignores_other_cookies() {
        use axum::http::HeaderValue;
        let mut headers = HeaderMap::new();
        if let Ok(value) = HeaderValue::from_str("other=1; drusty_session=abc; x=y") {
            headers.insert(COOKIE, value);
        }
        assert_eq!(cookie_token(&headers), Some("abc".to_owned()));
        let mut empty = HeaderMap::new();
        if let Ok(value) = HeaderValue::from_str("other=1") {
            empty.insert(COOKIE, value);
        }
        assert_eq!(cookie_token(&empty), None);
        let mut blank = HeaderMap::new();
        if let Ok(value) = HeaderValue::from_str("drusty_session=") {
            blank.insert(COOKIE, value);
        }
        assert_eq!(cookie_token(&blank), None);
    }

    #[tokio::test(start_paused = true)]
    async fn limiter_locks_after_max_failures_and_recovers_after_window() {
        let store = PanelAuth::new();
        for _ in 0..LOGIN_MAX_FAILURES {
            assert!(store.retry_after().is_none());
            store.record_failure();
        }
        assert!(store.retry_after().is_some());
        tokio::time::advance(LOGIN_WINDOW + Duration::from_secs(1)).await;
        assert!(store.retry_after().is_none());
        store.record_failure();
        store.clear_failures();
        assert!(store.retry_after().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn sessions_expire_and_revoke() {
        let store = PanelAuth::new();
        let token = store.create();
        assert!(store.validate(&token));
        store.revoke(&token);
        assert!(!store.validate(&token));
        let token = store.create();
        tokio::time::advance(SESSION_TTL + Duration::from_secs(1)).await;
        assert!(!store.validate(&token));
    }
}
