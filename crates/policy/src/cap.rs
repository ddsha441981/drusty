//! Per-call duration caps with a graceful wrap (T-076; ADR-016,
//! references/security-privacy.md §1).
//!
//! [`DurationCapConfig`] resolves the default 5-minute cap and a tighter cap
//! for spam-flagged callers. [`DurationGuard`] is driven by the session loop:
//! it wakes at the deadline (`wait_until_due`), applies
//! `Trigger::DurationCapReached` to the [`CallSession`] (any active state ->
//! `Wrapping`, T-076 domain transition), hands back the wrap copy for TTS, and
//! finishes the call with `Trigger::WrapCompleted` (`Wrapping` -> `Ended`).
//! All logic is clock-injected/deterministic (`tokio::time::Instant`), so
//! tests run under a paused clock without sleeping in real time.

use std::time::Duration;

use domain_core::{CallSession, CallState, DomainEvent, StateError, Trigger};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::time::Instant;

use crate::messages::has_raw_digit_run;

/// Default per-call cap in seconds (5 minutes).
pub const DEFAULT_MAX_CALL_SECS: u64 = 300;
/// Default tighter cap for spam-flagged callers in seconds (1 minute).
pub const DEFAULT_SPAM_MAX_CALL_SECS: u64 = 60;
/// Upper bound for a configured per-call cap (24 hours).
pub const MAX_CALL_SECS_LIMIT: u64 = 86_400;
/// Maximum characters accepted for the wrap copy.
pub const MAX_WRAP_MESSAGE_CHARS: usize = 240;
/// Canonical mode slug that selects the tighter spam tier cap.
pub const SPAM_MODE_NAME: &str = "spam";
/// Default graceful Hinglish wrap copy spoken when the cap is reached.
pub const DEFAULT_WRAP_MESSAGE: &str =
    "Ji, is call ka time poora ho gaya hai. Main ab call band kar raha hoon. Dhanyavaad!";

/// Duration-cap configuration for one tenant.
///
/// Strict JSON config: `{ "max_call_secs": 300, "spam_cap_secs": 60,
/// "wrap_message": "..." }`; omitted fields use defaults and unknown keys are
/// rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DurationCapConfig {
    /// Default per-call cap in seconds (spam callers use `spam_cap_secs`).
    pub max_call_secs: u64,
    /// Tighter cap in seconds for spam-flagged callers.
    pub spam_cap_secs: u64,
    /// Graceful wrap message spoken before the call ends.
    pub wrap_message: String,
}

impl Default for DurationCapConfig {
    fn default() -> Self {
        Self {
            max_call_secs: DEFAULT_MAX_CALL_SECS,
            spam_cap_secs: DEFAULT_SPAM_MAX_CALL_SECS,
            wrap_message: DEFAULT_WRAP_MESSAGE.to_owned(),
        }
    }
}

impl DurationCapConfig {
    /// Parses and validates a strict JSON duration-cap config.
    pub fn from_json(value: &Value) -> Result<Self, DurationError> {
        if !value.is_object() {
            return Err(DurationError::InvalidConfigSchema);
        }
        let config: Self = serde_json::from_value(value.clone())
            .map_err(|_| DurationError::InvalidConfigSchema)?;
        config.validate()?;
        Ok(config)
    }

    /// Validates cap ranges and the wrap copy (non-empty, bounded, no raw
    /// phone-number run).
    pub fn validate(&self) -> Result<(), DurationError> {
        if self.max_call_secs == 0 || self.max_call_secs > MAX_CALL_SECS_LIMIT {
            return Err(DurationError::InvalidConfig("max_call_secs"));
        }
        if self.spam_cap_secs == 0 || self.spam_cap_secs > self.max_call_secs {
            return Err(DurationError::InvalidConfig("spam_cap_secs"));
        }
        let wrap = self.wrap_message.trim();
        if wrap.is_empty()
            || wrap.chars().count() > MAX_WRAP_MESSAGE_CHARS
            || has_raw_digit_run(wrap)
        {
            return Err(DurationError::InvalidConfig("wrap_message"));
        }
        Ok(())
    }

    /// True when `mode` names the spam tier (case-insensitive slug match).
    pub fn is_spam_mode(mode: Option<&str>) -> bool {
        mode.is_some_and(|name| name.trim().eq_ignore_ascii_case(SPAM_MODE_NAME))
    }

    /// Effective per-call cap in seconds for `mode`: spam callers get the
    /// tighter cap, every other mode the default cap.
    pub fn cap_secs_for(&self, mode: Option<&str>) -> u64 {
        if Self::is_spam_mode(mode) {
            self.spam_cap_secs
        } else {
            self.max_call_secs
        }
    }

    /// Trimmed wrap copy spoken when the cap fires.
    pub fn wrap_message(&self) -> &str {
        self.wrap_message.trim()
    }
}

/// Typed duration-cap errors; never carries PII.
#[derive(Debug, PartialEq, Eq, Error)]
pub enum DurationError {
    /// Duration-cap config JSON failed the strict schema/type checks.
    #[error("duration cap config does not match schema")]
    InvalidConfigSchema,
    /// Duration-cap config value failed validation.
    #[error("invalid duration cap config: {0}")]
    InvalidConfig(&'static str),
    /// Domain state machine rejected a cap trigger.
    #[error(transparent)]
    State(#[from] StateError),
}

/// Result of checking the duration guard against the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardAction {
    /// Deadline not reached yet; `Some(remaining)` or `None` when disabled.
    Pending(Option<Duration>),
    /// Session entered `Wrapping`; speak this wrap copy, then call
    /// [`DurationGuard::complete_wrap`].
    Wrap {
        /// Graceful wrap message for the TTS stage.
        message: String,
    },
    /// Session was already wrapping (idempotent; do not replay the copy).
    AlreadyWrapping,
    /// Session already ended; no action.
    Ended,
}

/// Per-call duration timer and wrap transition guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurationGuard {
    started: Instant,
    cap: Option<Duration>,
    wrap_message: String,
}

impl DurationGuard {
    /// Creates a guard starting at `started` with `cap_secs` (`0` disables the
    /// cap). Blank wrap copy falls back to [`DEFAULT_WRAP_MESSAGE`].
    pub fn new(cap_secs: u64, wrap_message: impl Into<String>, started: Instant) -> Self {
        let raw = wrap_message.into();
        let trimmed = raw.trim();
        let wrap_message = if trimmed.is_empty() {
            DEFAULT_WRAP_MESSAGE.to_owned()
        } else {
            trimmed.to_owned()
        };
        let cap = (cap_secs > 0).then(|| Duration::from_secs(cap_secs));
        Self {
            started,
            cap,
            wrap_message,
        }
    }

    /// Builds a guard from config for `mode` (spam tier gets its tighter cap).
    pub fn from_config(config: &DurationCapConfig, mode: Option<&str>, started: Instant) -> Self {
        Self::new(config.cap_secs_for(mode), config.wrap_message(), started)
    }

    /// Effective cap duration (`None` when disabled).
    pub fn cap(&self) -> Option<Duration> {
        self.cap
    }

    /// Graceful wrap copy returned when the cap fires.
    pub fn wrap_message(&self) -> &str {
        &self.wrap_message
    }

    /// Absolute deadline (`None` when disabled).
    pub fn deadline(&self) -> Option<Instant> {
        self.cap.map(|cap| self.started + cap)
    }

    /// Time remaining until the deadline (`None` when disabled).
    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        self.deadline()
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    /// True once the cap deadline has been reached.
    pub fn is_due(&self, now: Instant) -> bool {
        self.deadline().is_some_and(|deadline| now >= deadline)
    }

    /// Session-loop timer branch: resolves at the cap deadline, or stays
    /// pending forever when the cap is disabled.
    pub async fn wait_until_due(&self) {
        match self.deadline() {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending().await,
        }
    }

    /// Checks the cap at `now` and, when due, transitions any active session
    /// to `Wrapping` returning the wrap copy for playback. Idempotent once
    /// the session is wrapping or ended.
    pub fn enforce(
        &mut self,
        session: &mut CallSession,
        now: Instant,
    ) -> Result<GuardAction, DurationError> {
        let state = session.state();
        if state == CallState::Ended {
            return Ok(GuardAction::Ended);
        }
        if state == CallState::Wrapping {
            return Ok(GuardAction::AlreadyWrapping);
        }
        if !self.is_due(now) {
            return Ok(GuardAction::Pending(self.remaining(now)));
        }
        let _ = session.apply(Trigger::DurationCapReached)?;
        tracing::info!(
            event = "duration_cap_reached",
            state_before = ?state,
            cap_secs = self.cap.map(|cap| cap.as_secs()).unwrap_or(0),
            "call duration cap reached; wrapping call"
        );
        Ok(GuardAction::Wrap {
            message: self.wrap_message.clone(),
        })
    }

    /// Finishes the graceful wrap: applies `WrapCompleted` (`Wrapping` ->
    /// `Ended`) and returns the emitted `CallEnded` domain event.
    pub fn complete_wrap(
        &mut self,
        session: &mut CallSession,
    ) -> Result<Vec<DomainEvent>, DurationError> {
        let events = session.apply(Trigger::WrapCompleted)?;
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use domain_core::{CallSession, CallState, Decision, Mode, Trigger};
    use serde_json::json;
    use tokio::time::Instant;

    use super::*;

    fn active_session(state: CallState) -> Option<CallSession> {
        let (mut session, _) = CallSession::start();
        let triggers: &[Trigger] = match state {
            CallState::Greeting => &[],
            CallState::Screening => &[Trigger::GreetingComplete],
            CallState::Conversing => &[
                Trigger::GreetingComplete,
                Trigger::ModeClassified(Mode::Normal),
            ],
            CallState::TakingMessage => &[
                Trigger::GreetingComplete,
                Trigger::ModeClassified(Mode::Normal),
                Trigger::Decide(Decision::TakeMessage),
            ],
            CallState::Scheduling => &[
                Trigger::GreetingComplete,
                Trigger::ModeClassified(Mode::Normal),
                Trigger::Decide(Decision::Schedule),
            ],
            CallState::Transferring => &[
                Trigger::GreetingComplete,
                Trigger::ModeClassified(Mode::Normal),
                Trigger::Decide(Decision::Transfer),
            ],
            _ => return None,
        };
        for trigger in triggers {
            session.apply(*trigger).ok()?;
        }
        (session.state() == state).then_some(session)
    }

    #[test]
    fn config_defaults_and_strict_json_validation() {
        let defaults = DurationCapConfig::default();
        assert_eq!(defaults.max_call_secs, 300);
        assert_eq!(defaults.spam_cap_secs, 60);
        assert_eq!(defaults.wrap_message, DEFAULT_WRAP_MESSAGE);
        assert_eq!(defaults.cap_secs_for(None), 300);
        assert_eq!(defaults.cap_secs_for(Some("normal")), 300);
        assert_eq!(defaults.cap_secs_for(Some("spam")), 60);
        assert_eq!(defaults.cap_secs_for(Some(" Spam ")), 60);

        let parsed = DurationCapConfig::from_json(&json!({
            "max_call_secs": 180,
            "spam_cap_secs": 30,
            "wrap_message": " Samay poora hua. Dhanyavaad! "
        }));
        assert!(parsed.is_ok());
        if let Ok(config) = parsed {
            assert_eq!(config.max_call_secs, 180);
            assert_eq!(config.spam_cap_secs, 30);
            assert_eq!(config.wrap_message(), "Samay poora hua. Dhanyavaad!");
        }

        for bad in [
            json!({"unknown": 1}),
            json!({"max_call_secs": "300"}),
            json!({"max_call_secs": 0}),
            json!({"max_call_secs": MAX_CALL_SECS_LIMIT + 1}),
            json!({"spam_cap_secs": 0}),
            json!({"max_call_secs": 120, "spam_cap_secs": 121}),
            json!({"wrap_message": "   "}),
            json!({"wrap_message": "x".repeat(MAX_WRAP_MESSAGE_CHARS + 1)}),
            json!({"wrap_message": "Call me at 9876543210"}),
            json!(["not", "an", "object"]),
        ] {
            assert!(
                DurationCapConfig::from_json(&bad).is_err(),
                "bad config accepted: {bad}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn guard_enforces_at_deadline_and_wraps_from_every_active_state() {
        let mut covered = 0usize;
        for state in [
            CallState::Greeting,
            CallState::Screening,
            CallState::Conversing,
            CallState::TakingMessage,
            CallState::Scheduling,
            CallState::Transferring,
        ] {
            let Some(mut session) = active_session(state) else {
                continue;
            };
            covered += 1;
            let started = Instant::now();
            let mut guard = DurationGuard::new(5, "Time poora hua. Dhanyavaad!", started);

            let early = guard.enforce(&mut session, started + Duration::from_secs(4));
            assert_eq!(
                early,
                Ok(GuardAction::Pending(Some(Duration::from_secs(1))))
            );
            assert_eq!(session.state(), state);

            let due = guard.enforce(&mut session, started + Duration::from_secs(5));
            assert_eq!(
                due,
                Ok(GuardAction::Wrap {
                    message: "Time poora hua. Dhanyavaad!".to_owned()
                })
            );
            assert_eq!(session.state(), CallState::Wrapping);
            assert_eq!(
                guard.enforce(&mut session, started + Duration::from_secs(10)),
                Ok(GuardAction::AlreadyWrapping)
            );

            let events = guard.complete_wrap(&mut session);
            assert_eq!(events, Ok(vec![DomainEvent::CallEnded]));
            assert_eq!(session.state(), CallState::Ended);
            assert_eq!(
                guard.enforce(&mut session, started + Duration::from_secs(10)),
                Ok(GuardAction::Ended)
            );
        }
        assert_eq!(covered, 6);
    }

    #[tokio::test(start_paused = true)]
    async fn spam_cap_is_tighter_and_zero_cap_disables_enforcement() {
        let config = DurationCapConfig::default();
        let started = Instant::now();
        let spam = DurationGuard::from_config(&config, Some("spam"), started);
        assert_eq!(spam.cap(), Some(Duration::from_secs(60)));
        assert_eq!(spam.deadline(), Some(started + Duration::from_secs(60)));
        assert!(!spam.is_due(started + Duration::from_secs(59)));
        assert!(spam.is_due(started + Duration::from_secs(60)));

        let normal = DurationGuard::from_config(&config, Some("normal"), started);
        assert_eq!(normal.cap(), Some(Duration::from_secs(300)));
        assert!(!normal.is_due(started + Duration::from_secs(60)));

        let mut disabled = DurationGuard::new(0, "", started);
        assert_eq!(disabled.cap(), None);
        assert_eq!(disabled.wrap_message(), DEFAULT_WRAP_MESSAGE);
        let Some(mut session) = active_session(CallState::Conversing) else {
            return;
        };
        assert_eq!(
            disabled.enforce(&mut session, started + Duration::from_secs(86_400)),
            Ok(GuardAction::Pending(None))
        );
        assert_eq!(session.state(), CallState::Conversing);
    }

    #[tokio::test(start_paused = true)]
    async fn timer_wakes_exactly_at_deadline() {
        let started = Instant::now();
        let guard = DurationGuard::new(300, DEFAULT_WRAP_MESSAGE, started);
        guard.wait_until_due().await;
        assert_eq!(Instant::now(), started + Duration::from_secs(300));
        assert!(guard.is_due(Instant::now()));
    }

    #[tokio::test(start_paused = true)]
    async fn complete_wrap_requires_wrapping_state() {
        let started = Instant::now();
        let mut guard = DurationGuard::new(300, DEFAULT_WRAP_MESSAGE, started);
        let Some(mut session) = active_session(CallState::Conversing) else {
            return;
        };
        assert!(matches!(
            guard.complete_wrap(&mut session),
            Err(DurationError::State(_))
        ));
        assert_eq!(session.state(), CallState::Conversing);
    }
}
