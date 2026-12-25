//! Latency watchdog (T-015 stub → T-052): rolling speech→speech p95 with a
//! pass-through degradation state, `WatchdogEvent` log and Health API status.
//!
//! The watchdog stays in [`State::Normal`] until the rolling p95 exceeds the
//! configured budget continuously for the sustain window (default 3 s for
//! 2 min), then enters [`State::PassThrough`]: the agent degrades to
//! message-taking with minimal turns until the rolling p95 returns within
//! budget. Time is passed explicitly to [`Watchdog::record_at`] so the state
//! machine is deterministic and unit testable; [`Watchdog::record`] uses
//! `Instant::now()` for the live path.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use policy::{ModePolicy, TransferMode};
use serde::Serialize;

/// Hard latency budget: p95 above this triggers pass-through mode (T-052).
pub const BUDGET_MS: u64 = 3000;

/// Default rolling window size in samples.
pub const DEFAULT_WINDOW: usize = 100;

/// Default sustained over-budget duration before pass-through engages.
pub const DEFAULT_SUSTAIN_SECS: u64 = 120;

/// Maximum transition events retained in the in-memory event log.
pub const EVENT_LOG_CAPACITY: usize = 256;

/// Minimal-turns instruction appended to the mode prompt while pass-through
/// is active (latency-budget §Watchdog: message-taking, no long generation).
pub const PASS_THROUGH_INSTRUCTION: &str = "Latency pass-through is active: keep every reply to one short sentence, take the caller's name and message, and end the call without offering a transfer or callback.";

/// Watchdog configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Rolling p95 budget in milliseconds (default [`BUDGET_MS`]).
    pub budget_ms: u64,
    /// Rolling window capacity in samples (minimum 1).
    pub window: usize,
    /// Continuous over-budget duration before pass-through engages.
    pub sustain: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            budget_ms: BUDGET_MS,
            window: DEFAULT_WINDOW,
            sustain: Duration::from_secs(DEFAULT_SUSTAIN_SECS),
        }
    }
}

/// Watchdog degradation state surfaced on the Health API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Normal operation: no latency degradation.
    Normal,
    /// Rolling p95 stayed over budget for the sustain window; the agent
    /// degrades to message-taking with minimal turns.
    PassThrough,
}

impl State {
    /// Stable wire/log name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::PassThrough => "pass_through",
        }
    }
}

/// Transition kinds recorded in the watchdog event log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// Normal → PassThrough after sustained over-budget p95.
    PassThroughEntered,
    /// PassThrough → Normal once the rolling p95 is back within budget.
    PassThroughRecovered,
}

impl EventKind {
    /// Stable wire/log name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PassThroughEntered => "pass_through_entered",
            Self::PassThroughRecovered => "pass_through_recovered",
        }
    }
}

/// One watchdog state-transition event (logged and exposed on Health API).
#[allow(clippy::module_name_repetitions)] // T-052 — ticket-mandated WatchdogEvent name in gateway::watchdog
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WatchdogEvent {
    /// What happened.
    pub kind: EventKind,
    /// Rolling p95 at the transition in milliseconds.
    pub p95_ms: u64,
    /// Budget in milliseconds at the transition.
    pub budget_ms: u64,
    /// Milliseconds since the watchdog was created.
    pub at_ms: u64,
}

/// Snapshot of the watchdog state for the Health API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    /// Current degradation state.
    pub state: State,
    /// Rolling speech→speech p95 in milliseconds, `None` before any sample.
    pub p95_ms: Option<u64>,
    /// Samples currently in the rolling window.
    pub samples: usize,
    /// Configured p95 budget in milliseconds.
    pub budget_ms: u64,
    /// Configured rolling window capacity.
    pub window: usize,
    /// Configured sustain window in milliseconds.
    pub sustain_ms: u64,
    /// Recent transition events, oldest first (bounded log).
    pub events: Vec<WatchdogEvent>,
}

#[derive(Debug, Clone)]
struct Inner {
    epoch: Instant,
    window: VecDeque<u64>,
    capacity: usize,
    over_since: Option<Instant>,
    state: State,
    events: VecDeque<WatchdogEvent>,
}

/// Shared rolling-window watchdog over speech→speech latency samples (ms).
#[derive(Debug, Clone)]
pub struct Watchdog {
    config: Config,
    inner: Arc<Mutex<Inner>>,
}

impl Watchdog {
    /// Creates a watchdog keeping the latest `capacity` samples (minimum 1)
    /// with the default budget, sustain window and event log.
    pub fn new(capacity: usize) -> Self {
        Self::with_config(Config {
            window: capacity,
            ..Config::default()
        })
    }

    /// Creates a watchdog with explicit configuration (window clamped to ≥ 1).
    pub fn with_config(config: Config) -> Self {
        let capacity = config.window.max(1);
        Self {
            config: Config {
                window: capacity,
                ..config
            },
            inner: Arc::new(Mutex::new(Inner {
                epoch: Instant::now(),
                window: VecDeque::with_capacity(capacity),
                capacity,
                over_since: None,
                state: State::Normal,
                events: VecDeque::new(),
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Records one speech→speech sample in ms at `Instant::now()`, returns
    /// the rolling p95 and applies the pass-through state machine.
    pub fn record(&self, sample_ms: u64) -> u64 {
        self.record_at(sample_ms, Instant::now())
    }

    /// Records one speech→speech sample in ms at explicit time `now`,
    /// returns the rolling p95, logs `event = "watchdog_p95"` and logs
    /// `event = "watchdog_event"` on a Normal ↔ PassThrough transition.
    pub fn record_at(&self, sample_ms: u64, now: Instant) -> u64 {
        let mut inner = self.lock();
        if inner.window.len() == inner.capacity {
            inner.window.pop_front();
        }
        inner.window.push_back(sample_ms);
        let p95_ms = p95_of(&inner.window).unwrap_or(sample_ms);
        let over_budget = p95_ms > self.config.budget_ms;
        let samples = inner.window.len();
        let mut transition = None;

        match (inner.state, over_budget) {
            (State::Normal, true) => {
                let since = *inner.over_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= self.config.sustain {
                    inner.state = State::PassThrough;
                    inner.over_since = None;
                    let event = WatchdogEvent {
                        kind: EventKind::PassThroughEntered,
                        p95_ms,
                        budget_ms: self.config.budget_ms,
                        at_ms: elapsed_ms(now, inner.epoch),
                    };
                    push_event(&mut inner.events, event);
                    transition = Some(event);
                }
            }
            (State::Normal, false) => {
                inner.over_since = None;
            }
            (State::PassThrough, false) => {
                inner.state = State::Normal;
                inner.over_since = None;
                let event = WatchdogEvent {
                    kind: EventKind::PassThroughRecovered,
                    p95_ms,
                    budget_ms: self.config.budget_ms,
                    at_ms: elapsed_ms(now, inner.epoch),
                };
                push_event(&mut inner.events, event);
                transition = Some(event);
            }
            (State::PassThrough, true) => {}
        }

        let state = inner.state;
        drop(inner);

        tracing::info!(
            event = "watchdog_p95",
            metric = "speech_to_speech_p95_ms",
            p95_ms,
            samples,
            budget_ms = self.config.budget_ms,
            over_budget,
            state = state.as_str(),
            "latency watchdog p95"
        );
        if let Some(event) = transition {
            let message = match event.kind {
                EventKind::PassThroughEntered => "watchdog entered pass-through mode",
                EventKind::PassThroughRecovered => "watchdog recovered from pass-through mode",
            };
            tracing::warn!(
                event = "watchdog_event",
                kind = event.kind.as_str(),
                p95_ms = event.p95_ms,
                budget_ms = event.budget_ms,
                at_ms = event.at_ms,
                state = state.as_str(),
                "{}",
                message
            );
        }
        p95_ms
    }

    /// Rolling p95 (nearest-rank) over the current window, `None` when empty.
    pub fn p95(&self) -> Option<u64> {
        let inner = self.lock();
        p95_of(&inner.window)
    }

    /// Number of samples currently in the rolling window.
    pub fn samples(&self) -> usize {
        self.lock().window.len()
    }

    /// Current watchdog state.
    pub fn state(&self) -> State {
        self.lock().state
    }

    /// Whether pass-through degradation is currently active.
    pub fn is_pass_through(&self) -> bool {
        self.state() == State::PassThrough
    }

    /// Snapshot of state, rolling p95, configuration and event log for the
    /// Health API.
    pub fn status(&self) -> Status {
        let inner = self.lock();
        Status {
            state: inner.state,
            p95_ms: p95_of(&inner.window),
            samples: inner.window.len(),
            budget_ms: self.config.budget_ms,
            window: self.config.window,
            sustain_ms: u64::try_from(self.config.sustain.as_millis()).unwrap_or(u64::MAX),
            events: inner.events.iter().copied().collect(),
        }
    }

    /// Applies the pass-through degradation to a mode policy: while active
    /// the agent is message-only (no transfer, no callback scheduling) with
    /// minimal turns; otherwise returns `base` unchanged.
    pub fn effective_policy(&self, base: &ModePolicy) -> ModePolicy {
        let mut policy = base.clone();
        if self.is_pass_through() {
            policy.transfer = TransferMode::Never;
            policy.take_message = true;
            policy.schedule_callback = false;
        }
        policy
    }

    /// Appends [`PASS_THROUGH_INSTRUCTION`] to the mode prompt while
    /// pass-through is active; otherwise returns `prompt` unchanged.
    pub fn apply_prompt(&self, prompt: &str) -> String {
        if !self.is_pass_through() || prompt.contains(PASS_THROUGH_INSTRUCTION) {
            return prompt.to_owned();
        }
        format!("{prompt}\n\n{PASS_THROUGH_INSTRUCTION}")
    }
}

fn p95_of(window: &VecDeque<u64>) -> Option<u64> {
    let n = window.len();
    if n == 0 {
        return None;
    }
    let mut sorted: Vec<u64> = window.iter().copied().collect();
    sorted.sort_unstable();
    let rank = (95 * n).div_ceil(100).max(1);
    sorted.get(rank - 1).copied()
}

fn elapsed_ms(now: Instant, epoch: Instant) -> u64 {
    u64::try_from(now.saturating_duration_since(epoch).as_millis()).unwrap_or(u64::MAX)
}

fn push_event(events: &mut VecDeque<WatchdogEvent>, event: WatchdogEvent) {
    if events.len() >= EVENT_LOG_CAPACITY {
        events.pop_front();
    }
    events.push_back(event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_log::{capture_logs, captured_text};
    use policy::DetailSharing;

    fn sample_policy() -> ModePolicy {
        ModePolicy {
            detail_sharing: DetailSharing::Full,
            transfer: TransferMode::OwnerApproval,
            take_message: false,
            schedule_callback: true,
            caller_memory_depth: 2,
        }
    }

    #[test]
    fn empty_window_has_no_p95() {
        let watchdog = Watchdog::new(DEFAULT_WINDOW);
        assert_eq!(watchdog.p95(), None);
        assert_eq!(watchdog.samples(), 0);
        assert_eq!(watchdog.state(), State::Normal);
    }

    #[test]
    fn p95_uses_nearest_rank() {
        let watchdog = Watchdog::new(100);
        for sample in 1..=100 {
            let _ = watchdog.record(sample);
        }
        assert_eq!(watchdog.p95(), Some(95));

        let four = Watchdog::new(4);
        for sample in [10, 40, 30, 20] {
            let _ = four.record(sample);
        }
        assert_eq!(four.p95(), Some(40));

        let one = Watchdog::new(10);
        let _ = one.record(1234);
        assert_eq!(one.p95(), Some(1234));
    }

    #[test]
    fn window_rolls_out_oldest_samples() {
        let watchdog = Watchdog::new(3);
        for sample in [10, 20, 30, 40] {
            let _ = watchdog.record(sample);
        }
        assert_eq!(watchdog.samples(), 3);
        // Window holds [20, 30, 40]; the LPT sample 40 is p95.
        assert_eq!(watchdog.p95(), Some(40));
        // The rolled-out 10 no longer contributes.
        let tiny = Watchdog::new(3);
        for sample in [1000, 10, 10, 10] {
            let _ = tiny.record(sample);
        }
        assert_eq!(tiny.p95(), Some(10));
    }

    #[test]
    fn zero_capacity_is_clamped_to_one() {
        let watchdog = Watchdog::new(0);
        let _ = watchdog.record(5);
        let _ = watchdog.record(7);
        assert_eq!(watchdog.samples(), 1);
        assert_eq!(watchdog.p95(), Some(7));
    }

    #[test]
    fn record_logs_p95_metric_and_budget_flag() {
        capture_logs();
        let ok = Watchdog::new(DEFAULT_WINDOW);
        assert_eq!(ok.record(1500), 1500);
        let logs = captured_text();
        let line = logs
            .lines()
            .find(|line| line.contains("\"p95_ms\":1500"))
            .unwrap_or("");
        assert!(line.contains("\"event\":\"watchdog_p95\""), "logs: {logs}");
        assert!(
            line.contains("\"metric\":\"speech_to_speech_p95_ms\""),
            "line: {line}"
        );
        assert!(line.contains("\"budget_ms\":3000"), "line: {line}");
        assert!(line.contains("\"over_budget\":false"), "line: {line}");
        assert!(line.contains("\"state\":\"normal\""), "line: {line}");

        let slow = Watchdog::new(DEFAULT_WINDOW);
        assert_eq!(slow.record(3500), 3500);
        let logs = captured_text();
        let line = logs
            .lines()
            .find(|line| line.contains("\"p95_ms\":3500"))
            .unwrap_or("");
        assert!(line.contains("\"over_budget\":true"), "line: {line}");
    }

    #[test]
    fn sustained_over_budget_enters_pass_through_and_logs_event() {
        capture_logs();
        let watchdog = Watchdog::with_config(Config {
            budget_ms: BUDGET_MS,
            window: 4,
            sustain: Duration::from_secs(120),
        });
        let base = Instant::now();
        let _ = watchdog.record_at(4321, base);
        let _ = watchdog.record_at(4321, base + Duration::from_secs(119));
        assert_eq!(watchdog.state(), State::Normal);

        let _ = watchdog.record_at(4321, base + Duration::from_secs(120));
        assert_eq!(watchdog.state(), State::PassThrough);
        let status = watchdog.status();
        assert_eq!(status.events.len(), 1);
        if let Some(event) = status.events.first() {
            assert_eq!(event.kind, EventKind::PassThroughEntered);
            assert_eq!(event.p95_ms, 4321);
            assert_eq!(event.budget_ms, BUDGET_MS);
        }
        let logs = captured_text();
        let line = logs
            .lines()
            .find(|line| {
                line.contains("\"event\":\"watchdog_event\"") && line.contains("\"p95_ms\":4321")
            })
            .unwrap_or("");
        assert!(
            line.contains("\"kind\":\"pass_through_entered\""),
            "line: {line}"
        );
        assert!(line.contains("\"state\":\"pass_through\""), "line: {line}");
    }

    #[test]
    fn spike_below_sustain_resets_over_since() {
        let watchdog = Watchdog::with_config(Config {
            budget_ms: BUDGET_MS,
            window: 1,
            sustain: Duration::from_secs(120),
        });
        let base = Instant::now();
        let _ = watchdog.record_at(4100, base);
        // Healthy sample resets the over-budget clock.
        let _ = watchdog.record_at(900, base + Duration::from_secs(60));
        // Over budget again for less than the full sustain window from the reset.
        let _ = watchdog.record_at(4100, base + Duration::from_secs(90));
        let _ = watchdog.record_at(4100, base + Duration::from_secs(150));
        assert_eq!(watchdog.state(), State::Normal);
        assert!(watchdog.status().events.is_empty());

        // Reaching sustain from the reset enters pass-through.
        let _ = watchdog.record_at(4100, base + Duration::from_secs(210));
        assert_eq!(watchdog.state(), State::PassThrough);
    }

    #[test]
    fn recovery_requires_rolling_p95_within_budget() {
        capture_logs();
        let watchdog = Watchdog::with_config(Config {
            budget_ms: BUDGET_MS,
            window: 2,
            sustain: Duration::from_secs(120),
        });
        let base = Instant::now();
        let _ = watchdog.record_at(4500, base);
        let _ = watchdog.record_at(4500, base + Duration::from_secs(120));
        assert_eq!(watchdog.state(), State::PassThrough);

        // Window [4500, 1200] still has p95 4500; stay in pass-through.
        let _ = watchdog.record_at(1200, base + Duration::from_secs(130));
        assert_eq!(watchdog.state(), State::PassThrough);
        // Window [1200, 1200] is within budget; recover.
        let _ = watchdog.record_at(1200, base + Duration::from_secs(140));
        assert_eq!(watchdog.state(), State::Normal);

        let status = watchdog.status();
        assert_eq!(status.events.len(), 2);
        if let Some(event) = status.events.get(1) {
            assert_eq!(event.kind, EventKind::PassThroughRecovered);
            assert_eq!(event.p95_ms, 1200);
        }
        let logs = captured_text();
        let line = logs
            .lines()
            .find(|line| {
                line.contains("\"event\":\"watchdog_event\"")
                    && line.contains("\"kind\":\"pass_through_recovered\"")
            })
            .unwrap_or("");
        assert!(line.contains("\"state\":\"normal\""), "line: {line}");
    }

    #[test]
    fn pass_through_degrades_policy_and_prompt_then_restores() {
        let watchdog = Watchdog::with_config(Config {
            budget_ms: BUDGET_MS,
            window: 1,
            sustain: Duration::from_secs(120),
        });
        let base = Instant::now();
        let base_policy = sample_policy();
        let base_prompt = "You are the assistant.";
        assert_eq!(watchdog.effective_policy(&base_policy), base_policy);
        assert_eq!(watchdog.apply_prompt(base_prompt), base_prompt);

        let _ = watchdog.record_at(4700, base);
        let _ = watchdog.record_at(4700, base + Duration::from_secs(120));
        assert!(watchdog.is_pass_through());

        let degraded = watchdog.effective_policy(&base_policy);
        assert_eq!(degraded.transfer, TransferMode::Never);
        assert!(degraded.take_message);
        assert!(!degraded.schedule_callback);
        assert_eq!(degraded.detail_sharing, base_policy.detail_sharing);
        assert_eq!(
            degraded.caller_memory_depth,
            base_policy.caller_memory_depth
        );
        let degraded_prompt = watchdog.apply_prompt(base_prompt);
        assert!(degraded_prompt.starts_with(base_prompt));
        assert!(degraded_prompt.ends_with(PASS_THROUGH_INSTRUCTION));
        // Idempotent when applied again to an already-degraded prompt.
        assert_eq!(watchdog.apply_prompt(&degraded_prompt), degraded_prompt);

        let _ = watchdog.record_at(1000, base + Duration::from_secs(130));
        assert_eq!(watchdog.state(), State::Normal);
        assert_eq!(watchdog.effective_policy(&base_policy), base_policy);
        assert_eq!(watchdog.apply_prompt(base_prompt), base_prompt);
    }

    #[test]
    fn event_log_is_bounded() {
        let watchdog = Watchdog::with_config(Config {
            budget_ms: BUDGET_MS,
            window: 1,
            sustain: Duration::ZERO,
        });
        let base = Instant::now();
        // Each pair enters and recovers, producing 2 events per pair.
        for step in 0..(EVENT_LOG_CAPACITY / 2 + 5) {
            let at = base + Duration::from_secs(u64::try_from(step * 2).unwrap_or(0));
            let _ = watchdog.record_at(4800, at);
            let _ = watchdog.record_at(1000, at + Duration::from_secs(1));
        }
        let status = watchdog.status();
        assert_eq!(status.events.len(), EVENT_LOG_CAPACITY);
        assert_eq!(status.state, State::Normal);
    }
}
