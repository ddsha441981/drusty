//! Per-provider circuit breaker (T-019): Closed → Open → HalfOpen.
//!
//! Failure threshold and cooldown come from [`Config`] (wired into gateway
//! config later). State transitions emit a tracing event and are recorded in
//! a bounded in-memory event log for the Health page. Time is always passed
//! in explicitly (`now`) so the state machine is deterministic and unit
//! testable; `HealthFilter::allows` uses `Instant::now()` for pool selection.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::pool::HealthFilter;

/// Maximum breaker events retained in memory (bounded log).
pub const EVENT_LOG_CAPACITY: usize = 256;

/// Breaker configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Consecutive failures that open the breaker.
    pub failure_threshold: u32,
    /// How long an open breaker stays open before admitting a probe.
    pub cooldown: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            failure_threshold: 3,
            cooldown: Duration::from_secs(30),
        }
    }
}

/// Per-provider breaker state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Normal traffic allowed.
    Closed,
    /// Traffic skipped until the instant passes.
    Open {
        /// When the cooldown expires.
        until: Instant,
    },
    /// Cooldown elapsed; one probe request is allowed.
    HalfOpen,
}

/// Transition kinds recorded in the event log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// Closed → Open after reaching the failure threshold.
    Opened,
    /// Open → HalfOpen when a probe is admitted.
    ProbeStarted,
    /// HalfOpen → Closed after a successful probe.
    Closed,
    /// HalfOpen → Open after a failed probe.
    Reopened,
}

impl EventKind {
    /// Stable wire/log name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Opened => "opened",
            Self::ProbeStarted => "probe_started",
            Self::Closed => "closed",
            Self::Reopened => "reopened",
        }
    }
}

/// One breaker transition event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Provider the transition belongs to.
    pub provider_id: Uuid,
    /// What happened.
    pub kind: EventKind,
    /// When it happened.
    pub at: Instant,
}

/// Snapshot of one provider's breaker state (Health page surface stub).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// Provider id.
    pub provider_id: Uuid,
    /// Current breaker state.
    pub state: State,
    /// Failures counted since the last success/close.
    pub consecutive_failures: u32,
    /// Whether a half-open probe is currently in flight.
    pub probe_in_flight: bool,
}

#[derive(Debug, Clone)]
struct Entry {
    state: State,
    failures: u32,
    probe_in_flight: bool,
}

impl Default for Entry {
    fn default() -> Self {
        Self {
            state: State::Closed,
            failures: 0,
            probe_in_flight: false,
        }
    }
}

struct Inner {
    entries: HashMap<Uuid, Entry>,
    events: VecDeque<Event>,
}

/// Per-provider circuit breaker with bounded event history.
pub struct Breaker {
    config: Config,
    inner: Mutex<Inner>,
}

impl Breaker {
    /// Creates a breaker with the given configuration.
    pub fn new(config: Config) -> Self {
        let config = Config {
            failure_threshold: config.failure_threshold.max(1),
            ..config
        };
        Self {
            config,
            inner: Mutex::new(Inner {
                entries: HashMap::new(),
                events: VecDeque::new(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn open_until(&self, now: Instant) -> State {
        State::Open {
            until: now.checked_add(self.config.cooldown).unwrap_or(now),
        }
    }

    fn push_event(&self, inner: &mut Inner, provider_id: Uuid, kind: EventKind, at: Instant) {
        if inner.events.len() >= EVENT_LOG_CAPACITY {
            inner.events.pop_front();
        }
        inner.events.push_back(Event {
            provider_id,
            kind,
            at,
        });
        tracing::info!(
            event = "breaker_transition",
            provider_id = %provider_id,
            transition = kind.as_str(),
            "circuit breaker state changed"
        );
    }

    /// Returns whether a request to `provider_id` may proceed at `now`.
    pub fn allow_at(&self, provider_id: Uuid, now: Instant) -> bool {
        let mut inner = self.lock();
        let Some(entry) = inner.entries.get_mut(&provider_id) else {
            return true;
        };
        match entry.state {
            State::Closed => true,
            State::Open { until } if now < until => false,
            State::Open { .. } => {
                entry.state = State::HalfOpen;
                entry.probe_in_flight = true;
                self.push_event(&mut inner, provider_id, EventKind::ProbeStarted, now);
                true
            }
            State::HalfOpen => {
                if entry.probe_in_flight {
                    false
                } else {
                    entry.probe_in_flight = true;
                    true
                }
            }
        }
    }

    /// Records a successful request; closes a half-open breaker.
    pub fn record_success_at(&self, provider_id: Uuid, now: Instant) {
        let mut inner = self.lock();
        let Some(entry) = inner.entries.get_mut(&provider_id) else {
            return;
        };
        match entry.state {
            State::Closed => entry.failures = 0,
            State::HalfOpen => {
                entry.state = State::Closed;
                entry.failures = 0;
                entry.probe_in_flight = false;
                self.push_event(&mut inner, provider_id, EventKind::Closed, now);
            }
            State::Open { .. } => {}
        }
    }

    /// Records a failed request; opens the breaker at the threshold or
    /// re-opens it when a half-open probe fails.
    pub fn record_failure_at(&self, provider_id: Uuid, now: Instant) {
        let threshold = self.config.failure_threshold;
        let next_open = self.open_until(now);
        let mut inner = self.lock();
        let entry = inner.entries.entry(provider_id).or_default();
        match entry.state {
            State::Closed => {
                entry.failures = entry.failures.saturating_add(1);
                if entry.failures >= threshold {
                    entry.state = next_open;
                    self.push_event(&mut inner, provider_id, EventKind::Opened, now);
                }
            }
            State::HalfOpen => {
                entry.failures = entry.failures.saturating_add(1);
                entry.probe_in_flight = false;
                entry.state = next_open;
                self.push_event(&mut inner, provider_id, EventKind::Reopened, now);
            }
            State::Open { .. } => {}
        }
    }

    /// Current state for one provider (defaults to `Closed`).
    pub fn state_of(&self, provider_id: Uuid) -> State {
        self.lock()
            .entries
            .get(&provider_id)
            .map_or(State::Closed, |entry| entry.state)
    }

    /// Snapshot of every provider the breaker has observed, sorted by id.
    pub fn statuses(&self) -> Vec<Status> {
        let inner = self.lock();
        let mut out: Vec<Status> = inner
            .entries
            .iter()
            .map(|(provider_id, entry)| Status {
                provider_id: *provider_id,
                state: entry.state,
                consecutive_failures: entry.failures,
                probe_in_flight: entry.probe_in_flight,
            })
            .collect();
        out.sort_by_key(|status| status.provider_id);
        out
    }

    /// Recent breaker events in chronological order (oldest first).
    pub fn events(&self) -> Vec<Event> {
        self.lock().events.iter().cloned().collect()
    }

    /// Recent breaker events for one provider in chronological order.
    pub fn events_for(&self, provider_id: Uuid) -> Vec<Event> {
        self.lock()
            .events
            .iter()
            .filter(|event| event.provider_id == provider_id)
            .cloned()
            .collect()
    }
}

impl HealthFilter for Breaker {
    fn allows(&self, provider_id: Uuid) -> bool {
        self.allow_at(provider_id, Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn breaker(threshold: u32, cooldown_secs: u64) -> Breaker {
        Breaker::new(Config {
            failure_threshold: threshold,
            cooldown: Duration::from_secs(cooldown_secs),
        })
    }

    #[test]
    fn breaker_state_transitions_threshold_cooldown_and_probe() {
        let breaker = breaker(2, 30);
        let provider = id(1);
        let t0 = Instant::now();
        let after_cooldown = t0 + Duration::from_secs(30);

        assert!(breaker.allow_at(provider, t0));
        breaker.record_failure_at(provider, t0);
        assert_eq!(breaker.state_of(provider), State::Closed);
        assert!(breaker.allow_at(provider, t0));

        breaker.record_failure_at(provider, t0);
        assert!(matches!(
            breaker.state_of(provider),
            State::Open { until } if until == after_cooldown
        ));
        assert!(!breaker.allow_at(provider, t0 + Duration::from_secs(29)));
        assert!(breaker.allow_at(provider, after_cooldown));
        assert_eq!(breaker.state_of(provider), State::HalfOpen);
        assert!(!breaker.allow_at(provider, after_cooldown), "single probe");

        breaker.record_success_at(provider, after_cooldown);
        assert_eq!(breaker.state_of(provider), State::Closed);
        assert!(breaker.allow_at(provider, after_cooldown));
        let kinds: Vec<EventKind> = breaker.events().iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            vec![
                EventKind::Opened,
                EventKind::ProbeStarted,
                EventKind::Closed
            ]
        );
    }

    #[test]
    fn breaker_half_open_probe_failure_reopens_for_full_cooldown() {
        let breaker = breaker(1, 10);
        let provider = id(2);
        let t0 = Instant::now();
        breaker.record_failure_at(provider, t0);
        let probe_at = t0 + Duration::from_secs(10);
        assert!(breaker.allow_at(provider, probe_at));
        assert_eq!(breaker.state_of(provider), State::HalfOpen);

        let fail_at = probe_at + Duration::from_secs(1);
        breaker.record_failure_at(provider, fail_at);
        assert!(matches!(
            breaker.state_of(provider),
            State::Open { until } if until == fail_at + Duration::from_secs(10)
        ));
        assert!(!breaker.allow_at(provider, fail_at + Duration::from_secs(9)));
        assert!(breaker.allow_at(provider, fail_at + Duration::from_secs(10)));

        let kinds: Vec<EventKind> = breaker.events().iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            vec![
                EventKind::Opened,
                EventKind::ProbeStarted,
                EventKind::Reopened,
                EventKind::ProbeStarted
            ]
        );
    }

    #[test]
    fn breaker_success_resets_closed_failures_and_open_ignores_success() {
        let breaker = breaker(3, 5);
        let provider = id(3);
        let t0 = Instant::now();
        breaker.record_failure_at(provider, t0);
        breaker.record_failure_at(provider, t0);
        breaker.record_success_at(provider, t0);
        breaker.record_failure_at(provider, t0);
        breaker.record_failure_at(provider, t0);
        assert_eq!(breaker.state_of(provider), State::Closed);

        breaker.record_failure_at(provider, t0);
        assert!(matches!(breaker.state_of(provider), State::Open { .. }));
        breaker.record_success_at(provider, t0);
        assert!(matches!(breaker.state_of(provider), State::Open { .. }));
        assert_eq!(
            breaker.statuses().first().map(|s| s.consecutive_failures),
            Some(3)
        );
    }

    #[test]
    fn breaker_events_are_bounded_and_queryable_per_provider() {
        let breaker = breaker(1, 1);
        let first = id(10);
        let second = id(11);
        let t0 = Instant::now();
        breaker.record_failure_at(first, t0);
        let steps = u64::try_from(EVENT_LOG_CAPACITY).unwrap_or(256);
        let mut now = t0;
        for step in 1..=steps {
            now = t0 + Duration::from_secs(step * 3);
            assert!(breaker.allow_at(first, now));
            breaker.record_success_at(first, now);
            breaker.record_failure_at(first, now);
        }
        breaker.record_failure_at(second, now);
        let events = breaker.events();
        assert_eq!(events.len(), EVENT_LOG_CAPACITY);
        assert!(events.windows(2).all(|pair| pair[0].at <= pair[1].at));
        assert!(!breaker.events_for(first).is_empty());
        assert!(breaker
            .events_for(first)
            .iter()
            .all(|event| event.provider_id == first));
        let statuses = breaker.statuses();
        assert_eq!(statuses.len(), 2);
        assert!(statuses[0].provider_id < statuses[1].provider_id);
    }
}
