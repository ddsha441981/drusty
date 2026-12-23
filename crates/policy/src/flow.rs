//! Call-flow Direct toggle (T-051; ADR-017, F-04).
//!
//! Direct ON means AI-first: all calls forward unconditionally (`*21*`) and the
//! assistant answers + notifies immediately. Direct OFF means ring-me-first:
//! the carrier forwards only missed/busy calls (`*61*` + `*67*`) and the
//! assistant notifies with forwarded-arrival copy when such a call lands.
//! Toggle changes are broadcast on a `tokio::watch` channel so sessions and
//! inbound handlers pick them up in well under one second.

use serde::Serialize;
use tokio::sync::watch;

/// GSM cancel-all-forwarding USSD code (F-04), dialled before switching.
pub const USSD_CANCEL_ALL: &str = "##002#";
/// Unconditional forwarding prefix — Direct ON (ADR-017).
pub const USSD_FORWARD_ALL_PREFIX: &str = "*21*";
/// Forward-on-no-answer prefix — Direct OFF.
pub const USSD_FORWARD_NO_ANSWER_PREFIX: &str = "*61*";
/// Forward-on-busy prefix — Direct OFF.
pub const USSD_FORWARD_BUSY_PREFIX: &str = "*67*";

/// Digit-length bounds for a forwarding target number.
const MIN_NUMBER_DIGITS: usize = 6;
const MAX_NUMBER_DIGITS: usize = 15;

/// Owner-facing Direct toggle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToggleState {
    /// AI-first: forward all calls, answer immediately, instant notify.
    On,
    /// Ring-me-first: forward only on no-answer/busy; notify on forwarded arrival.
    Off,
}

impl ToggleState {
    /// Wire/log name (`on` / `off`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
        }
    }

    /// Canonical toggle for a boolean (true = Direct ON).
    pub fn from_bool(on: bool) -> Self {
        if on {
            Self::On
        } else {
            Self::Off
        }
    }

    /// True when Direct is ON.
    pub fn is_on(self) -> bool {
        matches!(self, Self::On)
    }
}

/// Routing branch selected by the toggle for an inbound webhook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingBranch {
    /// Direct ON: unconditional forward; AI answers first, greeting notify at once.
    AiFirst,
    /// Direct OFF: carrier forwarded after no-answer/busy; AI answers forwarded
    /// arrival and notifies with forwarded-arrival copy.
    ForwardedOnMissedOrBusy,
}

impl RoutingBranch {
    /// Resolves the inbound branch for a toggle state.
    pub fn for_state(state: ToggleState) -> Self {
        match state {
            ToggleState::On => Self::AiFirst,
            ToggleState::Off => Self::ForwardedOnMissedOrBusy,
        }
    }

    /// Wire/log name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AiFirst => "ai_first",
            Self::ForwardedOnMissedOrBusy => "forwarded_on_missed_or_busy",
        }
    }
}

impl From<ToggleState> for RoutingBranch {
    fn from(state: ToggleState) -> Self {
        Self::for_state(state)
    }
}

/// Hot-reloadable Direct toggle backed by `tokio::watch`.
#[derive(Debug, Clone)]
pub struct ToggleStore {
    tx: watch::Sender<ToggleState>,
}

impl ToggleStore {
    /// Creates a store with the given initial toggle state.
    pub fn new(initial: ToggleState) -> Self {
        let (tx, _rx) = watch::channel(initial);
        Self { tx }
    }

    /// Current toggle snapshot.
    pub fn current(&self) -> ToggleState {
        *self.tx.borrow()
    }

    /// Applies a new toggle state and broadcasts it; returns the new value.
    pub fn set(&self, state: ToggleState) -> ToggleState {
        let _ = self.tx.send_replace(state);
        tracing::info!(
            event = "call_flow_toggle",
            direct = state.as_str(),
            branch = RoutingBranch::from(state).as_str(),
            "direct toggle updated"
        );
        state
    }

    /// Subscribes to toggle changes.
    pub fn subscribe(&self) -> watch::Receiver<ToggleState> {
        self.tx.subscribe()
    }
}

/// Waits for the next toggle change; `None` when the store was dropped.
pub async fn next_toggle_change(rx: &mut watch::Receiver<ToggleState>) -> Option<ToggleState> {
    rx.changed().await.ok()?;
    Some(*rx.borrow_and_update())
}

/// One USSD action for the companion-app helper (T-073 dials these, user-confirmed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UssdAction {
    /// Machine-readable action kind.
    pub kind: UssdKind,
    /// Dial string, for example `*61*+919876543210#` or `##002#`.
    pub code: String,
}

/// USSD helper action kinds (code table, ADR-017 / F-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UssdKind {
    /// Cancel all forwarding (`##002#`).
    CancelAll,
    /// Forward all calls (`*21*`) — Direct ON.
    ForwardAll,
    /// Forward on no-answer (`*61*`) — Direct OFF.
    ForwardNoAnswer,
    /// Forward on busy (`*67*`) — Direct OFF.
    ForwardBusy,
}

impl UssdKind {
    /// Wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CancelAll => "cancel_all",
            Self::ForwardAll => "forward_all",
            Self::ForwardNoAnswer => "forward_no_answer",
            Self::ForwardBusy => "forward_busy",
        }
    }
}

/// Typed USSD helper validation errors.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UssdError {
    /// Forwarding number must be optional `+` plus 6–15 ASCII digits.
    #[error("invalid forwarding number")]
    InvalidNumber,
}

/// Builds the ordered USSD actions for the current toggle: always cancel all
/// forwarding first, then Direct ON sets `*21*<number>#`; Direct OFF sets
/// `*61*<number>#` and `*67*<number>#`.
pub fn ussd_actions(
    state: ToggleState,
    forwarding_number: &str,
) -> Result<Vec<UssdAction>, UssdError> {
    let number = forwarding_number.trim();
    let digits = number.strip_prefix('+').unwrap_or(number);
    if digits.len() < MIN_NUMBER_DIGITS
        || digits.len() > MAX_NUMBER_DIGITS
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(UssdError::InvalidNumber);
    }
    let mut actions = vec![UssdAction {
        kind: UssdKind::CancelAll,
        code: USSD_CANCEL_ALL.to_owned(),
    }];
    match state {
        ToggleState::On => actions.push(UssdAction {
            kind: UssdKind::ForwardAll,
            code: format!("{USSD_FORWARD_ALL_PREFIX}{number}#"),
        }),
        ToggleState::Off => {
            actions.push(UssdAction {
                kind: UssdKind::ForwardNoAnswer,
                code: format!("{USSD_FORWARD_NO_ANSWER_PREFIX}{number}#"),
            });
            actions.push(UssdAction {
                kind: UssdKind::ForwardBusy,
                code: format!("{USSD_FORWARD_BUSY_PREFIX}{number}#"),
            });
        }
    }
    Ok(actions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn toggle_maps_to_branches_and_names() {
        assert_eq!(RoutingBranch::from(ToggleState::On).as_str(), "ai_first");
        assert_eq!(
            RoutingBranch::from(ToggleState::Off).as_str(),
            "forwarded_on_missed_or_busy"
        );
        assert!(ToggleState::from_bool(true).is_on());
        assert!(!ToggleState::from_bool(false).is_on());
        assert_eq!(ToggleState::Off.as_str(), "off");
    }

    #[test]
    fn ussd_code_table_on_off_and_validation() {
        let on = ussd_actions(ToggleState::On, "+919876543210");
        assert!(on.is_ok());
        if let Ok(actions) = on {
            assert_eq!(actions.len(), 2);
            if let [cancel, all] = actions.as_slice() {
                assert_eq!(cancel.kind, UssdKind::CancelAll);
                assert_eq!(cancel.code, "##002#");
                assert_eq!(all.kind, UssdKind::ForwardAll);
                assert_eq!(all.code, "*21*+919876543210#");
            }
        }
        let off = ussd_actions(ToggleState::Off, "919876543210");
        assert!(off.is_ok());
        if let Ok(actions) = off {
            assert_eq!(actions.len(), 3);
            assert_eq!(actions[0].code, "##002#");
            assert_eq!(actions[1].kind, UssdKind::ForwardNoAnswer);
            assert_eq!(actions[1].code, "*61*919876543210#");
            assert_eq!(actions[2].kind, UssdKind::ForwardBusy);
            assert_eq!(actions[2].code, "*67*919876543210#");
        }
        assert_eq!(
            ussd_actions(ToggleState::On, "12345"),
            Err(UssdError::InvalidNumber)
        );
        assert_eq!(
            ussd_actions(ToggleState::On, ""),
            Err(UssdError::InvalidNumber)
        );
        assert_eq!(
            ussd_actions(ToggleState::On, "*61*1234567890#"),
            Err(UssdError::InvalidNumber)
        );
        assert_eq!(
            ussd_actions(ToggleState::On, "1234567890123456"),
            Err(UssdError::InvalidNumber)
        );
    }

    #[tokio::test]
    async fn toggle_hot_applies_under_one_second() {
        let store = ToggleStore::new(ToggleState::On);
        let mut rx = store.subscribe();
        assert_eq!(store.current(), ToggleState::On);
        let started = Instant::now();
        let next = store.set(ToggleState::Off);
        assert_eq!(next, ToggleState::Off);
        let changed =
            tokio::time::timeout(Duration::from_secs(1), next_toggle_change(&mut rx)).await;
        assert!(matches!(changed, Ok(Some(ToggleState::Off))));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(store.current(), ToggleState::Off);
    }
}
