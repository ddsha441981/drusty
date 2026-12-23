//! Digest push wiring (T-057): the per-call digest sent right after the
//! summary job stores a summary, and the daily consolidated digest scheduler
//! that fires at 22:00 tenant-local time (`policy::next_digest_at`).
//!
//! Payload construction lives in `policy::digests`; this module does the
//! glue: aggregate the tenant-local day from `calls` (`memory::daily_stats`),
//! map it into the payload input and hand the notification to the configured
//! `Notify` adapter. The tenant timezone is re-read every scheduler cycle so
//! a `tenants.tz` edit applies without restart.

use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use ports::notify::{Notification, Notify};
use ports::pii_vault::TenantId;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::AppState;

/// Typed digest job errors; never carries summary text or PII.
#[derive(Debug, thiserror::Error)]
pub enum DigestError {
    /// Tenant-local day/schedule computation failed.
    #[error("digest schedule error")]
    Schedule(#[from] policy::ScheduleError),
    /// Daily aggregation query failed.
    #[error("digest memory error")]
    Memory(#[from] memory::Error),
    /// Push adapter failed to deliver the digest notification.
    #[error("digest notify error")]
    Notify(#[from] ports::notify::Error),
    /// Tenant timezone lookup failed.
    #[error("digest database error")]
    Db(#[from] sqlx::Error),
}

/// Maps a stored urgency value to the digest label.
fn urgency_label(urgency_max: i32) -> &'static str {
    match urgency_max {
        3 => "high",
        2 => "medium",
        1 => "low",
        _ => "none",
    }
}

/// Converts memory daily stats into the pure digest payload input.
pub fn digest_input(date: &str, stats: &memory::DailyStats) -> policy::DailyDigestInput {
    policy::DailyDigestInput {
        date: date.to_owned(),
        total_calls: stats.total_calls,
        by_mode: stats.by_mode.clone(),
        by_reason: stats.by_reason.clone(),
        notable: stats
            .notable
            .iter()
            .map(|call| policy::NotableCall {
                alias: call.alias.clone(),
                mode: call.mode.clone(),
                urgency: urgency_label(call.urgency_max).to_owned(),
                summary: call.summary.clone(),
            })
            .collect(),
    }
}

/// Sends the per-call digest push after a summary is stored (called by the
/// summary job; the caller logs and swallows failures so storing is never
/// blocked by push delivery).
pub(crate) async fn send_call_digest(
    notify: &dyn Notify,
    tenant: TenantId,
    call: &memory::CallRecord,
    summary: &memory::CallSummary,
) -> Result<Notification, ports::notify::Error> {
    let notification = policy::build_call_digest(
        tenant,
        &call.call_sid,
        &call.alias,
        &call.mode,
        &summary.summary,
        &summary.action_items,
    );
    notify.send(&notification).await?;
    tracing::info!(
        call_sid = %call.call_sid,
        action_items = summary.action_items.len(),
        event = "call_digest_sent",
        "per-call digest push sent"
    );
    Ok(notification)
}

/// Reads the tenant's IANA timezone (`tenants.tz`), falling back to
/// [`policy::DEFAULT_DIGEST_TZ`] when the row or value is missing.
pub async fn tenant_timezone(pool: &PgPool, tenant: Uuid) -> Result<String, sqlx::Error> {
    let row = sqlx::query("SELECT tz FROM tenants WHERE id = $1")
        .bind(tenant)
        .fetch_optional(pool)
        .await?;
    let tz: Option<String> = match row {
        Some(row) => Some(row.try_get("tz")?),
        None => None,
    };
    Ok(match tz {
        Some(value) if !value.trim().is_empty() => value,
        _ => policy::DEFAULT_DIGEST_TZ.to_owned(),
    })
}

/// Computes and sends the consolidated daily digest for the tenant-local day
/// containing `now`; returns the notification that was sent.
pub async fn dispatch_daily(
    pool: &PgPool,
    notify: &dyn Notify,
    tenant: TenantId,
    tz: &str,
    now: Timestamp,
) -> Result<Notification, DigestError> {
    let window = policy::local_day_window(now, tz)?;
    let stats = memory::daily_stats(pool, tenant, window.start, window.end).await?;
    let input = digest_input(&window.date, &stats);
    let notification = policy::build_daily_digest(tenant, &input);
    notify.send(&notification).await?;
    tracing::info!(
        date = %window.date,
        calls = stats.total_calls,
        notable = stats.notable.len(),
        event = "daily_digest_sent",
        "daily digest push sent"
    );
    Ok(notification)
}

/// Runs the daily digest scheduler for the process lifetime: computes the
/// next tenant-local `hour:00` fire instant, sleeps until then and sends the
/// consolidated digest. The tenant timezone is re-read each cycle; errors are
/// logged and the loop retries after 60 s instead of exiting.
pub async fn run_scheduler(state: Arc<AppState>, notify: Arc<dyn Notify>, hour: u8) {
    loop {
        let tz = match tenant_timezone(state.pool(), state.tenant_id()).await {
            Ok(tz) => tz,
            Err(err) => {
                tracing::warn!(
                    %err,
                    event = "daily_digest_tz_failed",
                    "tenant timezone lookup failed; using default"
                );
                policy::DEFAULT_DIGEST_TZ.to_owned()
            }
        };
        let now = Timestamp::now();
        let next = match policy::next_digest_at(now, &tz, hour) {
            Ok(next) => next,
            Err(err) => {
                tracing::warn!(
                    %err,
                    tz = %tz,
                    hour,
                    event = "daily_digest_schedule_invalid",
                    "digest schedule invalid; retrying in 60s"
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
            hour,
            event = "daily_digest_scheduled",
            "daily digest scheduled"
        );
        tokio::time::sleep(wait).await;
        let fired = Timestamp::now();
        let tenant = TenantId::new(state.tenant_id());
        if let Err(err) = dispatch_daily(state.pool(), notify.as_ref(), tenant, &tz, fired).await {
            tracing::warn!(%err, event = "daily_digest_failed", "daily digest send failed");
        }
    }
}
