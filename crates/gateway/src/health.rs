//! Health endpoint for the gateway (T-006) including watchdog state (T-052).

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

use crate::watchdog::{self, Watchdog};

/// Health response body.
#[derive(Debug, Serialize)]
pub struct Health {
    /// Liveness status.
    pub status: &'static str,
    /// Crate version.
    pub version: &'static str,
    /// Latency watchdog state + `WatchdogEvent` log (T-052).
    pub watchdog: watchdog::Status,
}

/// Returns 200 with status, version and the shared watchdog status.
pub async fn health(State(watchdog): State<Watchdog>) -> Json<Health> {
    Json(Health {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        watchdog: watchdog.status(),
    })
}

/// Router exposing `/health` over the shared watchdog handle.
pub fn router(watchdog: Watchdog) -> Router {
    Router::new()
        .route("/health", get(health))
        .with_state(watchdog)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    async fn get_health(watchdog: Watchdog) -> Result<(StatusCode, String), String> {
        let request = Request::builder()
            .uri("/health")
            .body(Body::empty())
            .map_err(|e| e.to_string())?;
        let response = router(watchdog)
            .oneshot(request)
            .await
            .map_err(|e| e.to_string())?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .map_err(|e| e.to_string())?;
        Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
    }

    #[tokio::test]
    async fn health_returns_200_with_version() {
        let result = get_health(Watchdog::new(watchdog::DEFAULT_WINDOW)).await;
        assert!(result.is_ok());
        if let Ok((status, body)) = result {
            assert_eq!(status, StatusCode::OK);
            assert!(body.contains("\"status\":\"ok\""));
            assert!(body.contains(env!("CARGO_PKG_VERSION")));
            assert!(body.contains("\"watchdog\":{"), "body: {body}");
            assert!(body.contains("\"state\":\"normal\""), "body: {body}");
            assert!(body.contains("\"budget_ms\":3000"), "body: {body}");
        }
    }

    #[tokio::test]
    async fn health_shows_pass_through_state_and_event() {
        let watchdog = Watchdog::with_config(watchdog::Config {
            budget_ms: watchdog::BUDGET_MS,
            window: 1,
            sustain: Duration::ZERO,
        });
        let _ = watchdog.record_at(5100, Instant::now());
        let result = get_health(watchdog).await;
        assert!(result.is_ok());
        if let Ok((status, body)) = result {
            assert_eq!(status, StatusCode::OK);
            assert!(body.contains("\"state\":\"pass_through\""), "body: {body}");
            assert!(
                body.contains("\"kind\":\"pass_through_entered\""),
                "body: {body}"
            );
            assert!(body.contains("\"p95_ms\":5100"), "body: {body}");
        }
    }
}
