# domain-core

Pure domain model: call-session state machine, mode and policy types, events.

Architecture spec: `references/architecture-spec.md` §1–§3.

## CallSession state machine (T-013)

`src/call_session.rs` — total state machine (architecture-spec §3):

- `CallState`: Greeting → Screening → Conversing → TakingMessage |
  Scheduling | Transferring → Wrapping → Ended (terminal). `Mode` (8 ADR-016
  modes), `Urgency`, `Decision`, `Trigger` (14 variants).
- `CallSession::start()` → `(session, [CallStarted])`; `apply(trigger)` →
  `Result<Vec<DomainEvent>, StateError>` — legal transitions emit domain
  events (`CallStarted`, `ModeDetected`, `UrgencyAlarm`, `MessageTaken`,
  `TransferRequested`, `CallEnded`); illegal triggers return
  `IllegalTransition` / `AlreadyEnded` and leave state + mode unchanged.
- Notable transitions: mid-call `ModeClassified` in Conversing (T-044
  switch), `TransferFailed` in Transferring → TakingMessage (fail-safe),
  `DurationCapReached` from any active state → Wrapping then `WrapCompleted`
  → Ended (T-076 duration cap), `CallerHangup` from any non-Ended state →
  Ended (including Wrapping → Ended).
- Tests: exhaustive 8 × 14 table (`tests/session_table.rs`) + proptest
  invariants over random trigger sequences (`tests/session_props.rs`).
