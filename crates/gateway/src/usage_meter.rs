//! LiveKit room participant-minute metering (T-090, ADR-023).
//!
//! One `usage_log` row is written per successful room bridge session:
//!
//! | column | value |
//! |---|---|
//! | `task` | [`TASK`] (`voice_room`) |
//! | `model` | [`MODEL`] (`livekit`) |
//! | `in_tok` | participant-minutes (integer, rounded half up) |
//! | `out_tok` | `0` |
//! | `latency_ms` | `0` |
//! | `cost_est` | USD overage above the monthly free quota |
//! | `call_id` | `calls.id` for `(tenant_id, call_sid)` when present, else NULL |
//!
//! Participant-minutes integrate the room's participant count over the bridge
//! session (participants × duration). The Build plan's 5,000 min/month is a
//! hard cap, so the default overage rate is `0.0` (`cost_est` stays 0 within
//! the free quota); a Ship/paid deployment can set
//! `LIVEKIT_OVERAGE_USD_PER_MINUTE` and `LIVEKIT_FREE_MONTHLY_MINUTES`.
//!
//! Monthly usage approaching the free cap (80% ≈ 4,000 of 5,000 min) and
//! reaching it (100%) each emit one `warn` per month: crossings are evaluated
//! under a transaction-scoped advisory lock, so concurrent sessions cannot
//! double-log and the check is stateless across restarts.

use std::sync::Arc;

use async_trait::async_trait;
use ports::pii_vault::TenantId;
use sqlx::PgPool;
use tokio::time::Instant;
use uuid::Uuid;

/// `usage_log.task` slug for room voice-leg usage.
pub const TASK: &str = "voice_room";

/// `usage_log.model` value for the LiveKit room provider.
pub const MODEL: &str = "livekit";

/// Default monthly free participant-minute quota (LiveKit Cloud Build).
pub const DEFAULT_FREE_MONTHLY_MINUTES: u32 = 5_000;

/// Default overage rate (USD per participant-minute); 0 on the free tier.
pub const DEFAULT_OVERAGE_USD_PER_MINUTE: f64 = 0.0;

/// Fractions of the monthly free quota that warn once per crossing (near cap,
/// then cap reached).
pub const WARN_THRESHOLDS_PERCENT: [u32; 2] = [80, 100];

/// Participant-milliseconds in one participant-minute.
const PARTICIPANT_MS_PER_MINUTE: u64 = 60_000;

/// Half a participant-minute, for rounding to the nearest minute.
const HALF_PARTICIPANT_MINUTE_MS: u64 = PARTICIPANT_MS_PER_MINUTE / 2;

/// Transaction-scoped advisory lock key serializing `voice_room` metering.
const METERING_LOCK_SQL: &str = "SELECT pg_advisory_xact_lock(hashtext('usage_log:voice_room'))";

/// Errors while parsing metering configuration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    /// Value is not a non-negative finite number.
    #[error("{0} is not a valid non-negative number")]
    NotANumber(&'static str),
    /// Free quota is not an unsigned integer.
    #[error("{0} is not an unsigned integer")]
    NotAQuota(&'static str),
}

/// Metering configuration (overage price and monthly free quota).
#[derive(Debug, Clone)]
pub struct Settings {
    /// USD charged per participant-minute above the monthly free quota.
    pub overage_usd_per_minute: f64,
    /// Monthly free participant-minute quota.
    pub free_monthly_minutes: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            overage_usd_per_minute: DEFAULT_OVERAGE_USD_PER_MINUTE,
            free_monthly_minutes: DEFAULT_FREE_MONTHLY_MINUTES,
        }
    }
}

impl Settings {
    /// Reads `LIVEKIT_OVERAGE_USD_PER_MINUTE` and `LIVEKIT_FREE_MONTHLY_MINUTES`
    /// (both optional; empty values are ignored).
    pub fn from_env() -> Result<Self, SettingsError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Parses meter settings from an arbitrary lookup (testable without env).
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, SettingsError> {
        let mut settings = Self::default();
        if let Some(raw) = non_empty(lookup("LIVEKIT_OVERAGE_USD_PER_MINUTE")) {
            settings.overage_usd_per_minute = parse_overage_rate(&raw)?;
        }
        if let Some(raw) = non_empty(lookup("LIVEKIT_FREE_MONTHLY_MINUTES")) {
            settings.free_monthly_minutes = parse_free_minutes(&raw)?;
        }
        Ok(settings)
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|raw| !raw.trim().is_empty())
}

/// Parses an overage rate: finite and non-negative.
pub fn parse_overage_rate(raw: &str) -> Result<f64, SettingsError> {
    let value = raw
        .trim()
        .parse::<f64>()
        .map_err(|_| SettingsError::NotANumber("LIVEKIT_OVERAGE_USD_PER_MINUTE"))?;
    if !value.is_finite() || value < 0.0 {
        return Err(SettingsError::NotANumber("LIVEKIT_OVERAGE_USD_PER_MINUTE"));
    }
    Ok(value)
}

/// Parses the monthly free quota (participant-minutes).
pub fn parse_free_minutes(raw: &str) -> Result<u32, SettingsError> {
    raw.trim()
        .parse::<u32>()
        .map_err(|_| SettingsError::NotAQuota("LIVEKIT_FREE_MONTHLY_MINUTES"))
}

/// Integrates participants × time over a bridge session.
#[derive(Debug, Clone)]
pub struct ParticipantMeter {
    last: Instant,
    participants: u32,
    participant_ms: u64,
}

impl ParticipantMeter {
    /// Starts metering at `now` with the room's current `participants` count.
    pub fn new(now: Instant, participants: u32) -> Self {
        Self {
            last: now,
            participants,
            participant_ms: 0,
        }
    }

    /// Accrues `elapsed × previous participant count`, then switches to the
    /// newly sampled count at `now`.
    pub fn sample(&mut self, now: Instant, participants: u32) {
        let elapsed_ms =
            u64::try_from(now.saturating_duration_since(self.last).as_millis()).unwrap_or(u64::MAX);
        let add = elapsed_ms.saturating_mul(u64::from(self.participants));
        self.participant_ms = self.participant_ms.saturating_add(add);
        self.last = now;
        self.participants = participants;
    }

    /// Accrues the final interval and returns total participant-milliseconds.
    pub fn finish(mut self, now: Instant) -> u64 {
        self.sample(now, 0);
        self.participant_ms
    }

    /// Participant-milliseconds accrued so far.
    pub fn participant_ms(&self) -> u64 {
        self.participant_ms
    }
}

/// Converts integrated participant-milliseconds to whole participant-minutes
/// (rounded half up).
pub fn participant_minutes(participant_ms: u64) -> i64 {
    let minutes =
        participant_ms.saturating_add(HALF_PARTICIPANT_MINUTE_MS) / PARTICIPANT_MS_PER_MINUTE;
    i64::try_from(minutes).unwrap_or(i64::MAX)
}

/// Cost in USD for the participant-minutes of one row given the monthly totals
/// before and after it: only minutes above the free quota are charged.
pub fn cost_usd(before: i64, after: i64, settings: &Settings) -> f64 {
    let free = i64::from(settings.free_monthly_minutes);
    let charged_before = before.saturating_sub(free).max(0);
    let charged_after = after.saturating_sub(free).max(0);
    let delta = charged_after.saturating_sub(charged_before);
    let minutes = i32::try_from(delta).unwrap_or(i32::MAX);
    f64::from(minutes) * settings.overage_usd_per_minute
}

/// A warn threshold crossed by this month's participant-minutes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Threshold {
    /// Percent of the monthly free quota (for example 80 or 100).
    pub percent: u32,
    /// Participant-minutes at which the threshold fires.
    pub limit_minutes: i64,
}

/// Returns the thresholds crossed when monthly usage moves from `before` to
/// `after` participant-minutes.
pub fn evaluate(before: i64, after: i64, free_monthly_minutes: u32) -> Vec<Threshold> {
    if free_monthly_minutes == 0 {
        return Vec::new();
    }
    WARN_THRESHOLDS_PERCENT
        .iter()
        .filter_map(|&percent| {
            let limit_minutes = i64::from(free_monthly_minutes) * i64::from(percent) / 100;
            if before < limit_minutes && limit_minutes <= after {
                Some(Threshold {
                    percent,
                    limit_minutes,
                })
            } else {
                None
            }
        })
        .collect()
}

/// Emits one `warn` per crossed threshold (callers pass only fresh crossings).
pub fn warn_crossed(
    tenant: TenantId,
    monthly_after: i64,
    free_monthly_minutes: u32,
    crossed: &[Threshold],
) {
    for threshold in crossed {
        if threshold.percent >= 100 {
            tracing::warn!(
                tenant_id = %tenant,
                task = TASK,
                model = MODEL,
                threshold_percent = threshold.percent,
                threshold_minutes = threshold.limit_minutes,
                monthly_minutes = monthly_after,
                free_monthly_minutes,
                "voice room monthly free cap reached"
            );
        } else {
            tracing::warn!(
                tenant_id = %tenant,
                task = TASK,
                model = MODEL,
                threshold_percent = threshold.percent,
                threshold_minutes = threshold.limit_minutes,
                monthly_minutes = monthly_after,
                free_monthly_minutes,
                "voice room monthly usage near free cap"
            );
        }
    }
}

/// Outcome of recording one bridge session.
#[derive(Debug, Clone)]
pub struct Recorded {
    /// Participant-minutes stored in `usage_log.in_tok`.
    pub minutes: i32,
    /// USD stored in `usage_log.cost_est`.
    pub cost_usd: f64,
    /// Thresholds newly crossed by this row (already warned).
    pub crossed: Vec<Threshold>,
}

/// Records room bridge usage; implemented by [`PgMeter`] and test doubles.
#[async_trait]
pub trait UsageSink: Send + Sync {
    /// Records `participant_ms` of room usage for `call_sid` under `tenant`.
    ///
    /// Implementations must never fail the call: errors are logged and dropped.
    async fn record(&self, tenant: TenantId, call_sid: &str, participant_ms: u64);
}

/// Postgres-backed usage sink writing `usage_log` rows.
pub struct PgMeter {
    pool: PgPool,
    settings: Settings,
}

impl PgMeter {
    /// Creates a meter bound to `pool` and pricing `settings`.
    pub fn new(pool: PgPool, settings: Settings) -> Self {
        Self { pool, settings }
    }

    /// Creates a meter wrapped as the room bridge [`UsageSink`].
    pub fn into_sink(pool: PgPool, settings: Settings) -> Arc<dyn UsageSink> {
        Arc::new(Self::new(pool, settings))
    }

    /// Inserts the session row and evaluates monthly thresholds.
    ///
    /// Returns `Ok(None)` when the session rounds to zero participant-minutes
    /// (nothing is written). Serialized per `voice_room` task with a
    /// transaction-scoped advisory lock so monthly totals, costs and threshold
    /// crossings are exact under concurrent sessions.
    pub async fn record_usage(
        &self,
        tenant: TenantId,
        call_sid: &str,
        participant_ms: u64,
    ) -> Result<Option<Recorded>, sqlx::Error> {
        let minutes_i64 = participant_minutes(participant_ms);
        if minutes_i64 <= 0 {
            return Ok(None);
        }
        let minutes = i32::try_from(minutes_i64).unwrap_or(i32::MAX);
        let tenant_uuid = tenant.as_uuid();

        let mut tx = self.pool.begin().await?;
        sqlx::query(METERING_LOCK_SQL).execute(&mut *tx).await?;
        let before: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(in_tok), 0)::bigint FROM usage_log \
             WHERE tenant_id = $1 AND task = $2 \
               AND ts >= date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'",
        )
        .bind(tenant_uuid)
        .bind(TASK)
        .fetch_one(&mut *tx)
        .await?;
        let call_id: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM calls WHERE tenant_id = $1 AND call_sid = $2")
                .bind(tenant_uuid)
                .bind(call_sid)
                .fetch_optional(&mut *tx)
                .await?;
        let after = before.saturating_add(i64::from(minutes));
        let cost = cost_usd(before, after, &self.settings);
        sqlx::query(
            "INSERT INTO usage_log \
             (tenant_id, call_id, task, model, in_tok, out_tok, cost_est, latency_ms) \
             VALUES ($1, $2, $3, $4, $5, 0, $6, 0)",
        )
        .bind(tenant_uuid)
        .bind(call_id)
        .bind(TASK)
        .bind(MODEL)
        .bind(minutes)
        .bind(cost)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let crossed = evaluate(before, after, self.settings.free_monthly_minutes);
        warn_crossed(tenant, after, self.settings.free_monthly_minutes, &crossed);
        tracing::info!(
            tenant_id = %tenant,
            task = TASK,
            model = MODEL,
            participant_minutes = minutes,
            cost_usd = cost,
            "voice room usage recorded"
        );
        Ok(Some(Recorded {
            minutes,
            cost_usd: cost,
            crossed,
        }))
    }
}

#[async_trait]
impl UsageSink for PgMeter {
    async fn record(&self, tenant: TenantId, call_sid: &str, participant_ms: u64) {
        match self.record_usage(tenant, call_sid, participant_ms).await {
            Ok(Some(_recorded)) => {}
            Ok(None) => {
                tracing::debug!(
                    tenant_id = %tenant,
                    task = TASK,
                    model = MODEL,
                    participant_ms,
                    "voice room usage below one participant-minute; not recorded"
                );
            }
            Err(err) => {
                tracing::warn!(
                    tenant_id = %tenant,
                    task = TASK,
                    model = MODEL,
                    error = %err,
                    "voice room usage record failed"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::test_log::{capture_logs, captured_text};

    fn at(base: Instant, offset_ms: u64) -> Instant {
        base + Duration::from_millis(offset_ms)
    }

    #[test]
    fn settings_defaults_and_env_parsing() {
        let defaults = Settings::default();
        assert_eq!(
            defaults.overage_usd_per_minute,
            DEFAULT_OVERAGE_USD_PER_MINUTE
        );
        assert_eq!(defaults.free_monthly_minutes, DEFAULT_FREE_MONTHLY_MINUTES);

        let parsed = Settings::from_lookup(|name| match name {
            "LIVEKIT_OVERAGE_USD_PER_MINUTE" => Some("0.02".to_owned()),
            "LIVEKIT_FREE_MONTHLY_MINUTES" => Some(" 4500 ".to_owned()),
            _ => None,
        })
        .map_err(|err| err.to_string());
        let Ok(settings) = parsed else {
            assert!(parsed.is_ok(), "settings should parse");
            return;
        };
        assert!((settings.overage_usd_per_minute - 0.02).abs() < 1e-12);
        assert_eq!(settings.free_monthly_minutes, 4500);

        let blank = Settings::from_lookup(|name| match name {
            "LIVEKIT_OVERAGE_USD_PER_MINUTE" => Some("  ".to_owned()),
            "LIVEKIT_FREE_MONTHLY_MINUTES" => Some(String::new()),
            _ => None,
        });
        assert!(blank.is_ok());
        if let Ok(blank) = blank {
            assert_eq!(blank.overage_usd_per_minute, DEFAULT_OVERAGE_USD_PER_MINUTE);
            assert_eq!(blank.free_monthly_minutes, DEFAULT_FREE_MONTHLY_MINUTES);
        }

        for raw in ["abc", "-1", "nan", "inf", ""] {
            assert!(matches!(
                parse_overage_rate(raw),
                Err(SettingsError::NotANumber(_))
            ));
        }
        assert!(matches!(
            parse_free_minutes("-5"),
            Err(SettingsError::NotAQuota(_))
        ));
        assert!(parse_overage_rate("0").is_ok());
    }

    #[test]
    fn participant_minutes_round_half_up() {
        assert_eq!(participant_minutes(0), 0);
        assert_eq!(participant_minutes(29_000), 0);
        assert_eq!(participant_minutes(29_999), 0);
        assert_eq!(participant_minutes(30_000), 1);
        assert_eq!(participant_minutes(89_999), 1);
        assert_eq!(participant_minutes(90_000), 2);
        assert_eq!(participant_minutes(240_000), 4);
        // 2 participants × 1 hour = 120 participant-minutes.
        assert_eq!(participant_minutes(2 * 3_600_000), 120);
    }

    #[test]
    fn participant_meter_integrates_count_over_time() {
        let base = Instant::now();
        let mut meter = ParticipantMeter::new(at(base, 0), 2);
        assert_eq!(meter.participant_ms(), 0);
        // 10 s × 2 participants = 20 participant-seconds; count stays 2.
        meter.sample(at(base, 10_000), 2);
        assert_eq!(meter.participant_ms(), 20_000);
        // Count rises to 3 (observer) after this sample; this interval is still 2.
        meter.sample(at(base, 20_000), 3);
        assert_eq!(meter.participant_ms(), 40_000);
        // Final interval uses the last sampled count (3) for 10 s.
        let total = meter.finish(at(base, 30_000));
        assert_eq!(total, 70_000);
        assert_eq!(participant_minutes(total), 1);

        // 2 participants × 2 min = 4 participant-minutes exactly.
        let flat = ParticipantMeter::new(at(base, 0), 2);
        assert_eq!(participant_minutes(flat.finish(at(base, 120_000))), 4);
    }

    #[test]
    fn cost_is_zero_within_free_quota_and_charges_overage_only() {
        let free = Settings::default();
        assert_eq!(cost_usd(0, 10_000, &free), 0.0);

        let paid = Settings {
            overage_usd_per_minute: 0.02,
            free_monthly_minutes: 5_000,
        };
        // Fully below quota → 0.
        assert_eq!(cost_usd(0, 100, &paid), 0.0);
        // Straddles the quota: only the 2 minutes above 5,000 are charged.
        assert!((cost_usd(4_998, 5_002, &paid) - 0.04).abs() < 1e-12);
        // Fully above quota: all 4 minutes charged.
        assert!((cost_usd(5_100, 5_104, &paid) - 0.08).abs() < 1e-12);

        let no_quota = Settings {
            overage_usd_per_minute: 0.01,
            free_monthly_minutes: 0,
        };
        assert!((cost_usd(0, 100, &no_quota) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn thresholds_cross_once_per_month() {
        // 80% of 5,000 = 4,000; 100% = 5,000.
        assert!(evaluate(0, 3_999, 5_000).is_empty());
        assert_eq!(
            evaluate(3_999, 4_100, 5_000),
            vec![Threshold {
                percent: 80,
                limit_minutes: 4_000
            }]
        );
        assert!(evaluate(4_000, 4_999, 5_000).is_empty());
        assert_eq!(
            evaluate(4_999, 5_000, 5_000),
            vec![Threshold {
                percent: 100,
                limit_minutes: 5_000
            }]
        );
        assert!(evaluate(5_000, 6_500, 5_000).is_empty());

        // Small quota: 80% of 3 = 2, 100% = 3.
        assert_eq!(
            evaluate(1, 2, 3),
            vec![Threshold {
                percent: 80,
                limit_minutes: 2
            }]
        );
        assert!(evaluate(0, 1, 0).is_empty());
    }

    #[test]
    fn near_cap_warning_logs_once_per_threshold() {
        let _ = capture_logs();
        let tenant = TenantId::new(Uuid::from_u128(0x7_7_3_2_1));
        // Free cap 50,000 → warn at 40,000 (80%) and 50,000 (100%).
        let free = 50_000_u32;
        let near = evaluate(39_000, 41_337, free);
        let near_again = evaluate(41_337, 45_000, free);
        let capped = evaluate(45_000, 50_219, free);
        let cap_again = evaluate(50_219, 51_000, free);

        assert_eq!(near.len(), 1);
        assert!(near_again.is_empty());
        assert_eq!(capped.len(), 1);
        assert!(cap_again.is_empty());

        warn_crossed(tenant, 41_337, free, &near);
        warn_crossed(tenant, 45_000, free, &near_again);
        warn_crossed(tenant, 50_219, free, &capped);
        warn_crossed(tenant, 51_000, free, &cap_again);

        let logs = captured_text();
        assert_eq!(logs.matches("\"monthly_minutes\":41337").count(), 1);
        assert_eq!(logs.matches("\"monthly_minutes\":50219").count(), 1);
        assert!(logs.contains("voice room monthly usage near free cap"));
        assert!(logs.contains("voice room monthly free cap reached"));
    }
}
