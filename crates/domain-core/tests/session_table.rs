//! Exhaustive table-driven coverage of every `(state, trigger)` pair (T-013).
//!
//! `LEGAL` lists every legal transition with its expected target state and
//! emitted events. The test walks all 8 states × 14 trigger representatives:
//! pairs listed in `LEGAL` must transition as declared, all others must
//! return the right `StateError` and leave the session untouched.

use domain_core::{
    CallSession, CallState, Decision, DomainEvent, Mode, StateError, Trigger, Urgency,
};

struct Row {
    from: CallState,
    trigger: Trigger,
    to: CallState,
    events: &'static [DomainEvent],
}

use CallState as S;
use Decision as D;
use DomainEvent as E;
use Trigger as T;

const LEGAL: &[Row] = &[
    Row {
        from: S::Greeting,
        trigger: T::GreetingComplete,
        to: S::Screening,
        events: &[],
    },
    Row {
        from: S::Screening,
        trigger: T::ModeClassified(Mode::Normal),
        to: S::Conversing,
        events: &[E::ModeDetected(Mode::Normal)],
    },
    Row {
        from: S::Screening,
        trigger: T::UrgencyDetected(Urgency::Low),
        to: S::Screening,
        events: &[E::UrgencyAlarm(Urgency::Low)],
    },
    Row {
        from: S::Conversing,
        trigger: T::ModeClassified(Mode::Normal),
        to: S::Conversing,
        events: &[E::ModeDetected(Mode::Normal)],
    },
    Row {
        from: S::Conversing,
        trigger: T::UrgencyDetected(Urgency::Low),
        to: S::Conversing,
        events: &[E::UrgencyAlarm(Urgency::Low)],
    },
    Row {
        from: S::Conversing,
        trigger: T::Decide(D::TakeMessage),
        to: S::TakingMessage,
        events: &[],
    },
    Row {
        from: S::Conversing,
        trigger: T::Decide(D::Schedule),
        to: S::Scheduling,
        events: &[],
    },
    Row {
        from: S::Conversing,
        trigger: T::Decide(D::Transfer),
        to: S::Transferring,
        events: &[E::TransferRequested],
    },
    Row {
        from: S::Conversing,
        trigger: T::Decide(D::End),
        to: S::Ended,
        events: &[E::CallEnded],
    },
    Row {
        from: S::TakingMessage,
        trigger: T::UrgencyDetected(Urgency::Low),
        to: S::TakingMessage,
        events: &[E::UrgencyAlarm(Urgency::Low)],
    },
    Row {
        from: S::TakingMessage,
        trigger: T::MessageCompleted,
        to: S::Ended,
        events: &[E::MessageTaken, E::CallEnded],
    },
    Row {
        from: S::Scheduling,
        trigger: T::ScheduleCompleted,
        to: S::Ended,
        events: &[E::CallEnded],
    },
    Row {
        from: S::Transferring,
        trigger: T::TransferCompleted,
        to: S::Ended,
        events: &[E::CallEnded],
    },
    Row {
        from: S::Transferring,
        trigger: T::TransferFailed,
        to: S::TakingMessage,
        events: &[],
    },
    Row {
        from: S::Greeting,
        trigger: T::DurationCapReached,
        to: S::Wrapping,
        events: &[],
    },
    Row {
        from: S::Screening,
        trigger: T::DurationCapReached,
        to: S::Wrapping,
        events: &[],
    },
    Row {
        from: S::Conversing,
        trigger: T::DurationCapReached,
        to: S::Wrapping,
        events: &[],
    },
    Row {
        from: S::TakingMessage,
        trigger: T::DurationCapReached,
        to: S::Wrapping,
        events: &[],
    },
    Row {
        from: S::Scheduling,
        trigger: T::DurationCapReached,
        to: S::Wrapping,
        events: &[],
    },
    Row {
        from: S::Transferring,
        trigger: T::DurationCapReached,
        to: S::Wrapping,
        events: &[],
    },
    Row {
        from: S::Wrapping,
        trigger: T::WrapCompleted,
        to: S::Ended,
        events: &[E::CallEnded],
    },
    Row {
        from: S::Wrapping,
        trigger: T::CallerHangup,
        to: S::Ended,
        events: &[E::CallEnded],
    },
    Row {
        from: S::Greeting,
        trigger: T::CallerHangup,
        to: S::Ended,
        events: &[E::CallEnded],
    },
    Row {
        from: S::Screening,
        trigger: T::CallerHangup,
        to: S::Ended,
        events: &[E::CallEnded],
    },
    Row {
        from: S::Conversing,
        trigger: T::CallerHangup,
        to: S::Ended,
        events: &[E::CallEnded],
    },
    Row {
        from: S::TakingMessage,
        trigger: T::CallerHangup,
        to: S::Ended,
        events: &[E::CallEnded],
    },
    Row {
        from: S::Scheduling,
        trigger: T::CallerHangup,
        to: S::Ended,
        events: &[E::CallEnded],
    },
    Row {
        from: S::Transferring,
        trigger: T::CallerHangup,
        to: S::Ended,
        events: &[E::CallEnded],
    },
];

/// Legality does not depend on the `ModeClassified`/`UrgencyDetected`
/// payloads; normalize them to the representative used in `LEGAL`.
fn normalize(trigger: Trigger) -> Trigger {
    match trigger {
        Trigger::ModeClassified(_) => Trigger::ModeClassified(Mode::Normal),
        Trigger::UrgencyDetected(_) => Trigger::UrgencyDetected(Urgency::Low),
        other => other,
    }
}

fn session_in(state: CallState) -> CallSession {
    let (mut session, _) = CallSession::start();
    let path: &[Trigger] = match state {
        S::Greeting => &[],
        S::Screening => &[T::GreetingComplete],
        S::Conversing => &[T::GreetingComplete, T::ModeClassified(Mode::Normal)],
        S::TakingMessage => &[
            T::GreetingComplete,
            T::ModeClassified(Mode::Normal),
            T::Decide(D::TakeMessage),
        ],
        S::Scheduling => &[
            T::GreetingComplete,
            T::ModeClassified(Mode::Normal),
            T::Decide(D::Schedule),
        ],
        S::Transferring => &[
            T::GreetingComplete,
            T::ModeClassified(Mode::Normal),
            T::Decide(D::Transfer),
        ],
        S::Wrapping => &[T::DurationCapReached],
        S::Ended => &[T::CallerHangup],
    };
    for trigger in path {
        assert!(
            session.apply(*trigger).is_ok(),
            "path failed at {trigger:?}"
        );
    }
    assert_eq!(session.state(), state);
    session
}

fn legal_row(from: CallState, trigger: Trigger) -> Option<&'static Row> {
    let key = normalize(trigger);
    LEGAL
        .iter()
        .find(|row| row.from == from && row.trigger == key)
}

#[test]
fn every_state_trigger_pair_behaves_per_table() {
    let mut covered = 0usize;
    for state in CallState::ALL {
        for trigger in Trigger::ALL {
            let mut session = session_in(state);
            let mode_before = session.mode();
            let result = session.apply(trigger);
            match legal_row(state, trigger) {
                Some(row) => {
                    covered += 1;
                    assert!(state != S::Ended, "Ended must not have legal rows");
                    let expected_events: Vec<DomainEvent> = row
                        .events
                        .iter()
                        .map(|event| match (*event, trigger) {
                            (E::ModeDetected(_), T::ModeClassified(mode)) => E::ModeDetected(mode),
                            (E::UrgencyAlarm(_), T::UrgencyDetected(level)) => {
                                E::UrgencyAlarm(level)
                            }
                            (other, _) => other,
                        })
                        .collect();
                    assert_eq!(result, Ok(expected_events), "{state:?} + {trigger:?}");
                    assert_eq!(session.state(), row.to, "{state:?} + {trigger:?}");
                    match trigger {
                        T::ModeClassified(mode) => assert_eq!(session.mode(), Some(mode)),
                        _ => assert_eq!(session.mode(), mode_before),
                    }
                }
                None => {
                    let expected_err = if state == S::Ended {
                        Err(StateError::AlreadyEnded { trigger })
                    } else {
                        Err(StateError::IllegalTransition {
                            from: state,
                            trigger,
                        })
                    };
                    assert_eq!(result, expected_err, "{state:?} + {trigger:?}");
                    assert_eq!(session.state(), state, "{state:?} + {trigger:?}");
                    assert_eq!(session.mode(), mode_before, "{state:?} + {trigger:?}");
                }
            }
        }
    }
    assert_eq!(covered, LEGAL.len(), "table rows not all reachable");
}

#[test]
fn mode_classified_preserves_payload_in_screening_and_conversing() {
    for state in [S::Screening, S::Conversing] {
        for mode in Mode::ALL {
            let mut session = session_in(state);
            assert_eq!(
                session.apply(T::ModeClassified(mode)),
                Ok(vec![E::ModeDetected(mode)])
            );
            assert_eq!(session.mode(), Some(mode));
            assert_eq!(session.state(), S::Conversing);
        }
    }
}

#[test]
fn urgency_detected_preserves_payload_without_changing_state() {
    for state in [S::Screening, S::Conversing, S::TakingMessage] {
        for level in Urgency::ALL {
            let mut session = session_in(state);
            assert_eq!(
                session.apply(T::UrgencyDetected(level)),
                Ok(vec![E::UrgencyAlarm(level)])
            );
            assert_eq!(session.state(), state);
        }
    }
}

#[test]
fn mid_call_mode_switch_keeps_conversing_and_emits_mode_detected() {
    let mut session = session_in(S::Conversing);
    assert_eq!(
        session.apply(T::ModeClassified(Mode::Interview)),
        Ok(vec![E::ModeDetected(Mode::Interview)])
    );
    assert_eq!(session.state(), S::Conversing);
    assert_eq!(session.mode(), Some(Mode::Interview));
    // Then the call can still be decided normally.
    assert_eq!(session.apply(T::Decide(D::End)), Ok(vec![E::CallEnded]));
    assert_eq!(session.state(), S::Ended);
}
