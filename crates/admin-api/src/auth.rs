//! Single-user bearer auth middleware (T-022).
//!
//! Every admin route requires `Authorization: Bearer <ADMIN_PASSWORD>`.
//! Comparison is constant-time over the byte contents and an empty configured
//! password rejects all requests (fail closed). T-060 adds session cookies on
//! top for the panel login flow.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::header::AUTHORIZATION;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;

use crate::AppState;

/// Middleware guarding every admin route; accepts either the bearer password
/// (API clients/tests) or a live panel session cookie (T-060). Rejects missing
/// or wrong credentials with `401 {"error":"unauthorized"}`.
pub(crate) async fn require_auth(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    let expected = state.config.admin_password();
    let bearer = headers_authorized(request.headers(), expected);
    let cookie = crate::panel_auth::session_authorized(&state, request.headers());
    if !bearer && !cookie {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "unauthorized" })),
        )
            .into_response();
    }
    next.run(request).await
}

/// Checks the `Authorization: Bearer` header against the configured password
/// (constant-time, fail-closed). Used by optional-auth owner export.
pub(crate) fn headers_authorized(headers: &HeaderMap, expected: &str) -> bool {
    let provided = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    authorized(expected, provided)
}

/// Checks a presented bearer token against the configured password; an empty
/// configured password always rejects (fail closed).
pub(crate) fn authorized(expected: &str, provided: Option<&str>) -> bool {
    !expected.is_empty()
        && provided.is_some_and(|token| constant_time_eq(token.as_bytes(), expected.as_bytes()))
}

/// Constant-time byte comparison (length mismatch returns early).
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_compare_matches_only_exact_bytes() {
        assert!(constant_time_eq(b"secret-pass", b"secret-pass"));
        assert!(!constant_time_eq(b"secret-pass", b"secret-past"));
        assert!(!constant_time_eq(b"secret-pass", b"secret"));
        assert!(authorized("secret-pass", Some("secret-pass")));
        assert!(!authorized("secret-pass", Some("secret-past")));
        assert!(!authorized("secret-pass", None));
        assert!(!authorized("", Some("")));
    }
}
