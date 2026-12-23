//! Live call hub and WebSocket endpoint for the panel Live page (T-061;
//! ADR-017).
//!
//! The frozen v1 WS contract is server-push JSON frames tagged by `type`
//! (`snapshot`, `call_started`, `state_changed`, `transcript`, `usage`,
//! `call_ended`). Every subscriber gets a `snapshot` of active calls on
//! connect (and after broadcast lag) so reconnects recover state. Transcript
//! text is masked/scrubbed upstream and re-validated here: a raw phone-like
//! digit run is rejected before it can reach any socket. Actions still go
//! through the T-048 HTTP endpoints.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::broadcast::{self, error::RecvError};
use uuid::Uuid;

use crate::AppState;

/// Per-subscriber broadcast buffer capacity.
pub const LIVE_CHANNEL_CAPACITY: usize = 256;
/// Maximum concurrently tracked live calls.
pub const MAX_ACTIVE_CALLS: usize = 64;
/// Maximum retained transcript lines per call in snapshots.
pub const MAX_TRANSCRIPT_LINES: usize = 200;
/// Maximum transcript line length in characters.
pub const MAX_TRANSCRIPT_CHARS: usize = 2048;
/// Maximum contact label length in characters.
pub const MAX_LABEL_CHARS: usize = 64;
/// Maximum generic identifier field length in characters.
pub const MAX_FIELD_CHARS: usize = 128;
/// Call states accepted in live frames.
pub const LIVE_STATES: [&str; 6] = [
    "greeting",
    "screening",
    "conversing",
    "taking_message",
    "scheduling",
    "transferring",
];

/// Typed live-hub errors; never carries PII.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LiveError {
    /// A producer field failed validation (bounded, masked, canonical).
    #[error("invalid live field: {0}")]
    InvalidField(&'static str),
    /// No active call with that id.
    #[error("call is not active")]
    CallNotActive,
    /// A call with that id is already active.
    #[error("call already active")]
    CallAlreadyActive,
    /// Active-call cap reached.
    #[error("too many active calls")]
    TooManyCalls,
}

/// Speaker role on a live transcript line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptRole {
    /// The caller.
    Caller,
    /// The AI assistant.
    Assistant,
    /// The owner (transferred leg).
    Agent,
}

impl TranscriptRole {
    /// Lowercase contract value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Caller => "caller",
            Self::Assistant => "assistant",
            Self::Agent => "agent",
        }
    }
}

/// One transcript line inside a live call snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveTranscriptLine {
    /// Speaker role.
    pub role: TranscriptRole,
    /// Masked transcript text.
    pub text: String,
    /// Server-side line timestamp (RFC 3339).
    pub ts: Timestamp,
}

/// Full active-call view included in snapshots and `call_started`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveCallView {
    /// Call row id (used by the T-048 action endpoints).
    pub call_id: Uuid,
    /// Provider call identifier.
    pub call_sid: String,
    /// Caller alias token (`CALLER-n`).
    pub alias: String,
    /// Optional contact label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Masked caller number (`98xxxx3210`).
    pub masked: String,
    /// Current mode name, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Current call state name.
    pub state: String,
    /// Call start timestamp (RFC 3339).
    pub started_at: Timestamp,
    /// Retained transcript lines (oldest first, bounded).
    #[serde(default)]
    pub transcript: Vec<LiveTranscriptLine>,
    /// Running total estimated cost in USD.
    pub total_cost_usd: f64,
}

/// Frozen v1 server-push WebSocket frames.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LiveMessage {
    /// Active calls at subscribe/resync time.
    Snapshot {
        /// Active calls, oldest start first.
        calls: Vec<LiveCallView>,
    },
    /// A call became live.
    CallStarted {
        /// Full call view.
        call: LiveCallView,
    },
    /// Call state machine moved.
    StateChanged {
        /// Call row id.
        call_id: Uuid,
        /// New state name.
        state: String,
        /// Event timestamp.
        ts: Timestamp,
    },
    /// One masked transcript line.
    Transcript {
        /// Call row id.
        call_id: Uuid,
        /// Speaker role.
        role: TranscriptRole,
        /// Masked text.
        text: String,
        /// Line timestamp.
        ts: Timestamp,
    },
    /// One metered usage event; `total_cost_usd` is the call running total.
    Usage {
        /// Call row id.
        call_id: Uuid,
        /// Logical task (`brain`, `summary`, ...).
        task: String,
        /// Model id.
        model: String,
        /// Prompt/input tokens.
        input_tokens: u32,
        /// Completion/output tokens.
        output_tokens: u32,
        /// Cost of this event in USD.
        cost_usd: f64,
        /// Running call cost after this event in USD.
        total_cost_usd: f64,
        /// Event timestamp.
        ts: Timestamp,
    },
    /// The call ended and left the active set.
    CallEnded {
        /// Call row id.
        call_id: Uuid,
        /// Event timestamp.
        ts: Timestamp,
    },
}

/// Input for [`LiveHub::call_started`].
pub struct NewLiveCall {
    /// Call row id.
    pub call_id: Uuid,
    /// Provider call identifier.
    pub call_sid: String,
    /// Caller alias token.
    pub alias: String,
    /// Optional contact label.
    pub label: Option<String>,
    /// Masked caller number.
    pub masked: String,
    /// Optional mode name.
    pub mode: Option<String>,
    /// Initial call state name.
    pub state: String,
    /// Start timestamp; server time when `None`.
    pub started_at: Option<Timestamp>,
}

/// Input for [`LiveHub::usage`].
pub struct UsageEvent {
    /// Logical task (`brain`, `summary`, ...).
    pub task: String,
    /// Model id.
    pub model: String,
    /// Prompt/input tokens.
    pub input_tokens: u32,
    /// Completion/output tokens.
    pub output_tokens: u32,
    /// Cost of this event in USD (finite, non-negative).
    pub cost_usd: f64,
}

struct HubState {
    calls: HashMap<Uuid, LiveCallView>,
    sender: broadcast::Sender<LiveMessage>,
}

/// Broadcast hub of active live calls (snapshot + ordered event stream).
pub struct LiveHub {
    inner: Mutex<HubState>,
}

impl Default for LiveHub {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveHub {
    /// Creates an empty hub with a bounded broadcast channel.
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(LIVE_CHANNEL_CAPACITY);
        Self {
            inner: Mutex::new(HubState {
                calls: HashMap::new(),
                sender,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HubState> {
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Current active calls, oldest start first.
    pub fn snapshot(&self) -> Vec<LiveCallView> {
        let guard = self.lock();
        snapshot_locked(&guard)
    }

    /// Returns the current snapshot and subscribes atomically so no event is
    /// lost or duplicated between snapshot and stream.
    pub fn subscribe(&self) -> (Vec<LiveCallView>, broadcast::Receiver<LiveMessage>) {
        let guard = self.lock();
        let calls = snapshot_locked(&guard);
        let receiver = guard.sender.subscribe();
        (calls, receiver)
    }

    /// Registers a live call and broadcasts `call_started`.
    pub fn call_started(&self, call: NewLiveCall) -> Result<LiveMessage, LiveError> {
        let call_sid = validate_call_sid(&call.call_sid)?;
        let alias = validate_alias(&call.alias)?;
        let label = validate_label(call.label)?;
        let masked = validate_masked(&call.masked)?;
        let mode = match call.mode {
            Some(raw) => Some(validate_slug("mode", &raw)?),
            None => None,
        };
        let state = validate_state(&call.state)?;
        let started_at = call.started_at.unwrap_or_else(Timestamp::now);
        let mut guard = self.lock();
        if guard.calls.contains_key(&call.call_id) {
            return Err(LiveError::CallAlreadyActive);
        }
        if guard.calls.len() >= MAX_ACTIVE_CALLS {
            return Err(LiveError::TooManyCalls);
        }
        let view = LiveCallView {
            call_id: call.call_id,
            call_sid,
            alias,
            label,
            masked,
            mode,
            state,
            started_at,
            transcript: Vec::new(),
            total_cost_usd: 0.0,
        };
        let message = LiveMessage::CallStarted { call: view.clone() };
        guard.calls.insert(call.call_id, view);
        let _ = guard.sender.send(message.clone());
        Ok(message)
    }

    /// Updates the call state and broadcasts `state_changed`.
    pub fn state_changed(&self, call_id: Uuid, state: &str) -> Result<LiveMessage, LiveError> {
        let state = validate_state(state)?;
        let mut guard = self.lock();
        let Some(call) = guard.calls.get_mut(&call_id) else {
            return Err(LiveError::CallNotActive);
        };
        call.state.clone_from(&state);
        let message = LiveMessage::StateChanged {
            call_id,
            state,
            ts: Timestamp::now(),
        };
        let _ = guard.sender.send(message.clone());
        Ok(message)
    }

    /// Appends one masked transcript line and broadcasts `transcript`.
    pub fn transcript(
        &self,
        call_id: Uuid,
        role: TranscriptRole,
        text: &str,
    ) -> Result<LiveMessage, LiveError> {
        let text = validate_transcript(text)?;
        let ts = Timestamp::now();
        let mut guard = self.lock();
        let Some(call) = guard.calls.get_mut(&call_id) else {
            return Err(LiveError::CallNotActive);
        };
        call.transcript.push(LiveTranscriptLine {
            role,
            text: text.clone(),
            ts,
        });
        if call.transcript.len() > MAX_TRANSCRIPT_LINES {
            let overflow = call.transcript.len() - MAX_TRANSCRIPT_LINES;
            call.transcript.drain(..overflow);
        }
        let message = LiveMessage::Transcript {
            call_id,
            role,
            text,
            ts,
        };
        let _ = guard.sender.send(message.clone());
        Ok(message)
    }

    /// Adds one usage event to the running call cost and broadcasts `usage`.
    pub fn usage(&self, call_id: Uuid, event: UsageEvent) -> Result<LiveMessage, LiveError> {
        let task = validate_slug("task", &event.task)?;
        let model = validate_slug("model", &event.model)?;
        if !event.cost_usd.is_finite() || event.cost_usd < 0.0 {
            return Err(LiveError::InvalidField("cost_usd"));
        }
        if event.input_tokens > 100_000_000 || event.output_tokens > 100_000_000 {
            return Err(LiveError::InvalidField("tokens"));
        }
        let ts = Timestamp::now();
        let mut guard = self.lock();
        let Some(call) = guard.calls.get_mut(&call_id) else {
            return Err(LiveError::CallNotActive);
        };
        let total = call.total_cost_usd + event.cost_usd;
        if !total.is_finite() {
            return Err(LiveError::InvalidField("cost_usd"));
        }
        call.total_cost_usd = total;
        let message = LiveMessage::Usage {
            call_id,
            task,
            model,
            input_tokens: event.input_tokens,
            output_tokens: event.output_tokens,
            cost_usd: event.cost_usd,
            total_cost_usd: total,
            ts,
        };
        let _ = guard.sender.send(message.clone());
        Ok(message)
    }

    /// Removes the call from the active set and broadcasts `call_ended`.
    pub fn call_ended(&self, call_id: Uuid) -> Result<LiveMessage, LiveError> {
        let mut guard = self.lock();
        if guard.calls.remove(&call_id).is_none() {
            return Err(LiveError::CallNotActive);
        }
        let message = LiveMessage::CallEnded {
            call_id,
            ts: Timestamp::now(),
        };
        let _ = guard.sender.send(message.clone());
        Ok(message)
    }

    /// Number of active calls.
    pub fn len(&self) -> usize {
        self.lock().calls.len()
    }

    /// True when no call is active.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn snapshot_locked(state: &HubState) -> Vec<LiveCallView> {
    let mut calls: Vec<LiveCallView> = state.calls.values().cloned().collect();
    calls.sort_by(|a, b| {
        a.started_at
            .cmp(&b.started_at)
            .then_with(|| a.call_id.cmp(&b.call_id))
    });
    calls
}

fn validate_call_sid(raw: &str) -> Result<String, LiveError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_FIELD_CHARS
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(LiveError::InvalidField("call_sid"));
    }
    Ok(trimmed.to_owned())
}

fn validate_alias(raw: &str) -> Result<String, LiveError> {
    let trimmed = raw.trim();
    let valid = trimmed
        .strip_prefix("CALLER-")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()));
    if !valid || trimmed.chars().count() > MAX_FIELD_CHARS {
        return Err(LiveError::InvalidField("alias"));
    }
    Ok(trimmed.to_owned())
}

fn validate_label(raw: Option<String>) -> Result<Option<String>, LiveError> {
    match raw {
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else if trimmed.chars().count() > MAX_LABEL_CHARS || has_raw_digit_run(trimmed) {
                Err(LiveError::InvalidField("label"))
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
        None => Ok(None),
    }
}

fn validate_masked(raw: &str) -> Result<String, LiveError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 32 || has_raw_digit_run(trimmed) {
        return Err(LiveError::InvalidField("masked"));
    }
    Ok(trimmed.to_owned())
}

fn validate_slug(field: &'static str, raw: &str) -> Result<String, LiveError> {
    let trimmed = raw.trim();
    let valid = !trimmed.is_empty()
        && trimmed.chars().count() <= 64
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'));
    if !valid {
        return Err(LiveError::InvalidField(field));
    }
    Ok(trimmed.to_owned())
}

fn validate_state(raw: &str) -> Result<String, LiveError> {
    let trimmed = raw.trim();
    if !LIVE_STATES.contains(&trimmed) {
        return Err(LiveError::InvalidField("state"));
    }
    Ok(trimmed.to_owned())
}

fn validate_transcript(raw: &str) -> Result<String, LiveError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_TRANSCRIPT_CHARS
        || has_raw_digit_run(trimmed)
    {
        return Err(LiveError::InvalidField("text"));
    }
    Ok(trimmed.to_owned())
}

fn has_raw_digit_run(text: &str) -> bool {
    let mut digits = 0usize;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            digits += 1;
            if digits >= 10 {
                return true;
            }
        } else if !matches!(ch, ' ' | '\t' | '.' | '-' | '+') {
            digits = 0;
        }
    }
    false
}

/// `GET /live/ws` — authenticated WebSocket upgrade (session cookie or
/// bearer). Sends `snapshot` first, then every live frame in order.
pub async fn ws(State(state): State<Arc<AppState>>, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(move |socket| serve(socket, state))
}

async fn serve(socket: WebSocket, state: Arc<AppState>) {
    let (mut sender, mut receiver) = socket.split();
    let (calls, mut rx) = state.live().subscribe();
    if send_json(&mut sender, &LiveMessage::Snapshot { calls })
        .await
        .is_err()
    {
        return;
    }
    loop {
        tokio::select! {
            incoming = receiver.next() => match incoming {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
            event = rx.recv() => match event {
                Ok(message) => {
                    if send_json(&mut sender, &message).await.is_err() {
                        break;
                    }
                }
                Err(RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, event = "live_ws_lagged", "live ws subscriber lagged");
                    let snapshot = LiveMessage::Snapshot {
                        calls: state.live().snapshot(),
                    };
                    if send_json(&mut sender, &snapshot).await.is_err() {
                        break;
                    }
                }
                Err(RecvError::Closed) => break,
            }
        }
    }
}

async fn send_json<S>(sender: &mut S, message: &LiveMessage) -> Result<(), ()>
where
    S: SinkExt<Message> + Unpin,
{
    let Ok(text) = serde_json::to_string(message) else {
        return Err(());
    };
    sender
        .send(Message::Text(text.into()))
        .await
        .map_err(|_| ())
}

/// Keep-alive hint for clients; the server relies on socket errors/close.
pub const LIVE_WS_PING_INTERVAL: Duration = Duration::from_secs(30);

#[cfg(test)]
mod tests {
    use super::*;

    fn new_call() -> NewLiveCall {
        NewLiveCall {
            call_id: Uuid::from_u128(7),
            call_sid: "CA-061".to_owned(),
            alias: "CALLER-4".to_owned(),
            label: Some("Family".to_owned()),
            masked: "98xxxx3210".to_owned(),
            mode: Some("normal".to_owned()),
            state: "greeting".to_owned(),
            started_at: None,
        }
    }

    #[test]
    fn rejects_raw_numbers_and_bad_fields() {
        let hub = LiveHub::new();
        let mut call = new_call();
        call.alias = "9876543210".to_owned();
        assert_eq!(
            hub.call_started(call),
            Err(LiveError::InvalidField("alias"))
        );
        let mut call = new_call();
        call.masked = "9876543210".to_owned();
        assert_eq!(
            hub.call_started(call),
            Err(LiveError::InvalidField("masked"))
        );
        let mut call = new_call();
        call.label = Some("9876543210".to_owned());
        assert_eq!(
            hub.call_started(call),
            Err(LiveError::InvalidField("label"))
        );
        let mut call = new_call();
        call.state = "ended".to_owned();
        assert_eq!(
            hub.call_started(call),
            Err(LiveError::InvalidField("state"))
        );
        assert!(hub.call_started(new_call()).is_ok());
        assert_eq!(
            hub.transcript(
                Uuid::from_u128(7),
                TranscriptRole::Caller,
                "call 9876543210"
            ),
            Err(LiveError::InvalidField("text"))
        );
    }

    #[test]
    fn stream_snapshot_usage_and_end() {
        let hub = LiveHub::new();
        let (calls, mut rx) = hub.subscribe();
        assert!(calls.is_empty());
        assert!(hub.call_started(new_call()).is_ok());
        let started = rx.try_recv();
        assert!(matches!(started, Ok(LiveMessage::CallStarted { .. })));
        assert!(hub
            .transcript(
                Uuid::from_u128(7),
                TranscriptRole::Caller,
                "Mera number 98xxxx3210 hai"
            )
            .is_ok());
        assert!(hub
            .usage(
                Uuid::from_u128(7),
                UsageEvent {
                    task: "brain".to_owned(),
                    model: "qwen/qwen3.7-flash".to_owned(),
                    input_tokens: 10,
                    output_tokens: 20,
                    cost_usd: 0.001,
                }
            )
            .is_ok());
        let (calls, _rx2) = hub.subscribe();
        assert_eq!(calls.len(), 1);
        let view = calls.first().cloned();
        assert_eq!(view.as_ref().map(|c| c.transcript.len()), Some(1));
        assert_eq!(view.as_ref().map(|c| c.total_cost_usd), Some(0.001));
        assert!(hub.call_ended(Uuid::from_u128(7)).is_ok());
        assert!(hub.is_empty());
        assert_eq!(
            hub.call_ended(Uuid::from_u128(7)),
            Err(LiveError::CallNotActive)
        );
    }

    #[test]
    fn transcript_ring_is_bounded() {
        let hub = LiveHub::new();
        assert!(hub.call_started(new_call()).is_ok());
        for index in 0..(MAX_TRANSCRIPT_LINES + 5) {
            assert!(hub
                .transcript(
                    Uuid::from_u128(7),
                    TranscriptRole::Assistant,
                    &format!("line {index}")
                )
                .is_ok());
        }
        let calls = hub.snapshot();
        let count = calls.first().map(|call| call.transcript.len());
        assert_eq!(count, Some(MAX_TRANSCRIPT_LINES));
    }
}
