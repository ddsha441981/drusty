//! Predictive key drain and quota reset (T-078; ADR-010).
//!
//! Tracks per-key request and token usage against known provider caps
//! (`rpm`, `tpm`) inside a daily quota window. Reaching 80% of either cap
//! marks the key [`Level::Draining`] so new calls avoid it before the
//! provider answers 429; reaching 100% marks it [`Level::Exhausted`]. The
//! window resets at each key's configured local reset hour (IANA timezone,
//! computed with jiff): rollover happens lazily before a pick/record and
//! proactively through [`Tracker::reset_due`], which the admin-api reset
//! scheduler sweeps every minute. Every transition lands in a bounded
//! in-memory event log and is logged via tracing (`key_drain_started`,
//! `key_exhausted`, `key_quota_reset`).
//!
//! `now` is always passed in explicitly so tests can drive a fake clock.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};
use std::time::SystemTime;

use jiff::{tz::TimeZone, Timestamp};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::vault::MaskedKey;

/// Maximum drain events retained in memory (bounded log, like breaker).
pub const EVENT_LOG_CAPACITY: usize = 256;

/// Drain threshold as a fraction: `4/5` = 80% of a cap (integer math).
const THRESHOLD_NUM: u64 = 4;
/// Denominator for [`THRESHOLD_NUM`].
const THRESHOLD_DEN: u64 = 5;
/// Fixed-point scale used to compare pressure across keys.
const PRESSURE_SCALE: u64 = 1_000_000;

/// Typed drain configuration errors.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// IANA timezone name was unknown.
    #[error("invalid timezone")]
    InvalidTimezone,
    /// Reset hour was outside 0..=23.
    #[error("invalid reset hour")]
    InvalidHour,
}

/// Per-key quota caps and daily reset schedule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyRule {
    /// Requests-per-minute cap (0 = unlimited).
    pub rpm: u32,
    /// Tokens-per-minute cap (0 = unlimited).
    pub tpm: u64,
    /// Local hour (0..=23) at which the quota window resets.
    pub hour: u8,
    /// IANA timezone for `hour`, e.g. `Asia/Kolkata`.
    pub tz: String,
}

impl Default for KeyRule {
    fn default() -> Self {
        Self {
            rpm: 0,
            tpm: 0,
            hour: 0,
            tz: "UTC".to_owned(),
        }
    }
}

/// Tracker configuration: a default rule plus optional per-key overrides.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Config {
    /// Rule applied to keys with no explicit entry (unlimited by default).
    #[serde(default)]
    pub default: KeyRule,
    /// Per-key overrides.
    #[serde(default)]
    pub keys: HashMap<Uuid, KeyRule>,
}

/// Key drain level inside the current quota window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Below 80% of both caps.
    Healthy,
    /// At or above 80% of either cap: new calls avoid this key.
    Draining,
    /// At or above 100% of either cap.
    Exhausted,
}

impl Level {
    /// Stable wire/log name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Draining => "draining",
            Self::Exhausted => "exhausted",
        }
    }
}

/// Kind of key drain transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// Key crossed the 80% drain threshold.
    DrainStarted,
    /// Key reached 100% of a cap.
    Exhausted,
    /// Quota window rolled over and counters cleared.
    Reset,
}

impl EventKind {
    /// Stable wire/log name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DrainStarted => "drain_started",
            Self::Exhausted => "exhausted",
            Self::Reset => "reset",
        }
    }
}

/// One drain transition recorded in the bounded event log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Affected key.
    pub key_id: Uuid,
    /// What happened.
    pub kind: EventKind,
    /// When it happened.
    pub at: Timestamp,
    /// Requests counted in the window at the transition.
    pub calls: u32,
    /// Tokens counted in the window at the transition.
    pub tokens: u64,
}

/// Snapshot of one key's quota state at a given instant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeyStatus {
    /// Key id.
    pub key_id: Uuid,
    /// Requests recorded in the current window.
    pub calls: u32,
    /// Tokens recorded in the current window.
    pub tokens: u64,
    /// Effective rpm cap (0 = unlimited).
    pub rpm: u32,
    /// Effective tpm cap (0 = unlimited).
    pub tpm: u64,
    /// Current drain level.
    pub level: Level,
    /// Next quota reset instant.
    pub reset_at: Timestamp,
}

/// Selection outcome for one provider at a given instant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick<'a> {
    /// Provider has no enabled keys: call without an auth header (local providers).
    Keyless,
    /// Selected healthy key.
    Key(&'a MaskedKey),
    /// Every enabled key for the provider is draining or exhausted.
    AllDraining,
}

/// Validated per-key rule (timezone resolved, hour range-checked).
#[derive(Debug, Clone)]
struct Compiled {
    rpm: u32,
    tpm: u64,
    hour: i8,
    zone: TimeZone,
}

impl Compiled {
    fn compile(rule: &KeyRule) -> Result<Self, Error> {
        if rule.hour > 23 {
            return Err(Error::InvalidHour);
        }
        let hour = i8::try_from(rule.hour).map_err(|_| Error::InvalidHour)?;
        let zone = TimeZone::get(&rule.tz).map_err(|_| Error::InvalidTimezone)?;
        Ok(Self {
            rpm: rule.rpm,
            tpm: rule.tpm,
            hour,
            zone,
        })
    }

    /// First local `hour:00` strictly after `now`.
    fn next_reset(&self, now: Timestamp) -> Result<Timestamp, jiff::Error> {
        let today = now.to_zoned_datetime(self.zone.clone()).date();
        let today_at = today
            .at(self.hour, 0, 0, 0)
            .to_zoned_datetime(self.zone.clone())?;
        if today_at.timestamp() > now {
            return Ok(today_at.timestamp());
        }
        let tomorrow = today.tomorrow()?;
        let next = tomorrow
            .at(self.hour, 0, 0, 0)
            .to_zoned_datetime(self.zone.clone())?;
        Ok(next.timestamp())
    }
}

#[derive(Debug, Clone)]
struct KeyState {
    calls: u32,
    tokens: u64,
    level: Level,
    reset_at: Timestamp,
}

struct Inner {
    default: Compiled,
    rules: HashMap<Uuid, Compiled>,
    keys: HashMap<Uuid, KeyState>,
    events: VecDeque<Event>,
}

impl Inner {
    fn caps(&self, key_id: Uuid) -> (u32, u64) {
        let rule = self.rules.get(&key_id).unwrap_or(&self.default);
        (rule.rpm, rule.tpm)
    }

    fn push_event(
        &mut self,
        key_id: Uuid,
        kind: EventKind,
        at: Timestamp,
        calls: u32,
        tokens: u64,
    ) {
        if self.events.len() >= EVENT_LOG_CAPACITY {
            self.events.pop_front();
        }
        self.events.push_back(Event {
            key_id,
            kind,
            at,
            calls,
            tokens,
        });
        let (rpm_cap, tpm_cap) = self.caps(key_id);
        match kind {
            EventKind::DrainStarted => tracing::info!(
                event = "key_drain_started",
                key_id = %key_id,
                calls,
                tokens,
                rpm_cap,
                tpm_cap,
                transition = kind.as_str(),
                "key reached 80% of rate cap; draining"
            ),
            EventKind::Exhausted => tracing::info!(
                event = "key_exhausted",
                key_id = %key_id,
                calls,
                tokens,
                rpm_cap,
                tpm_cap,
                transition = kind.as_str(),
                "key reached 100% of rate cap; exhausted"
            ),
            EventKind::Reset => tracing::info!(
                event = "key_quota_reset",
                key_id = %key_id,
                calls,
                tokens,
                rpm_cap,
                tpm_cap,
                transition = kind.as_str(),
                "key quota window reset"
            ),
        }
    }

    /// Rolls the key's quota window over when `now >= reset_at` (creating
    /// fresh state for unseen keys). Emits a Reset event when prior usage or a
    /// non-healthy level existed.
    fn roll(&mut self, key_id: Uuid, now: Timestamp) {
        let due = match self.keys.get(&key_id) {
            Some(state) => now >= state.reset_at,
            None => true,
        };
        if !due {
            return;
        }
        let next = {
            let rule = self.rules.get(&key_id).unwrap_or(&self.default);
            // Calendar overflow only at jiff's year bounds; stay un-rolled then.
            match rule.next_reset(now) {
                Ok(next) => next,
                Err(_) => return,
            }
        };
        if let Some(state) = self.keys.get_mut(&key_id) {
            let active = state.calls > 0 || state.tokens > 0 || state.level != Level::Healthy;
            state.calls = 0;
            state.tokens = 0;
            state.level = Level::Healthy;
            state.reset_at = next;
            if active {
                self.push_event(key_id, EventKind::Reset, now, 0, 0);
            }
        } else {
            self.keys.insert(
                key_id,
                KeyState {
                    calls: 0,
                    tokens: 0,
                    level: Level::Healthy,
                    reset_at: next,
                },
            );
        }
    }

    /// Rolls over if due, then returns the key's level and pressure at `now`.
    fn candidate_state(&mut self, key_id: Uuid, now: Timestamp) -> (Level, u64) {
        self.roll(key_id, now);
        let (rpm, tpm) = self.caps(key_id);
        match self.keys.get(&key_id) {
            Some(state) => (state.level, pressure(rpm, tpm, state.calls, state.tokens)),
            None => (Level::Healthy, 0),
        }
    }
}

/// In-memory predictive drain tracker shared by the completion path and the
/// quota reset scheduler.
pub struct Tracker {
    inner: Mutex<Inner>,
}

impl Tracker {
    /// Builds a tracker after validating every configured timezone and hour.
    pub fn new(config: Config) -> Result<Self, Error> {
        let default = Compiled::compile(&config.default)?;
        let mut rules = HashMap::with_capacity(config.keys.len());
        for (id, rule) in &config.keys {
            rules.insert(*id, Compiled::compile(rule)?);
        }
        Ok(Self {
            inner: Mutex::new(Inner {
                default,
                rules,
                keys: HashMap::new(),
                events: VecDeque::with_capacity(EVENT_LOG_CAPACITY),
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Tracks one completed call for `key_id` at `now`: rolls the window over
    /// first when due, adds one request and `tokens`, updates the drain level
    /// and logs any transition. Returns the resulting level.
    pub fn record(&self, key_id: Uuid, tokens: u64, now: SystemTime) -> Level {
        let now_ts = to_timestamp(now);
        let mut inner = self.lock();
        inner.roll(key_id, now_ts);
        let (rpm, tpm) = inner.caps(key_id);
        let (prev, next_level, calls, total_tokens) = match inner.keys.get_mut(&key_id) {
            Some(state) => {
                state.calls = state.calls.saturating_add(1);
                state.tokens = state.tokens.saturating_add(tokens);
                let next = level_for(rpm, tpm, state.calls, state.tokens);
                let prev = state.level;
                state.level = next;
                (prev, next, state.calls, state.tokens)
            }
            None => return Level::Healthy,
        };
        if next_level > prev {
            let kind = if next_level == Level::Exhausted {
                EventKind::Exhausted
            } else {
                EventKind::DrainStarted
            };
            inner.push_event(key_id, kind, now_ts, calls, total_tokens);
        }
        next_level
    }

    /// Rolls over every key whose reset instant is at or before `now` and
    /// returns the ids whose window actually rolled (prior usage or drain
    /// state), sorted by id. The reset scheduler polls this every minute.
    pub fn reset_due(&self, now: SystemTime) -> Vec<Uuid> {
        let now_ts = to_timestamp(now);
        let mut inner = self.lock();
        let mut due: Vec<Uuid> = inner
            .keys
            .iter()
            .filter(|(_, state)| now_ts >= state.reset_at)
            .map(|(id, _)| *id)
            .collect();
        due.sort();
        let mut rolled = Vec::new();
        for key_id in due {
            let active = inner.keys.get(&key_id).is_some_and(|state| {
                state.calls > 0 || state.tokens > 0 || state.level != Level::Healthy
            });
            inner.roll(key_id, now_ts);
            if active {
                rolled.push(key_id);
            }
        }
        rolled
    }

    /// Snapshot of one key's quota state at `now` (rolls over if due).
    pub fn status(&self, key_id: Uuid, now: SystemTime) -> Option<KeyStatus> {
        let now_ts = to_timestamp(now);
        let mut inner = self.lock();
        inner.roll(key_id, now_ts);
        let (rpm, tpm) = inner.caps(key_id);
        let state = inner.keys.get(&key_id)?;
        Some(KeyStatus {
            key_id,
            calls: state.calls,
            tokens: state.tokens,
            rpm,
            tpm,
            level: state.level,
            reset_at: state.reset_at,
        })
    }

    /// Snapshot of the bounded event log, oldest first.
    pub fn events(&self) -> Vec<Event> {
        self.lock().events.iter().cloned().collect()
    }

    /// Events recorded for one key, oldest first.
    pub fn events_for(&self, key_id: Uuid) -> Vec<Event> {
        self.lock()
            .events
            .iter()
            .filter(|event| event.key_id == key_id)
            .cloned()
            .collect()
    }
}

/// Selects the enabled key with the lowest quota pressure for `provider_id`
/// that is [`Level::Healthy`] at `now`. Returns [`Pick::Keyless`] when the
/// provider has no enabled keys (local providers) and [`Pick::AllDraining`]
/// when every enabled key is draining or exhausted.
pub fn pick<'a>(
    keys: &'a [MaskedKey],
    provider_id: Uuid,
    tracker: &Tracker,
    now: SystemTime,
) -> Pick<'a> {
    let enabled: Vec<&MaskedKey> = keys
        .iter()
        .filter(|key| key.provider_id == provider_id && key.enabled)
        .collect();
    if enabled.is_empty() {
        return Pick::Keyless;
    }
    let now_ts = to_timestamp(now);
    let mut inner = tracker.lock();
    let mut best: Option<(&'a MaskedKey, u64)> = None;
    let mut draining = false;
    for key in enabled {
        let (level, press) = inner.candidate_state(key.id, now_ts);
        match level {
            Level::Healthy => {
                let better = match best {
                    Some((_, best_press)) => press < best_press,
                    None => true,
                };
                if better {
                    best = Some((key, press));
                }
            }
            Level::Draining | Level::Exhausted => draining = true,
        }
    }
    match best {
        Some((key, _)) => Pick::Key(key),
        None if draining => Pick::AllDraining,
        None => Pick::Keyless,
    }
}

/// Drain level implied by usage against `rpm`/`tpm` caps (0 = unlimited).
fn level_for(rpm: u32, tpm: u64, calls: u32, tokens: u64) -> Level {
    let rpm_cap = u64::from(rpm);
    let calls = u64::from(calls);
    let exhausted = (rpm_cap > 0 && calls >= rpm_cap) || (tpm > 0 && tokens >= tpm);
    if exhausted {
        return Level::Exhausted;
    }
    let near = (rpm_cap > 0
        && calls.saturating_mul(THRESHOLD_DEN) >= rpm_cap.saturating_mul(THRESHOLD_NUM))
        || (tpm > 0 && tokens.saturating_mul(THRESHOLD_DEN) >= tpm.saturating_mul(THRESHOLD_NUM));
    if near {
        Level::Draining
    } else {
        Level::Healthy
    }
}

/// Fixed-point (ppm) utilization of the tighter capped dimension; 0 when
/// neither dimension is capped.
fn pressure(rpm: u32, tpm: u64, calls: u32, tokens: u64) -> u64 {
    let by_rpm = u64::from(calls)
        .saturating_mul(PRESSURE_SCALE)
        .checked_div(u64::from(rpm))
        .unwrap_or(0);
    let by_tpm = tokens
        .saturating_mul(PRESSURE_SCALE)
        .checked_div(tpm)
        .unwrap_or(0);
    by_rpm.max(by_tpm)
}

fn to_timestamp(now: SystemTime) -> Timestamp {
    Timestamp::try_from(now).unwrap_or(Timestamp::UNIX_EPOCH)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    /// 2026-03-10T18:00:00Z = 23:30 Asia/Kolkata.
    const T0: u64 = 1_773_165_600;

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn key(id: Uuid, label: &str) -> MaskedKey {
        MaskedKey {
            id,
            tenant_id: Uuid::from_u128(1),
            provider_id: Uuid::from_u128(7),
            label: label.to_owned(),
            masked: "****1111".to_owned(),
            enabled: true,
        }
    }

    fn rule(rpm: u32, tpm: u64, hour: u8, tz: &str) -> KeyRule {
        KeyRule {
            rpm,
            tpm,
            hour,
            tz: tz.to_owned(),
        }
    }

    fn tracker_with(entries: Vec<(Uuid, KeyRule)>) -> Result<Tracker, Error> {
        Tracker::new(Config {
            default: KeyRule::default(),
            keys: entries.into_iter().collect(),
        })
    }

    #[test]
    fn drain_at_eighty_percent_shifts_selection() -> Result<(), Box<dyn std::error::Error>> {
        let a = Uuid::from_u128(11);
        let b = Uuid::from_u128(12);
        let provider = Uuid::from_u128(7);
        let keys = vec![key(a, "a"), key(b, "b")];
        let tracker = tracker_with(vec![
            (a, rule(0, 1000, 0, "UTC")),
            (b, rule(0, 1000, 0, "UTC")),
        ])?;

        // a at 40%, b at 50%: a has the lower pressure and wins selection.
        assert_eq!(tracker.record(a, 400, at(T0)), Level::Healthy);
        assert_eq!(tracker.record(b, 500, at(T0)), Level::Healthy);
        assert!(matches!(pick(&keys, provider, &tracker, at(T0)), Pick::Key(k) if k.id == a));

        // Just below the threshold (799/1000) a is still Healthy.
        assert_eq!(tracker.record(a, 399, at(T0)), Level::Healthy);
        // One more token crosses 80%: a drains and selection shifts to b
        // even though b carries more pressure.
        assert_eq!(tracker.record(a, 1, at(T0)), Level::Draining);
        assert!(matches!(pick(&keys, provider, &tracker, at(T0)), Pick::Key(k) if k.id == b));

        // 100% marks a Exhausted; b is still selectable.
        assert_eq!(tracker.record(a, 200, at(T0)), Level::Exhausted);
        assert!(matches!(pick(&keys, provider, &tracker, at(T0)), Pick::Key(k) if k.id == b));
        let kinds: Vec<EventKind> = tracker.events_for(a).iter().map(|e| e.kind).collect();
        assert_eq!(kinds, vec![EventKind::DrainStarted, EventKind::Exhausted]);
        Ok(())
    }

    #[test]
    fn exhausted_and_disabled_keys_are_never_selected() -> Result<(), Box<dyn std::error::Error>> {
        let a = Uuid::from_u128(21);
        let provider = Uuid::from_u128(7);
        let keys = vec![key(a, "a")];
        let tracker = tracker_with(vec![(a, rule(2, 0, 0, "UTC"))])?;
        assert_eq!(tracker.record(a, 0, at(T0)), Level::Healthy);
        assert!(matches!(pick(&keys, provider, &tracker, at(T0)), Pick::Key(k) if k.id == a));
        assert_eq!(tracker.record(a, 0, at(T0)), Level::Exhausted);
        assert_eq!(pick(&keys, provider, &tracker, at(T0)), Pick::AllDraining);

        // Different provider or no enabled keys -> Keyless (local provider).
        assert_eq!(
            pick(&keys, Uuid::from_u128(8), &tracker, at(T0)),
            Pick::Keyless
        );
        let mut disabled = key(a, "a");
        disabled.enabled = false;
        assert_eq!(pick(&[disabled], provider, &tracker, at(T0)), Pick::Keyless);
        Ok(())
    }

    #[test]
    fn reset_scheduler_reenables_at_local_reset_hour() -> Result<(), Box<dyn std::error::Error>> {
        let a = Uuid::from_u128(31);
        let provider = Uuid::from_u128(7);
        let keys = vec![key(a, "a")];
        let tracker = tracker_with(vec![(a, rule(2, 0, 0, "Asia/Kolkata"))])?;

        assert_eq!(tracker.record(a, 0, at(T0)), Level::Healthy);
        assert_eq!(tracker.record(a, 0, at(T0)), Level::Exhausted);
        assert_eq!(pick(&keys, provider, &tracker, at(T0)), Pick::AllDraining);

        // 23:30 IST -> reset at 00:00 IST = 18:30 UTC.
        let status = tracker.status(a, at(T0));
        assert_eq!(
            status.as_ref().map(|s| s.reset_at),
            Some("2026-03-10T18:30:00Z".parse::<Timestamp>()?)
        );

        // 18:29 UTC (23:59 IST): not due yet.
        assert!(tracker.reset_due(at(T0 + 29 * 60)).is_empty());
        assert_eq!(
            pick(&keys, provider, &tracker, at(T0 + 29 * 60)),
            Pick::AllDraining
        );

        // 18:35 UTC (00:05 IST next day): scheduler sweep re-enables the key.
        let rolled = tracker.reset_due(at(T0 + 35 * 60));
        assert_eq!(rolled, vec![a]);
        let after = tracker.status(a, at(T0 + 35 * 60));
        let Some(after) = after else {
            return Err("status missing after reset".into());
        };
        assert_eq!(after.level, Level::Healthy);
        assert_eq!((after.calls, after.tokens), (0, 0));
        assert_eq!(after.reset_at, "2026-03-11T18:30:00Z".parse::<Timestamp>()?);
        assert!(matches!(
            pick(&keys, provider, &tracker, at(T0 + 35 * 60)),
            Pick::Key(k) if k.id == a
        ));

        // Timezone aware: the same instant under UTC resets at 00:00 UTC.
        let utc = tracker_with(vec![(a, rule(2, 0, 0, "UTC"))])?;
        utc.record(a, 0, at(T0));
        utc.record(a, 0, at(T0));
        assert_eq!(
            utc.status(a, at(T0)).map(|s| s.reset_at),
            Some("2026-03-11T00:00:00Z".parse::<Timestamp>()?)
        );
        assert!(utc.reset_due(at(T0 + 35 * 60)).is_empty());
        assert_eq!(utc.reset_due(at(T0 + 6 * 3_600)), vec![a]);

        let kinds: Vec<EventKind> = tracker.events_for(a).iter().map(|e| e.kind).collect();
        assert_eq!(kinds, vec![EventKind::Exhausted, EventKind::Reset]);
        Ok(())
    }

    #[test]
    fn record_rolls_over_window_lazily() -> Result<(), Box<dyn std::error::Error>> {
        let a = Uuid::from_u128(41);
        let tracker = tracker_with(vec![(a, rule(2, 0, 0, "Asia/Kolkata"))])?;
        tracker.record(a, 0, at(T0));
        assert_eq!(tracker.record(a, 0, at(T0)), Level::Exhausted);
        // No scheduler sweep: recording after the reset instant rolls first.
        let later = at(T0 + 40 * 60);
        assert_eq!(tracker.record(a, 0, later), Level::Healthy);
        let status = tracker.status(a, later);
        let Some(status) = status else {
            return Err("status missing".into());
        };
        assert_eq!((status.calls, status.level), (1, Level::Healthy));
        let kinds: Vec<EventKind> = tracker.events_for(a).iter().map(|e| e.kind).collect();
        assert_eq!(kinds, vec![EventKind::Exhausted, EventKind::Reset]);
        Ok(())
    }

    #[test]
    fn invalid_rule_is_rejected() {
        let a = Uuid::from_u128(51);
        let bad_tz = Tracker::new(Config {
            default: KeyRule::default(),
            keys: [(a, rule(1, 0, 0, "Mars/Olympus"))].into_iter().collect(),
        });
        assert_eq!(bad_tz.err(), Some(Error::InvalidTimezone));
        let bad_hour = Tracker::new(Config {
            default: KeyRule::default(),
            keys: [(a, rule(1, 0, 24, "UTC"))].into_iter().collect(),
        });
        assert_eq!(bad_hour.err(), Some(Error::InvalidHour));
        let bad_default = Tracker::new(Config {
            default: rule(0, 0, 0, "Not/AZone"),
            keys: HashMap::new(),
        });
        assert_eq!(bad_default.err(), Some(Error::InvalidTimezone));
    }

    #[test]
    fn event_log_is_bounded() -> Result<(), Box<dyn std::error::Error>> {
        let a = Uuid::from_u128(61);
        let tracker = tracker_with(vec![(a, rule(2, 0, 0, "UTC"))])?;
        for day in 0..200u64 {
            let now = at(T0 + day * 86_400);
            tracker.record(a, 0, now);
            tracker.record(a, 0, now);
        }
        assert_eq!(tracker.events().len(), EVENT_LOG_CAPACITY);
        assert_eq!(tracker.events_for(a).len(), EVENT_LOG_CAPACITY);
        Ok(())
    }
}
