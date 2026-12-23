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
use serde_json::json;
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
                None => serde_json::Value::Null,
            };
            Json(json!({ "status": "ok", "retention": retention })).into_response()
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
