//! Owner call-action control channel and state guards (T-048; ADR-007).
//!
//! The owner steers a live call with Accept / Take-message / Decline from the
//! phone or browser panel. Actions travel over a bounded per-call mpsc
//! control channel into the live session's `tokio::select!` loop, where a
//! [`ControlledSession`] guards them against the [`CallSession`] state
//! machine: invalid states return [`ControlError::InvalidState`] (HTTP 409)
//! and repeated Accept while already accepted is idempotent (duplicate).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use domain_core::{CallSession, CallState, Decision, DomainEvent, StateError, Trigger};
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

/// Default bounded capacity of one call's control channel.
pub const CONTROL_CAPACITY: usize = 16;

/// How long an API action waits for the live session loop to answer.
pub const ACTION_TIMEOUT: Duration = Duration::from_secs(2);

/// Owner action on a live call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CallAction {
    /// Accept the call and bridge the owner leg (T-049).
    Accept,
    /// Tell the agent to take a message instead.
    TakeMessage,
    /// Decline/end the call.
    Decline,
}

impl CallAction {
    /// Canonical route/payload name (`accept`, `take-message`, `decline`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::TakeMessage => "take-message",
            Self::Decline => "decline",
        }
    }
}

/// Whether an action changed the session or was an idempotent repeat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionStatus {
    /// Action applied to the session.
    Applied,
    /// Repeat of an already-applied action; no extra transition occurred.
    Duplicate,
}

impl ActionStatus {
    /// Lowercase payload name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Duplicate => "duplicate",
        }
    }
}

/// Result of an applied or duplicate owner action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionResult {
    /// Action that was handled.
    pub action: CallAction,
    /// Applied or idempotent duplicate.
    pub status: ActionStatus,
    /// Session state after handling.
    pub state: CallState,
    /// Domain events emitted by the action (empty for duplicate/no-op paths).
    pub events: Vec<DomainEvent>,
}

/// Typed control errors mapped by the API (`InvalidState` → 409).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ControlError {
    /// No live control channel registered for the call.
    #[error("no live session for call")]
    NotRegistered,
    /// The session loop dropped its control receiver.
    #[error("session control channel closed")]
    Closed,
    /// The session loop did not answer within [`ACTION_TIMEOUT`].
    #[error("session action timed out")]
    Timeout,
    /// Action is not legal in the current call state (HTTP 409).
    #[error("action {} not allowed in state {}", action.as_str(), state_name(*state))]
    InvalidState {
        /// State the session was in.
        state: CallState,
        /// Action that was rejected.
        action: CallAction,
    },
}

/// Request sent to the live session loop; the loop replies with the outcome.
pub struct ControlRequest {
    /// Requested owner action.
    pub action: CallAction,
    /// Oneshot reply carrying the guard result.
    pub reply: oneshot::Sender<Result<ActionResult, ControlError>>,
}

/// Session-side receiver wired into the session `tokio::select!` loop.
pub struct ControlChannel {
    rx: mpsc::Receiver<ControlRequest>,
}

impl ControlChannel {
    /// Awaits the next control request; `None` when every sender is dropped.
    pub async fn recv(&mut self) -> Option<ControlRequest> {
        self.rx.recv().await
    }

    /// Applies a received request to `session` and replies on its oneshot.
    pub fn handle(session: &mut ControlledSession, request: ControlRequest) {
        let result = session.apply_action(request.action);
        let _ = request.reply.send(result);
    }

    /// Receives and handles one request; returns `false` once the channel closes.
    ///
    /// Use inside a session `select!` branch:
    /// `_ = channel.serve(&mut session) => break`.
    pub async fn serve(&mut self, session: &mut ControlledSession) -> bool {
        match self.rx.recv().await {
            Some(request) => {
                Self::handle(session, request);
                true
            }
            None => false,
        }
    }
}

/// Cloneable sender for one call's control channel.
#[derive(Clone)]
pub struct ControlSender {
    tx: mpsc::Sender<ControlRequest>,
}

impl ControlSender {
    /// Sends one action and waits for the session loop's reply (bounded).
    pub async fn send(&self, action: CallAction) -> Result<ActionResult, ControlError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(ControlRequest {
                action,
                reply: reply_tx,
            })
            .await
            .map_err(|_| ControlError::Closed)?;
        match tokio::time::timeout(ACTION_TIMEOUT, reply_rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(ControlError::Closed),
            Err(_) => Err(ControlError::Timeout),
        }
    }
}

/// Process-local registry of live call control channels keyed by `call_sid`.
#[derive(Clone, Default)]
pub struct ControlRegistry {
    senders: Arc<Mutex<HashMap<String, ControlSender>>>,
}

impl ControlRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a live call and returns its session-side channel and sender.
    pub fn register(&self, call_sid: impl Into<String>) -> (ControlChannel, ControlSender) {
        let (tx, rx) = mpsc::channel(CONTROL_CAPACITY);
        let sender = ControlSender { tx };
        let call_sid = call_sid.into();
        if let Ok(mut map) = self.senders.lock() {
            map.insert(call_sid, sender.clone());
        }
        (ControlChannel { rx }, sender)
    }

    /// Returns the sender for a live call, if registered.
    pub fn sender(&self, call_sid: &str) -> Option<ControlSender> {
        match self.senders.lock() {
            Ok(map) => map.get(call_sid).cloned(),
            Err(_) => None,
        }
    }

    /// Removes a call's channel when the session ends.
    pub fn unregister(&self, call_sid: &str) {
        if let Ok(mut map) = self.senders.lock() {
            map.remove(call_sid);
        }
    }

    /// Number of registered live calls.
    pub fn len(&self) -> usize {
        match self.senders.lock() {
            Ok(map) => map.len(),
            Err(_) => 0,
        }
    }

    /// True when no live calls are registered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Dispatches an action to a live call's control channel.
    pub async fn dispatch(
        &self,
        call_sid: &str,
        action: CallAction,
    ) -> Result<ActionResult, ControlError> {
        let sender = self.sender(call_sid).ok_or(ControlError::NotRegistered)?;
        sender.send(action).await
    }
}

/// [`CallSession`] wrapper adding owner-action guards and idempotency flags.
pub struct ControlledSession {
    session: CallSession,
    accepted: bool,
    message_requested: bool,
}

impl ControlledSession {
    /// Starts a session in `Greeting` and emits `CallStarted`.
    pub fn start() -> (Self, Vec<DomainEvent>) {
        let (session, events) = CallSession::start();
        (Self::new(session), events)
    }

    /// Wraps an existing pure session.
    pub fn new(session: CallSession) -> Self {
        Self {
            session,
            accepted: false,
            message_requested: false,
        }
    }

    /// Current call state.
    pub fn state(&self) -> CallState {
        self.session.state()
    }

    /// Whether the owner has already accepted this call.
    pub fn is_accepted(&self) -> bool {
        self.accepted
    }

    /// Passes a normal domain trigger through to the state machine.
    pub fn apply_trigger(&mut self, trigger: Trigger) -> Result<Vec<DomainEvent>, StateError> {
        self.session.apply(trigger)
    }

    /// Applies an owner action with state guards and idempotency.
    ///
    /// | Action | Allowed states | Effect |
    /// |---|---|---|
    /// | Accept | Greeting, Screening, Conversing, Transferring | Conversing → `Decide(Transfer)`; otherwise mark accepted (T-049 bridges). Repeat → Duplicate. |
    /// | TakeMessage | Greeting, Screening, Conversing, TakingMessage | Conversing → `Decide(TakeMessage)`; TakingMessage/repeat → Duplicate. |
    /// | Decline | any non-terminal state | `CallerHangup` → Ended. |
    ///
    /// Any other state returns [`ControlError::InvalidState`].
    pub fn apply_action(&mut self, action: CallAction) -> Result<ActionResult, ControlError> {
        match action {
            CallAction::Accept => self.accept(),
            CallAction::TakeMessage => self.take_message(),
            CallAction::Decline => self.decline(),
        }
    }

    fn accept(&mut self) -> Result<ActionResult, ControlError> {
        let state = self.session.state();
        if matches!(
            state,
            CallState::Ended
                | CallState::Wrapping
                | CallState::TakingMessage
                | CallState::Scheduling
        ) {
            return Err(ControlError::InvalidState {
                state,
                action: CallAction::Accept,
            });
        }
        if self.accepted {
            return Ok(ActionResult {
                action: CallAction::Accept,
                status: ActionStatus::Duplicate,
                state,
                events: Vec::new(),
            });
        }
        self.accepted = true;
        if state == CallState::Conversing {
            let events = self
                .session
                .apply(Trigger::Decide(Decision::Transfer))
                .map_err(|_| ControlError::InvalidState {
                    state,
                    action: CallAction::Accept,
                })?;
            return Ok(ActionResult {
                action: CallAction::Accept,
                status: ActionStatus::Applied,
                state: self.session.state(),
                events,
            });
        }
        Ok(ActionResult {
            action: CallAction::Accept,
            status: ActionStatus::Applied,
            state,
            events: Vec::new(),
        })
    }

    fn take_message(&mut self) -> Result<ActionResult, ControlError> {
        let state = self.session.state();
        if matches!(
            state,
            CallState::Ended
                | CallState::Wrapping
                | CallState::Scheduling
                | CallState::Transferring
        ) {
            return Err(ControlError::InvalidState {
                state,
                action: CallAction::TakeMessage,
            });
        }
        if state == CallState::TakingMessage || self.message_requested {
            return Ok(ActionResult {
                action: CallAction::TakeMessage,
                status: ActionStatus::Duplicate,
                state,
                events: Vec::new(),
            });
        }
        self.message_requested = true;
        if state == CallState::Conversing {
            let events = self
                .session
                .apply(Trigger::Decide(Decision::TakeMessage))
                .map_err(|_| ControlError::InvalidState {
                    state,
                    action: CallAction::TakeMessage,
                })?;
            return Ok(ActionResult {
                action: CallAction::TakeMessage,
                status: ActionStatus::Applied,
                state: self.session.state(),
                events,
            });
        }
        Ok(ActionResult {
            action: CallAction::TakeMessage,
            status: ActionStatus::Applied,
            state,
            events: Vec::new(),
        })
    }

    fn decline(&mut self) -> Result<ActionResult, ControlError> {
        let state = self.session.state();
        if state == CallState::Ended {
            return Err(ControlError::InvalidState {
                state,
                action: CallAction::Decline,
            });
        }
        let events =
            self.session
                .apply(Trigger::CallerHangup)
                .map_err(|_| ControlError::InvalidState {
                    state,
                    action: CallAction::Decline,
                })?;
        Ok(ActionResult {
            action: CallAction::Decline,
            status: ActionStatus::Applied,
            state: self.session.state(),
            events,
        })
    }
}

/// Lowercase payload/API name for a [`CallState`].
pub fn state_name(state: CallState) -> &'static str {
    match state {
        CallState::Greeting => "greeting",
        CallState::Screening => "screening",
        CallState::Conversing => "conversing",
        CallState::TakingMessage => "taking_message",
        CallState::Scheduling => "scheduling",
        CallState::Transferring => "transferring",
        CallState::Wrapping => "wrapping",
        CallState::Ended => "ended",
    }
}

/// Lowercase payload/API name for a [`DomainEvent`].
pub fn event_name(event: &DomainEvent) -> &'static str {
    match event {
        DomainEvent::CallStarted => "call_started",
        DomainEvent::ModeDetected(_) => "mode_detected",
        DomainEvent::UrgencyAlarm(_) => "urgency_alarm",
        DomainEvent::MessageTaken => "message_taken",
        DomainEvent::TransferRequested => "transfer_requested",
        DomainEvent::CallEnded => "call_ended",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain_core::{Mode, Urgency};

    fn conversing() -> Option<ControlledSession> {
        let (session, _) = CallSession::start();
        let mut session = ControlledSession::new(session);
        let _ = session.apply_trigger(Trigger::GreetingComplete);
        let _ = session.apply_trigger(Trigger::ModeClassified(Mode::Normal));
        if session.state() == CallState::Conversing {
            Some(session)
        } else {
            None
        }
    }

    #[test]
    fn invalid_state_actions_return_invalid_state() {
        let (mut session, _) = ControlledSession::start();
        let _ = session.apply_trigger(Trigger::GreetingComplete);
        let _ = session.apply_trigger(Trigger::ModeClassified(Mode::Normal));
        let _ = session.apply_trigger(Trigger::Decide(Decision::Schedule));
        assert_eq!(session.state(), CallState::Scheduling);

        assert_eq!(
            session.apply_action(CallAction::Accept),
            Err(ControlError::InvalidState {
                state: CallState::Scheduling,
                action: CallAction::Accept,
            })
        );
        assert_eq!(
            session.apply_action(CallAction::TakeMessage),
            Err(ControlError::InvalidState {
                state: CallState::Scheduling,
                action: CallAction::TakeMessage,
            })
        );
        let declined = session.apply_action(CallAction::Decline);
        assert!(declined.is_ok());
        if let Ok(result) = declined {
            assert_eq!(result.status, ActionStatus::Applied);
            assert_eq!(result.state, CallState::Ended);
            assert_eq!(result.events, vec![DomainEvent::CallEnded]);
        }
        assert_eq!(session.state(), CallState::Ended);
        assert_eq!(
            session.apply_action(CallAction::Decline),
            Err(ControlError::InvalidState {
                state: CallState::Ended,
                action: CallAction::Decline,
            })
        );
        assert_eq!(
            session.apply_action(CallAction::Accept),
            Err(ControlError::InvalidState {
                state: CallState::Ended,
                action: CallAction::Accept,
            })
        );
    }

    #[test]
    fn accept_in_conversing_transfers_and_is_idempotent() {
        let Some(mut session) = conversing() else {
            return;
        };
        let first = session.apply_action(CallAction::Accept);
        assert!(first.is_ok());
        if let Ok(result) = first {
            assert_eq!(result.status, ActionStatus::Applied);
            assert_eq!(result.state, CallState::Transferring);
            assert_eq!(result.events, vec![DomainEvent::TransferRequested]);
        }
        assert!(session.is_accepted());
        let second = session.apply_action(CallAction::Accept);
        assert!(second.is_ok());
        if let Ok(result) = second {
            assert_eq!(result.status, ActionStatus::Duplicate);
            assert_eq!(result.state, CallState::Transferring);
            assert!(result.events.is_empty());
        }
        assert_eq!(
            session.apply_action(CallAction::TakeMessage),
            Err(ControlError::InvalidState {
                state: CallState::Transferring,
                action: CallAction::TakeMessage,
            })
        );
    }

    #[test]
    fn greeting_accept_and_take_message_flags_are_idempotent() {
        let (mut session, _) = ControlledSession::start();
        let taken = session.apply_action(CallAction::TakeMessage);
        assert!(taken.is_ok());
        if let Ok(result) = taken {
            assert_eq!(result.status, ActionStatus::Applied);
            assert_eq!(result.state, CallState::Greeting);
        }
        let again = session.apply_action(CallAction::TakeMessage);
        assert!(again.is_ok());
        if let Ok(result) = again {
            assert_eq!(result.status, ActionStatus::Duplicate);
        }

        let (mut session, _) = ControlledSession::start();
        let accepted = session.apply_action(CallAction::Accept);
        if let Ok(result) = accepted {
            assert_eq!(result.status, ActionStatus::Applied);
            assert_eq!(result.state, CallState::Greeting);
        }
        let duplicate = session.apply_action(CallAction::Accept);
        if let Ok(result) = duplicate {
            assert_eq!(result.status, ActionStatus::Duplicate);
        }
        assert!(session.is_accepted());
    }

    #[test]
    fn take_message_from_conversing_enters_message_state() {
        let Some(mut session) = conversing() else {
            return;
        };
        let result = session.apply_action(CallAction::TakeMessage);
        assert!(result.is_ok());
        if let Ok(result) = result {
            assert_eq!(result.status, ActionStatus::Applied);
            assert_eq!(result.state, CallState::TakingMessage);
        }
        let repeat = session.apply_action(CallAction::TakeMessage);
        if let Ok(result) = repeat {
            assert_eq!(result.status, ActionStatus::Duplicate);
            assert_eq!(result.state, CallState::TakingMessage);
        }
    }

    #[tokio::test]
    async fn control_channel_feeds_session_select_loop() {
        let registry = ControlRegistry::new();
        let (mut channel, sender) = registry.register("CA-048");
        let Some(mut session) = conversing() else {
            return;
        };
        let loop_task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(50));
            loop {
                tokio::select! {
                    keep = channel.serve(&mut session) => {
                        if !keep {
                            break;
                        }
                    }
                    _ = ticker.tick() => {}
                }
            }
            (session.state(), session.is_accepted())
        });

        let accepted = registry.dispatch("CA-048", CallAction::Accept).await;
        assert!(accepted.is_ok());
        if let Ok(result) = accepted {
            assert_eq!(result.status, ActionStatus::Applied);
            assert_eq!(result.state, CallState::Transferring);
        }
        let duplicate = registry.dispatch("CA-048", CallAction::Accept).await;
        if let Ok(result) = duplicate {
            assert_eq!(result.status, ActionStatus::Duplicate);
        }
        let declined = registry.dispatch("CA-048", CallAction::Decline).await;
        if let Ok(result) = declined {
            assert_eq!(result.state, CallState::Ended);
            assert_eq!(result.events, vec![DomainEvent::CallEnded]);
        }
        registry.unregister("CA-048");
        drop(sender);
        let missing = registry.dispatch("CA-048", CallAction::Accept).await;
        assert_eq!(missing, Err(ControlError::NotRegistered));

        // Dropping the sender ends the loop via serve() returning false.
        loop {
            if loop_task.is_finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if let Ok((state, accepted)) = loop_task.await {
            assert_eq!(state, CallState::Ended);
            assert!(accepted);
        }
    }

    #[test]
    fn wrapping_state_rejects_accept_and_take_message_but_allows_decline() {
        let (session, _) = CallSession::start();
        let mut session = ControlledSession::new(session);
        assert!(session.apply_trigger(Trigger::DurationCapReached).is_ok());
        assert_eq!(session.state(), CallState::Wrapping);
        assert_eq!(state_name(CallState::Wrapping), "wrapping");
        assert_eq!(
            session.apply_action(CallAction::Accept),
            Err(ControlError::InvalidState {
                state: CallState::Wrapping,
                action: CallAction::Accept,
            })
        );
        assert_eq!(
            session.apply_action(CallAction::TakeMessage),
            Err(ControlError::InvalidState {
                state: CallState::Wrapping,
                action: CallAction::TakeMessage,
            })
        );
        let declined = session.apply_action(CallAction::Decline);
        assert_eq!(
            declined,
            Ok(ActionResult {
                action: CallAction::Decline,
                status: ActionStatus::Applied,
                state: CallState::Ended,
                events: vec![DomainEvent::CallEnded],
            })
        );
    }

    #[test]
    fn closed_sender_and_names_are_stable() {
        let (channel, sender) = {
            let registry = ControlRegistry::new();
            let (channel, sender) = registry.register("CA-CLOSED");
            assert_eq!(registry.len(), 1);
            assert!(!registry.is_empty());
            (channel, sender)
        };
        drop(channel);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        assert!(runtime.is_ok());
        if let Ok(runtime) = runtime {
            let result = runtime.block_on(sender.send(CallAction::Decline));
            assert_eq!(result, Err(ControlError::Closed));
        }
        assert_eq!(CallAction::TakeMessage.as_str(), "take-message");
        assert_eq!(ActionStatus::Duplicate.as_str(), "duplicate");
        assert_eq!(state_name(CallState::TakingMessage), "taking_message");
        assert_eq!(
            event_name(&DomainEvent::UrgencyAlarm(Urgency::High)),
            "urgency_alarm"
        );
    }
}
