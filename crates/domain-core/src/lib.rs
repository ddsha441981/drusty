//! Pure domain core for drusty: call-session state machine, mode and policy types, and events.
//!
//! No I/O and no provider names live here (hexagonal core, ADR-014).

pub mod call_session;

pub use call_session::{
    CallSession, CallState, Decision, DomainEvent, Mode, StateError, Trigger, Urgency,
};
