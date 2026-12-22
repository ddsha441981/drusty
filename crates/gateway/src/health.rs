//! Health endpoint for the gateway stub (T-006).

use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

/// Health response body.
#[derive(Debug, Serialize)]
pub struct Health {
    /// Liveness status.
    pub status: &'static str,
    /// Crate version.
    pub version: &'static str,
}

/// Returns 200 with status and version.
pub async fn health() -> Json<Health> {
    Json(Health {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
    })
}

/// Router exposing `/health`.
pub fn router() -> Router {
    Router::new().route("/health", get(health))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    async fn get_health() -> Result<(StatusCode, String), String> {
        let request = Request::builder()
            .uri("/health")
            .body(Body::empty())
            .map_err(|e| e.to_string())?;
        let response = router().oneshot(request).await.map_err(|e| e.to_string())?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .map_err(|e| e.to_string())?;
        Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
    }

    #[tokio::test]
    async fn health_returns_200_with_version() {
        let result = get_health().await;
        assert!(result.is_ok());
        if let Ok((status, body)) = result {
            assert_eq!(status, StatusCode::OK);
            assert!(body.contains("\"status\":\"ok\""));
            assert!(body.contains(env!("CARGO_PKG_VERSION")));
        }
    }
}
