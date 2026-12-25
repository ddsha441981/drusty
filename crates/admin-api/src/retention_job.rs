//! Nightly retention + orphan cleanup job (T-059; ADR-009;
//! security-privacy §4) and the Health API surface for its last run.
//!
//! `run_once` enforces the retention window through `memory::enforce`
//! (calls, transcripts and caller_history older than `RETENTION_DAYS`
//! (default 30) plus blank-alias history orphans and delivered outbox rows)
//! and records counts in `retention_runs`. `run_scheduler` fires nightly at
//! [`DEFAULT_RETENTION_HOUR`] tenant-local time, reusing the tz math from
//! `policy::digests` and the `tenants.tz` lookup from `digests`. `health`
//! (`GET /health`, authenticated) exposes status + last-run timestamp/counts.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use jiff::Timestamp;
use ports::pii_vault::TenantId;
use serde_json::{json, Value};
use sqlx::PgPool;

use crate::AppState;

/// Local hour at which the nightly retention job runs (03:00 tenant-local).
pub const DEFAULT_RETENTION_HOUR: u8 = 3;

/// Typed retention job errors; counts only, never row content.
#[derive(Debug, thiserror::Error)]
pub enum CleanupError {
    /// Retention/cleanup SQL failed.
    #[error("retention memory error")]
    Memory(#[from] memory::Error),
    /// Health query failed.
    #[error("retention database error")]
    Db(#[from] sqlx::Error),
    /// Tenant-local schedule computation failed.
    #[error("retention schedule error")]
    Schedule(#[from] policy::ScheduleError),
}

/// Retention configuration (`RETENTION_DAYS`, default 30).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupConfig {
    days: u32,
}

impl CleanupConfig {
    /// Builds a config with an explicit retention window in days.
    pub fn new(days: u32) -> Self {
        Self { days }
    }

    /// Reads `RETENTION_DAYS` from the environment; missing or invalid values
    /// fall back to [`memory::DEFAULT_RETENTION_DAYS`].
    pub fn from_env() -> Self {
        let days = match std::env::var("RETENTION_DAYS") {
            Ok(raw) => match raw.trim().parse::<u32>() {
                Ok(days) if days >= 1 => days,
                _ => {
                    tracing::warn!(
                        event = "retention_config_invalid",
                        "RETENTION_DAYS invalid; using default 30"
                    );
                    memory::DEFAULT_RETENTION_DAYS
                }
            },
            Err(_) => memory::DEFAULT_RETENTION_DAYS,
        };
        Self { days }
    }

    /// Retention window in days.
    pub fn days(&self) -> u32 {
        self.days
    }
}

/// Runs retention + orphan cleanup once at reference time `now`, logs
/// `retention_run` with the counts and returns the report.
pub async fn run_once(
    pool: &PgPool,
    tenant: TenantId,
    config: &CleanupConfig,
    now: Timestamp,
) -> Result<memory::CleanupReport, CleanupError> {
    let report = memory::enforce(pool, tenant, config.days(), now).await?;
    tracing::info!(
        days = config.days(),
        calls_deleted = report.calls_deleted,
        transcripts_deleted = report.transcripts_deleted,
        history_deleted = report.history_deleted,
        outbox_deleted = report.outbox_deleted,
        event = "retention_run",
        "retention cleanup run"
    );
    Ok(report)
}

/// `GET /health` (authenticated) — service status plus the last retention
/// run timestamp and deletion counts (`retention: null` before the first run).
pub(crate) async fn health(State(state): State<Arc<AppState>>) -> Response {
    let tenant = TenantId::new(state.tenant_id());
    match memory::latest_run(state.pool(), tenant).await {
        Ok(report) => {
            let retention = match report {
                Some(report) => json!({
                    "last_run_at": report.run_at.to_string(),
                    "calls_deleted": report.calls_deleted,
                    "transcripts_deleted": report.transcripts_deleted,
                    "history_deleted": report.history_deleted,
                    "outbox_deleted": report.outbox_deleted,
                }),
                None => Value::Null,
            };
            let watchdog = fetch_watchdog(state.http(), state.gateway_health_url()).await;
            Json(json!({
                "status": "ok",
                "retention": retention,
                "watchdog": watchdog,
            }))
            .into_response()
        }
        Err(err) => {
            tracing::error!(%err, event = "health_failed", "health retention lookup failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "internal error" })),
            )
                .into_response()
        }
    }
}

/// Polls the gateway `/health` endpoint for its `watchdog` snapshot (T-052).
/// Unset URL, transport errors, non-success responses and malformed bodies
/// all yield `null` so the admin health response never fails on a dead
/// gateway (fail-safe).
async fn fetch_watchdog(client: &reqwest::Client, url: Option<&str>) -> Value {
    let Some(url) = url else {
        return Value::Null;
    };
    match client.get(url).send().await {
        Ok(response) if response.status().is_success() => match response.json::<Value>().await {
            Ok(body) => body.get("watchdog").cloned().unwrap_or(Value::Null),
            Err(err) => {
                tracing::warn!(
                    %err,
                    event = "health_watchdog_unreadable",
                    "gateway health response unreadable"
                );
                Value::Null
            }
        },
        Ok(response) => {
            tracing::warn!(
                status = response.status().as_u16(),
                event = "health_watchdog_unavailable",
                "gateway health returned non-success"
            );
            Value::Null
        }
        Err(err) => {
            tracing::warn!(
                %err,
                event = "health_watchdog_unavailable",
                "gateway health unreachable"
            );
            Value::Null
        }
    }
}

/// Nightly scheduler: computes the next tenant-local
/// [`DEFAULT_RETENTION_HOUR`]:00 fire instant, sleeps until then and runs
/// the cleanup. The tenant timezone is re-read each cycle; failures are
/// logged (`retention_failed`) and the loop continues the next night.
pub async fn run_scheduler(state: Arc<AppState>, config: CleanupConfig) {
    loop {
        let tz = match crate::digests::tenant_timezone(state.pool(), state.tenant_id()).await {
            Ok(tz) => tz,
            Err(err) => {
                tracing::warn!(
                    %err,
                    event = "retention_tz_failed",
                    "tenant timezone lookup failed; using default"
                );
                policy::DEFAULT_DIGEST_TZ.to_owned()
            }
        };
        let now = Timestamp::now();
        let next = match policy::next_digest_at(now, &tz, DEFAULT_RETENTION_HOUR) {
            Ok(next) => next,
            Err(err) => {
                tracing::warn!(
                    %err,
                    tz = %tz,
                    event = "retention_schedule_invalid",
                    "retention schedule invalid; retrying in 60s"
                );
                tokio::time::sleep(Duration::from_secs(60)).await;
                continue;
            }
        };
        let wait_ms = next
            .as_millisecond()
            .saturating_sub(now.as_millisecond())
            .max(0);
        let wait = Duration::from_millis(u64::try_from(wait_ms).unwrap_or(0));
        tracing::info!(
            next = %next,
            tz = %tz,
            days = config.days(),
            event = "retention_scheduled",
            "nightly retention scheduled"
        );
        tokio::time::sleep(wait).await;
        let tenant = TenantId::new(state.tenant_id());
        if let Err(err) = run_once(state.pool(), tenant, &config, Timestamp::now()).await {
            tracing::warn!(%err, event = "retention_failed", "retention run failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    fn spawn_health_stub(status: &'static str, body: &'static str) -> Option<String> {
        let listener = TcpListener::bind("127.0.0.1:0").ok()?;
        let addr = listener.local_addr().ok()?;
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                // Drain the request headers before replying: closing a socket
                // with unread bytes makes Linux send RST and the client can
                // lose the response (flaky under parallel test load).
                let mut request = Vec::new();
                let mut buf = [0_u8; 512];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        Some(format!("http://{addr}/health"))
    }

    #[tokio::test]
    async fn fetch_watchdog_forwards_gateway_state_and_events() {
        let body = r#"{"status":"ok","version":"0.1.0","watchdog":{"state":"pass_through","p95_ms":3500,"samples":100,"budget_ms":3000,"window":100,"sustain_ms":120000,"events":[{"kind":"pass_through_entered","p95_ms":3500,"budget_ms":3000,"at_ms":130000}]}}"#;
        let Some(url) = spawn_health_stub("200 OK", body) else {
            return;
        };
        let client = reqwest::Client::new();
        let watchdog = fetch_watchdog(&client, Some(&url)).await;
        assert_eq!(watchdog["state"], "pass_through");
        assert_eq!(watchdog["p95_ms"], 3500);
        assert_eq!(watchdog["events"][0]["kind"], "pass_through_entered");
        assert_eq!(watchdog["events"][0]["at_ms"], 130000);
    }

    #[tokio::test]
    async fn fetch_watchdog_is_null_when_unset_unhealthy_or_malformed() {
        let client = reqwest::Client::new();
        assert!(fetch_watchdog(&client, None).await.is_null());

        if let Some(url) = spawn_health_stub("500 Internal Server Error", "{}") {
            assert!(fetch_watchdog(&client, Some(&url)).await.is_null());
        }
        if let Some(url) = spawn_health_stub("200 OK", "not json") {
            assert!(fetch_watchdog(&client, Some(&url)).await.is_null());
        }
        if let Some(url) = spawn_health_stub("200 OK", r#"{"status":"ok"}"#) {
            assert!(fetch_watchdog(&client, Some(&url)).await.is_null());
        }
    }
}
