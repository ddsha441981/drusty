//! `GET /health` (T-059, T-052, T-066): service status plus the retention
//! job last run, gateway watchdog snapshot, rolling per-stage latency
//! percentiles, circuit-breaker status/events and the 14-day cost series.
//!
//! Every query is tenant-scoped and returns only aggregate counts/metrics or
//! already-safe identifiers (provider names/ids); no transcript/PII text is
//! ever read here.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use jiff::Timestamp;
use ports::pii_vault::TenantId;
use router::breaker::{EventKind as BreakerEventKind, State as BreakerState};
use serde::Serialize;
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::AppState;

/// Rolling window for per-stage latency percentiles (hours).
pub const LATENCY_WINDOW_HOURS: i64 = 24;
/// Number of UTC days included in the usage/cost series.
pub const USAGE_WINDOW_DAYS: i64 = 14;

/// Typed health query failures.
#[derive(Debug, thiserror::Error)]
enum HealthError {
    /// Retention last-run lookup failed.
    #[error("health retention lookup failed")]
    Memory(#[from] memory::Error),
    /// Latency, usage, breaker or provider name query failed.
    #[error("health database query failed")]
    Db(#[from] sqlx::Error),
}

/// Rolling p50/p95 latency per metered task stage.
#[derive(Debug, Serialize)]
pub struct LatencyView {
    /// Rolling window in hours.
    pub window_hours: i64,
    /// Stages ordered by task slug.
    pub stages: Vec<LatencyStage>,
}

/// One latency stage row.
#[derive(Debug, Serialize)]
pub struct LatencyStage {
    /// Metered task slug (`brain`, `classify`, `summary`, `embed`).
    pub stage: String,
    /// Median latency in milliseconds.
    pub p50_ms: f64,
    /// 95th-percentile latency in milliseconds.
    pub p95_ms: f64,
    /// Number of positive-latency samples in the window.
    pub samples: i64,
}

/// Circuit-breaker snapshot + recent transition log.
#[derive(Debug, Serialize)]
pub struct BreakersView {
    /// Current state per provider observed by the breaker.
    pub statuses: Vec<BreakerStatusView>,
    /// Recent transition events, newest first.
    pub events: Vec<BreakerEventView>,
}

/// Current breaker state for one provider.
#[derive(Debug, Serialize)]
pub struct BreakerStatusView {
    /// Provider row id.
    pub provider_id: Uuid,
    /// Provider name when it still exists, else the id.
    pub provider: String,
    /// `closed`, `open` or `half_open`.
    pub state: &'static str,
    /// Consecutive failures counted since last close/success.
    pub consecutive_failures: u32,
    /// Whether a half-open probe is in flight.
    pub probe_in_flight: bool,
    /// Milliseconds until an open breaker admits a probe, when open.
    pub retry_in_ms: Option<u64>,
}

/// One breaker transition event.
#[derive(Debug, Serialize)]
pub struct BreakerEventView {
    /// Provider row id.
    pub provider_id: Uuid,
    /// Provider name when it still exists, else the id.
    pub provider: String,
    /// `opened`, `probe_started`, `closed` or `reopened`.
    pub kind: &'static str,
    /// Milliseconds elapsed since the transition.
    pub age_ms: u64,
}

/// UTC-day cost series from `usage_log`.
#[derive(Debug, Serialize)]
pub struct UsageView {
    /// Number of UTC days included (today last).
    pub window_days: i64,
    /// One row per UTC day, oldest first.
    pub days: Vec<UsageDay>,
}

/// Metered cost for one UTC day.
#[derive(Debug, Serialize)]
pub struct UsageDay {
    /// UTC day (`YYYY-MM-DD`).
    pub day: String,
    /// Total estimated cost in USD.
    pub cost_usd: f64,
    /// Number of metered usage rows.
    pub events: i64,
}

/// Response body for `GET /health`.
#[derive(Debug, Serialize)]
pub struct Snapshot {
    /// Liveness status.
    pub status: &'static str,
    /// Server timestamp when this snapshot was assembled.
    pub generated_at: String,
    /// Last retention run timestamp + counts, or `null` before the first run.
    pub retention: Value,
    /// Gateway watchdog snapshot, or `null` when unavailable/unconfigured.
    pub watchdog: Value,
    /// Rolling per-stage latency percentiles.
    pub latency: LatencyView,
    /// Circuit-breaker statuses and event log.
    pub breakers: BreakersView,
    /// Recent UTC-day cost series.
    pub usage: UsageView,
}

fn breaker_state_name(state: BreakerState, now: Instant) -> (&'static str, Option<u64>) {
    match state {
        BreakerState::Closed => ("closed", None),
        BreakerState::HalfOpen => ("half_open", None),
        BreakerState::Open { until } => {
            let remaining = until.saturating_duration_since(now).as_millis();
            ("open", Some(u64::try_from(remaining).unwrap_or(u64::MAX)))
        }
    }
}

async fn latency_view(pool: &PgPool, tenant: Uuid) -> Result<LatencyView, sqlx::Error> {
    let hours = i32::try_from(LATENCY_WINDOW_HOURS).unwrap_or(i32::MAX);
    let rows = sqlx::query(
        "SELECT task AS stage, \
                percentile_cont(0.5) WITHIN GROUP (ORDER BY latency_ms)::float8 AS p50_ms, \
                percentile_cont(0.95) WITHIN GROUP (ORDER BY latency_ms)::float8 AS p95_ms, \
                COUNT(*)::bigint AS samples \
         FROM usage_log \
         WHERE tenant_id = $1 \
           AND ts >= now() - make_interval(hours => $2) \
           AND latency_ms > 0 \
         GROUP BY task ORDER BY task",
    )
    .bind(tenant)
    .bind(hours)
    .fetch_all(pool)
    .await?;
    let mut stages = Vec::with_capacity(rows.len());
    for row in rows {
        stages.push(LatencyStage {
            stage: row.try_get("stage")?,
            p50_ms: row.try_get("p50_ms")?,
            p95_ms: row.try_get("p95_ms")?,
            samples: row.try_get("samples")?,
        });
    }
    Ok(LatencyView {
        window_hours: LATENCY_WINDOW_HOURS,
        stages,
    })
}

async fn usage_view(pool: &PgPool, tenant: Uuid) -> Result<UsageView, sqlx::Error> {
    let span_days = i32::try_from(USAGE_WINDOW_DAYS.saturating_sub(1)).unwrap_or(i32::MAX);
    let rows = sqlx::query(
        "SELECT to_char(d.day, 'YYYY-MM-DD') AS day, \
                COALESCE(SUM(u.cost_est), 0)::float8 AS cost_usd, \
                COUNT(u.id)::bigint AS events \
         FROM generate_series( \
             date_trunc('day', now() AT TIME ZONE 'UTC') - make_interval(days => $2), \
             date_trunc('day', now() AT TIME ZONE 'UTC'), \
             INTERVAL '1 day' \
         ) AS d(day) \
         LEFT JOIN usage_log u ON u.tenant_id = $1 \
             AND u.ts >= (d.day AT TIME ZONE 'UTC') \
             AND u.ts < ((d.day + INTERVAL '1 day') AT TIME ZONE 'UTC') \
         GROUP BY d.day ORDER BY d.day",
    )
    .bind(tenant)
    .bind(span_days)
    .fetch_all(pool)
    .await?;
    let mut days = Vec::with_capacity(rows.len());
    for row in rows {
        days.push(UsageDay {
            day: row.try_get("day")?,
            cost_usd: row.try_get("cost_usd")?,
            events: row.try_get("events")?,
        });
    }
    Ok(UsageView {
        window_days: USAGE_WINDOW_DAYS,
        days,
    })
}

async fn provider_names(pool: &PgPool, tenant: Uuid) -> Result<HashMap<Uuid, String>, sqlx::Error> {
    let rows = sqlx::query("SELECT id, name FROM providers WHERE tenant_id = $1 ORDER BY name")
        .bind(tenant)
        .fetch_all(pool)
        .await?;
    let mut names = HashMap::with_capacity(rows.len());
    for row in rows {
        names.insert(row.try_get("id")?, row.try_get("name")?);
    }
    Ok(names)
}

fn provider_label(names: &HashMap<Uuid, String>, provider_id: Uuid) -> String {
    names
        .get(&provider_id)
        .cloned()
        .unwrap_or_else(|| provider_id.to_string())
}

async fn build_view(state: &AppState) -> Result<Snapshot, HealthError> {
    let tenant = TenantId::new(state.tenant_id());
    let retention = match memory::latest_run(state.pool(), tenant).await? {
        Some(report) => json!({
            "last_run_at": report.run_at.to_string(),
            "calls_deleted": report.calls_deleted,
            "transcripts_deleted": report.transcripts_deleted,
            "history_deleted": report.history_deleted,
            "outbox_deleted": report.outbox_deleted,
        }),
        None => Value::Null,
    };
    let latency = latency_view(state.pool(), state.tenant_id()).await?;
    let usage = usage_view(state.pool(), state.tenant_id()).await?;
    let names = provider_names(state.pool(), state.tenant_id()).await?;
    let now = Instant::now();
    let breaker = state.breaker();
    let statuses = breaker
        .statuses()
        .into_iter()
        .map(|status| {
            let (state_name, retry_in_ms) = breaker_state_name(status.state, now);
            BreakerStatusView {
                provider_id: status.provider_id,
                provider: provider_label(&names, status.provider_id),
                state: state_name,
                consecutive_failures: status.consecutive_failures,
                probe_in_flight: status.probe_in_flight,
                retry_in_ms,
            }
        })
        .collect();
    let events = breaker
        .events()
        .into_iter()
        .rev()
        .map(|event| {
            let age_ms = u64::try_from(now.saturating_duration_since(event.at).as_millis())
                .unwrap_or(u64::MAX);
            BreakerEventView {
                provider_id: event.provider_id,
                provider: provider_label(&names, event.provider_id),
                kind: event_kind_name(event.kind),
                age_ms,
            }
        })
        .collect();
    let watchdog = fetch_watchdog(state.http(), state.gateway_health_url()).await;
    Ok(Snapshot {
        status: "ok",
        generated_at: Timestamp::now().to_string(),
        retention,
        watchdog,
        latency,
        breakers: BreakersView { statuses, events },
        usage,
    })
}

fn event_kind_name(kind: BreakerEventKind) -> &'static str {
    kind.as_str()
}

/// `GET /health` — service status, retention, watchdog, latency, breakers
/// and usage snapshot.
pub(crate) async fn get(State(state): State<Arc<AppState>>) -> Response {
    match build_view(&state).await {
        Ok(view) => Json(view).into_response(),
        Err(err) => {
            tracing::error!(%err, event = "health_failed", "health snapshot failed");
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

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::Duration;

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

    #[test]
    fn breaker_state_names_and_retry_duration() {
        let now = Instant::now();
        assert_eq!(
            breaker_state_name(BreakerState::Closed, now),
            ("closed", None)
        );
        assert_eq!(
            breaker_state_name(BreakerState::HalfOpen, now),
            ("half_open", None)
        );
        let until = now + Duration::from_millis(2500);
        let (name, retry_in) = breaker_state_name(BreakerState::Open { until }, now);
        assert_eq!(name, "open");
        assert!(retry_in.is_some_and(|ms| (2400..=2500).contains(&ms)));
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
