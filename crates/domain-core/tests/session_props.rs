//! Property tests for the call-session state machine (T-013).
//!
//! Random trigger sequences must never panic, must keep the session
//! consistent (state/mode invariants), and must reject every trigger after
//! `Ended` without mutating state.

use domain_core::{
    CallSession, CallState, Decision, DomainEvent, Mode, StateError, Trigger, Urgency,
};
use proptest::prelude::*;

fn arb_trigger() -> impl Strategy<Value = Trigger> {
    prop_oneof![
        Just(Trigger::GreetingComplete),
        prop::sample::select(&Mode::ALL).prop_map(Trigger::ModeClassified),
        prop::sample::select(&Urgency::ALL).prop_map(Trigger::UrgencyDetected),
        prop::sample::select(&Decision::ALL).prop_map(Trigger::Decide),
        Just(Trigger::MessageCompleted),
        Just(Trigger::ScheduleCompleted),
        Just(Trigger::TransferCompleted),
        Just(Trigger::TransferFailed),
        Just(Trigger::CallerHangup),
        Just(Trigger::DurationCapReached),
        Just(Trigger::WrapCompleted),
    ]
}

fn is_already_ended(err: StateError) -> bool {
    matches!(err, StateError::AlreadyEnded { .. })
}

fn is_illegal(err: StateError) -> bool {
    matches!(err, StateError::IllegalTransition { .. })
}

fn rejects_after_end(session: &mut CallSession, trigger: Trigger) -> bool {
    matches!(session.apply(trigger), Err(StateError::AlreadyEnded { .. }))
}

fn arb_sequence() -> impl Strategy<Value = Vec<Trigger>> {
    prop::collection::vec(arb_trigger(), 0..48)
}

proptest! {
    #[test]
    fn random_trigger_sequences_never_panic_and_keep_invariants(triggers in arb_sequence()) {
        let (mut session, started) = CallSession::start();
        prop_assert_eq!(started, vec![DomainEvent::CallStarted]);
        prop_assert_eq!(session.state(), CallState::Greeting);
        let mut saw_ended = false;
        for trigger in triggers {
            let before_state = session.state();
            let before_mode = session.mode();
            match session.apply(trigger) {
                Ok(events) => {
                    prop_assert!(!saw_ended, "Ended session accepted {trigger:?}");
                    if session.state() == CallState::Ended {
                        prop_assert!(events.contains(&DomainEvent::CallEnded));
                        saw_ended = true;
                    } else {
                        prop_assert!(!events.contains(&DomainEvent::CallEnded));
                    }
                    // Self-loop triggers keep state; all others change it.
                    if matches!(trigger, Trigger::ModeClassified(_) | Trigger::UrgencyDetected(_)) {
                        prop_assert!(session.state() == before_state || before_state == CallState::Screening);
                    }
                }
                Err(err) => {
                    prop_assert_eq!(session.state(), before_state);
                    prop_assert_eq!(session.mode(), before_mode);
                    if before_state == CallState::Ended {
                        prop_assert!(is_already_ended(err));
                    } else {
                        prop_assert!(is_illegal(err));
                    }
                }
            }
            // Mode is only ever set after screening.
            if matches!(session.state(), CallState::Greeting | CallState::Screening) {
                prop_assert!(session.mode().is_none());
            }
            // Ended stays Ended and rejects everything.
            if session.state() == CallState::Ended {
                for probe in Trigger::ALL {
                    prop_assert!(rejects_after_end(&mut session, probe));
                    prop_assert_eq!(session.state(), CallState::Ended);
                }
            }
        }
    }

    #[test]
    fn legal_paths_always_end_with_call_ended(triggers in arb_sequence()) {
        let (mut session, _) = CallSession::start();
        let mut log: Vec<DomainEvent> = Vec::new();
        for trigger in triggers {
            if let Ok(events) = session.apply(trigger) {
                log.extend(events);
            }
        }
        if session.state() == CallState::Ended {
            prop_assert!(log.contains(&DomainEvent::CallEnded));
            // CallEnded is emitted exactly once: session cannot leave Ended.
            prop_assert_eq!(
                log.iter().filter(|e| **e == DomainEvent::CallEnded).count(),
                1
            );
        } else {
            prop_assert!(!log.contains(&DomainEvent::CallEnded));
        }
    }
}
