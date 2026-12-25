//! Total call-session state machine (T-013; architecture-spec §3).
//!
//! `CallState` has eight states and every `(state, trigger)` pair is defined:
//! legal pairs transition and emit domain events; illegal pairs return a typed
//! [`StateError`] and leave the session untouched. [`CallState::Ended`] is
//! terminal — every trigger after it is rejected with
//! [`StateError::AlreadyEnded`]. Pure logic: no I/O, no clock, no providers.
//!
//! Duration caps (T-076) enter [`CallState::Wrapping`] from any active state
//! with `DurationCapReached`, play the graceful wrap copy, then finish with
//! `WrapCompleted` -> `Ended`.

use thiserror::Error;

/// Call lifecycle state (architecture-spec §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CallState {
    /// Greeting + consent line playing.
    Greeting,
    /// Short screening/classification window (5–8 s).
    Screening,
    /// Agent is conversing with the caller.
    Conversing,
    /// Agent is taking a message.
    TakingMessage,
    /// Agent is scheduling a callback/appointment.
    Scheduling,
    /// Call is being transferred to the owner leg.
    Transferring,
    /// Graceful wrap-up after the duration cap was reached (T-076); plays the
    /// wrap copy and finishes with `WrapCompleted` (or caller hangup).
    Wrapping,
    /// Call is over (terminal).
    Ended,
}

impl CallState {
    /// Every state in lifecycle order (exhaustive — used by table tests).
    pub const ALL: [Self; 8] = [
        Self::Greeting,
        Self::Screening,
        Self::Conversing,
        Self::TakingMessage,
        Self::Scheduling,
        Self::Transferring,
        Self::Wrapping,
        Self::Ended,
    ];

    /// True for the terminal [`CallState::Ended`] state.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Ended)
    }
}

/// Caller mode (ADR-016 v4 mode table: 8 requested modes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Default neutral screening mode.
    Normal,
    /// Unknown caller — strictest privacy, zero personal details.
    Anonymous,
    /// HR / interview mode.
    Interview,
    /// Family mode.
    Family,
    /// Friend mode.
    Friend,
    /// Girlfriend persona mode.
    Girlfriend,
    /// Fallback "other" mode.
    Other,
    /// Spam / nuisance handling.
    Spam,
}

impl Mode {
    /// Every mode (exhaustive — used by table and property tests).
    pub const ALL: [Self; 8] = [
        Self::Normal,
        Self::Anonymous,
        Self::Interview,
        Self::Family,
        Self::Friend,
        Self::Girlfriend,
        Self::Other,
        Self::Spam,
    ];
}

/// Urgency level carried by [`DomainEvent::UrgencyAlarm`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Urgency {
    /// Low urgency.
    Low,
    /// Medium urgency.
    Medium,
    /// High urgency (alarm channel).
    High,
}

impl Urgency {
    /// Every urgency level.
    pub const ALL: [Self; 3] = [Self::Low, Self::Medium, Self::High];
}

/// Outcome decided during conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Decision {
    /// Take a message and end the call.
    TakeMessage,
    /// Schedule a callback/appointment and end the call.
    Schedule,
    /// Transfer the call to the owner leg.
    Transfer,
    /// End the call directly.
    End,
}

impl Decision {
    /// Every decision.
    pub const ALL: [Self; 4] = [Self::TakeMessage, Self::Schedule, Self::Transfer, Self::End];
}

/// Inputs that drive the state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Trigger {
    /// Greeting + consent line finished.
    GreetingComplete,
    /// Screening classified the mode (also allowed mid-call in Conversing).
    ModeClassified(Mode),
    /// Urgency detected during Screening, Conversing or TakingMessage
    /// (state unchanged; T-053 per-turn urgency scoring while taking a message).
    UrgencyDetected(Urgency),
    /// Conversation decided the call flow.
    Decide(Decision),
    /// Message-taking finished successfully.
    MessageCompleted,
    /// Callback scheduling finished successfully.
    ScheduleCompleted,
    /// Transfer to the owner leg completed.
    TransferCompleted,
    /// Transfer failed → fail-safe falls back to taking a message.
    TransferFailed,
    /// Caller hung up (or the call dropped).
    CallerHangup,
    /// Call duration cap reached (T-076): any active state enters `Wrapping`.
    DurationCapReached,
    /// Graceful wrap copy finished playing (T-076): `Wrapping` -> `Ended`.
    WrapCompleted,
}

impl Trigger {
    /// Representative of every trigger variant (table tests iterate this).
    pub const ALL: [Self; 14] = [
        Self::GreetingComplete,
        Self::ModeClassified(Mode::Normal),
        Self::UrgencyDetected(Urgency::High),
        Self::Decide(Decision::TakeMessage),
        Self::Decide(Decision::Schedule),
        Self::Decide(Decision::Transfer),
        Self::Decide(Decision::End),
        Self::MessageCompleted,
        Self::ScheduleCompleted,
        Self::TransferCompleted,
        Self::TransferFailed,
        Self::CallerHangup,
        Self::DurationCapReached,
        Self::WrapCompleted,
    ];
}

/// Domain events emitted per transition (architecture-spec §3 outbox events).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DomainEvent {
    /// Session created and entering `Greeting`.
    CallStarted,
    /// Mode detected (screening result or mid-call switch).
    ModeDetected(Mode),
    /// Urgency raised during the call.
    UrgencyAlarm(Urgency),
    /// A message was taken.
    MessageTaken,
    /// Transfer to the owner leg requested.
    TransferRequested,
    /// Call ended via any terminal path.
    CallEnded,
}

/// Rejected trigger; the session is left unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum StateError {
    /// Trigger is not legal in the current state.
    #[error("illegal transition: {trigger:?} is not allowed in state {from:?}")]
    IllegalTransition {
        /// State the session was in when the trigger was rejected.
        from: CallState,
        /// Trigger that was rejected.
        trigger: Trigger,
    },
    /// Session already ended; no trigger is legal.
    #[error("session already ended: {trigger:?} rejected")]
    AlreadyEnded {
        /// Trigger that was rejected.
        trigger: Trigger,
    },
}

/// Call-session state machine with guarded transitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSession {
    state: CallState,
    mode: Option<Mode>,
}

impl CallSession {
    /// Starts a session in [`CallState::Greeting`] and emits
    /// [`DomainEvent::CallStarted`].
    pub fn start() -> (Self, Vec<DomainEvent>) {
        (
            Self {
                state: CallState::Greeting,
                mode: None,
            },
            vec![DomainEvent::CallStarted],
        )
    }

    /// Current state.
    pub fn state(&self) -> CallState {
        self.state
    }

    /// Mode detected by screening (or a mid-call switch), if any.
    pub fn mode(&self) -> Option<Mode> {
        self.mode
    }

    /// Applies one trigger and returns the domain events emitted by the
    /// transition. Illegal triggers return [`StateError`] and leave state and
    /// mode unchanged.
    ///
    /// Transition table:
    ///
    /// | From | Trigger | To | Events |
    /// |---|---|---|---|
    /// | Greeting | GreetingComplete | Screening | — |
    /// | Screening | ModeClassified(m) | Conversing | ModeDetected(m) |
    /// | Screening | UrgencyDetected(u) | Screening | UrgencyAlarm(u) |
    /// | Conversing | ModeClassified(m) | Conversing | ModeDetected(m) |
    /// | Conversing | UrgencyDetected(u) | Conversing | UrgencyAlarm(u) |
    /// | TakingMessage | UrgencyDetected(u) | TakingMessage | UrgencyAlarm(u) |
    /// | Conversing | Decide(TakeMessage) | TakingMessage | — |
    /// | Conversing | Decide(Schedule) | Scheduling | — |
    /// | Conversing | Decide(Transfer) | Transferring | TransferRequested |
    /// | Conversing | Decide(End) | Ended | CallEnded |
    /// | TakingMessage | MessageCompleted | Ended | MessageTaken, CallEnded |
    /// | Scheduling | ScheduleCompleted | Ended | CallEnded |
    /// | Transferring | TransferCompleted | Ended | CallEnded |
    /// | Transferring | TransferFailed | TakingMessage | — |
    /// | Greeting/Screening/Conversing/TakingMessage/Scheduling/Transferring | DurationCapReached | Wrapping | — |
    /// | Wrapping | WrapCompleted | Ended | CallEnded |
    /// | any but Ended | CallerHangup | Ended | CallEnded |
    pub fn apply(&mut self, trigger: Trigger) -> Result<Vec<DomainEvent>, StateError> {
        use CallState as S;
        use Decision as D;
        use Trigger as T;

        if self.state == S::Ended {
            return Err(StateError::AlreadyEnded { trigger });
        }
        match (self.state, trigger) {
            (S::Greeting, T::GreetingComplete) => self.transition(S::Screening, vec![]),
            (S::Screening, T::ModeClassified(mode)) => {
                self.mode = Some(mode);
                self.transition(S::Conversing, vec![DomainEvent::ModeDetected(mode)])
            }
            (S::Screening, T::UrgencyDetected(level)) => {
                self.transition(S::Screening, vec![DomainEvent::UrgencyAlarm(level)])
            }
            (S::Conversing, T::ModeClassified(mode)) => {
                self.mode = Some(mode);
                self.transition(S::Conversing, vec![DomainEvent::ModeDetected(mode)])
            }
            (S::Conversing, T::UrgencyDetected(level)) => {
                self.transition(S::Conversing, vec![DomainEvent::UrgencyAlarm(level)])
            }
            (S::TakingMessage, T::UrgencyDetected(level)) => {
                self.transition(S::TakingMessage, vec![DomainEvent::UrgencyAlarm(level)])
            }
            (S::Conversing, T::Decide(D::TakeMessage)) => self.transition(S::TakingMessage, vec![]),
            (S::Conversing, T::Decide(D::Schedule)) => self.transition(S::Scheduling, vec![]),
            (S::Conversing, T::Decide(D::Transfer)) => {
                self.transition(S::Transferring, vec![DomainEvent::TransferRequested])
            }
            (S::Conversing, T::Decide(D::End)) => self.end(),
            (S::TakingMessage, T::MessageCompleted) => self.transition(
                S::Ended,
                vec![DomainEvent::MessageTaken, DomainEvent::CallEnded],
            ),
            (S::Scheduling, T::ScheduleCompleted) => self.end(),
            (S::Transferring, T::TransferCompleted) => self.end(),
            (S::Transferring, T::TransferFailed) => self.transition(S::TakingMessage, vec![]),
            (
                S::Greeting
                | S::Screening
                | S::Conversing
                | S::TakingMessage
                | S::Scheduling
                | S::Transferring,
                T::DurationCapReached,
            ) => self.transition(S::Wrapping, vec![]),
            (S::Wrapping, T::WrapCompleted) => self.end(),
            (_, T::CallerHangup) => self.end(),
            (from, trigger) => Err(StateError::IllegalTransition { from, trigger }),
        }
    }

    fn transition(
        &mut self,
        to: CallState,
        events: Vec<DomainEvent>,
    ) -> Result<Vec<DomainEvent>, StateError> {
        self.state = to;
        Ok(events)
    }

    fn end(&mut self) -> Result<Vec<DomainEvent>, StateError> {
        self.transition(CallState::Ended, vec![DomainEvent::CallEnded])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_puts_session_in_greeting_and_emits_call_started() {
        let (session, events) = CallSession::start();
        assert_eq!(session.state(), CallState::Greeting);
        assert_eq!(session.mode(), None);
        assert_eq!(events, vec![DomainEvent::CallStarted]);
    }

    #[test]
    fn happy_path_takes_message_and_ends() {
        let (mut session, _) = CallSession::start();
        assert_eq!(session.apply(Trigger::GreetingComplete), Ok(vec![]));
        assert_eq!(session.state(), CallState::Screening);
        assert_eq!(
            session.apply(Trigger::ModeClassified(Mode::Interview)),
            Ok(vec![DomainEvent::ModeDetected(Mode::Interview)])
        );
        assert_eq!(session.mode(), Some(Mode::Interview));
        assert_eq!(
            session.apply(Trigger::Decide(Decision::TakeMessage)),
            Ok(vec![])
        );
        assert_eq!(session.state(), CallState::TakingMessage);
        assert_eq!(
            session.apply(Trigger::MessageCompleted),
            Ok(vec![DomainEvent::MessageTaken, DomainEvent::CallEnded])
        );
        assert_eq!(session.state(), CallState::Ended);
    }

    #[test]
    fn transfer_failure_falls_back_to_message_taking() {
        let (mut session, _) = CallSession::start();
        let _ = session.apply(Trigger::GreetingComplete);
        let _ = session.apply(Trigger::ModeClassified(Mode::Normal));
        assert_eq!(
            session.apply(Trigger::Decide(Decision::Transfer)),
            Ok(vec![DomainEvent::TransferRequested])
        );
        assert_eq!(session.state(), CallState::Transferring);
        assert_eq!(session.apply(Trigger::TransferFailed), Ok(vec![]));
        assert_eq!(session.state(), CallState::TakingMessage);
        assert_eq!(
            session.apply(Trigger::MessageCompleted),
            Ok(vec![DomainEvent::MessageTaken, DomainEvent::CallEnded])
        );
    }

    #[test]
    fn state_error_displays_trigger_and_state() {
        let (mut session, _) = CallSession::start();
        let err = session.apply(Trigger::Decide(Decision::End));
        assert_eq!(
            err,
            Err(StateError::IllegalTransition {
                from: CallState::Greeting,
                trigger: Trigger::Decide(Decision::End),
            })
        );
        if let Err(e) = err {
            let text = e.to_string();
            assert!(text.contains("Decide(End)"));
            assert!(text.contains("Greeting"));
        }
        assert!(CallState::Ended.is_terminal());
        assert!(!CallState::Conversing.is_terminal());
    }
}
