//! Twilio Media Streams WebSocket endpoint `/gateway/media/{call_sid}` (T-011).
//!
//! Implements the verified F-06 protocol: JSON text frames (`connected`,
//! `start`, `media`, `stop` inbound; `media`, `mark` outbound) carrying
//! base64 μ-law 8 kHz audio. The `start` frame's custom parameters
//! (`tenant`, `session`) bootstrap a [`SessionContext`]; `stop` ends it.
//!
//! Audio crosses into/out of the session app through bounded mpsc channels
//! ([`INBOUND_CAPACITY`], [`OUTBOUND_CAPACITY`]). Inbound is decoded to PCM
//! i16; outbound PCM i16 is re-encoded to μ-law + base64 on the wire.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

use crate::identity::CallerContext;
use crate::mulaw;
use crate::webhook::is_valid_call_sid;

/// Inbound audio queue bound: 32 frames × 20 ms ≈ 640 ms. When full, the
/// newest frame is dropped so the pump never blocks and still sees stream
/// close even if the session app is stalled.
pub const INBOUND_CAPACITY: usize = 32;

/// Outbound audio queue bound: 64 frames × 20 ms ≈ 1.28 s, enough headroom
/// for a ~1 s echo delay queue (T-012) while still bounding memory. When
/// full, producers drop the frame instead of blocking the session app.
pub const OUTBOUND_CAPACITY: usize = 64;

/// Parsed inbound Media Streams frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// Protocol handshake frame sent by the provider on connect.
    Connected {
        /// Protocol name (e.g. `Call`).
        protocol: Option<String>,
        /// Protocol version.
        version: Option<String>,
    },
    /// Stream start; carries the stream/call ids and custom parameters.
    Start(StartFrame),
    /// Audio frame with decoded μ-law bytes.
    Media(PayloadFrame),
    /// Stream stop; ends the session.
    Stop {
        /// Stream identifier, when present.
        stream_sid: Option<String>,
    },
    /// Playback marker (echoed by the provider when a mark is reached).
    Mark {
        /// Stream identifier, when present.
        stream_sid: Option<String>,
        /// Marker name.
        name: String,
    },
}

/// Fields of the `start` frame used for session bootstrap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartFrame {
    /// Provider stream identifier (`MZ...`).
    pub stream_sid: String,
    /// Call identifier (`CA...`); must match the WS path.
    pub call_sid: String,
    /// Custom parameters rendered by the TwiML `<Parameter>` elements.
    pub custom_parameters: BTreeMap<String, String>,
}

/// Decoded `media` frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayloadFrame {
    /// Provider stream identifier.
    pub stream_sid: String,
    /// Base64-decoded μ-law bytes (8 kHz mono).
    pub payload: Vec<u8>,
}

/// Frame parse failure; malformed input never panics.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FrameError {
    /// Frame text is not valid JSON or has wrong field types.
    #[error("frame is not valid json: {0}")]
    Json(String),
    /// A required field is absent or empty.
    #[error("frame missing required field: {0}")]
    MissingField(&'static str),
    /// Event name is not part of the Media Streams protocol.
    #[error("unknown media stream event: {0}")]
    UnknownEvent(String),
    /// `media.payload` is empty or not valid base64.
    #[error("invalid media payload")]
    InvalidPayload,
    /// Declared audio format (sample rate) is not supported by the pipeline.
    #[error("unsupported media format: {0} Hz")]
    UnsupportedFormat(u32),
}

#[derive(Debug, Deserialize)]
struct RawFrame {
    event: String,
    #[serde(rename = "streamSid")]
    stream_sid: Option<String>,
    protocol: Option<String>,
    version: Option<String>,
    start: Option<RawStart>,
    media: Option<RawMedia>,
    stop: Option<RawStop>,
    mark: Option<RawMark>,
}

#[derive(Debug, Deserialize)]
struct RawStart {
    #[serde(rename = "streamSid")]
    stream_sid: Option<String>,
    #[serde(rename = "callSid")]
    call_sid: Option<String>,
    #[serde(rename = "customParameters")]
    custom_parameters: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Deserialize)]
struct RawMedia {
    payload: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawStop {
    #[serde(rename = "streamSid")]
    stream_sid: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawMark {
    name: Option<String>,
}

fn non_empty(value: Option<String>, field: &'static str) -> Result<String, FrameError> {
    match value {
        Some(v) if !v.is_empty() => Ok(v),
        _ => Err(FrameError::MissingField(field)),
    }
}

/// Parses one inbound JSON text frame. Unknown or malformed frames return a
/// typed [`FrameError`] — never a panic.
pub fn parse_frame(text: &str) -> Result<Frame, FrameError> {
    let raw: RawFrame = serde_json::from_str(text).map_err(|e| FrameError::Json(e.to_string()))?;
    match raw.event.as_str() {
        "connected" => Ok(Frame::Connected {
            protocol: raw.protocol,
            version: raw.version,
        }),
        "start" => {
            let start = raw.start.ok_or(FrameError::MissingField("start"))?;
            Ok(Frame::Start(StartFrame {
                stream_sid: non_empty(start.stream_sid, "start.streamSid")?,
                call_sid: non_empty(start.call_sid, "start.callSid")?,
                custom_parameters: start.custom_parameters.unwrap_or_default(),
            }))
        }
        "media" => {
            let media = raw.media.ok_or(FrameError::MissingField("media"))?;
            let stream_sid = non_empty(raw.stream_sid, "streamSid")?;
            let encoded = media
                .payload
                .ok_or(FrameError::MissingField("media.payload"))?;
            if encoded.is_empty() {
                return Err(FrameError::InvalidPayload);
            }
            let payload = STANDARD
                .decode(encoded.as_bytes())
                .map_err(|_| FrameError::InvalidPayload)?;
            Ok(Frame::Media(PayloadFrame {
                stream_sid,
                payload,
            }))
        }
        "stop" => {
            let stream_sid = raw
                .stream_sid
                .or_else(|| raw.stop.and_then(|s| s.stream_sid));
            Ok(Frame::Stop { stream_sid })
        }
        "mark" => {
            let mark = raw.mark.ok_or(FrameError::MissingField("mark"))?;
            let name = non_empty(mark.name, "mark.name")?;
            Ok(Frame::Mark {
                stream_sid: raw.stream_sid,
                name,
            })
        }
        other => Err(FrameError::UnknownEvent(other.to_owned())),
    }
}

#[derive(Serialize)]
struct ConnectedOut<'a> {
    event: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    protocol: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<&'a str>,
}

#[derive(Serialize)]
struct StartBody<'a> {
    #[serde(rename = "streamSid")]
    stream_sid: &'a str,
    #[serde(rename = "callSid")]
    call_sid: &'a str,
    #[serde(rename = "customParameters")]
    custom_parameters: &'a BTreeMap<String, String>,
}

#[derive(Serialize)]
struct StartEnvelope<'a> {
    event: &'static str,
    #[serde(rename = "streamSid")]
    stream_sid: &'a str,
    start: StartBody<'a>,
}

#[derive(Serialize)]
struct MediaBody {
    payload: String,
}

#[derive(Serialize)]
struct MediaEnvelope<'a> {
    event: &'static str,
    #[serde(rename = "streamSid")]
    stream_sid: &'a str,
    media: MediaBody,
}

#[derive(Serialize)]
struct StopEnvelope<'a> {
    event: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "streamSid")]
    stream_sid: Option<&'a str>,
}

#[derive(Serialize)]
struct MarkBody<'a> {
    name: &'a str,
}

#[derive(Serialize)]
struct MarkEnvelope<'a> {
    event: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "streamSid")]
    stream_sid: Option<&'a str>,
    mark: MarkBody<'a>,
}

/// Serializes a frame to its canonical compact JSON form (round-trips with
/// [`parse_frame`]; base64 is re-encoded from the decoded payload).
pub fn serialize_frame(frame: &Frame) -> String {
    match frame {
        Frame::Connected { protocol, version } => serde_json::to_string(&ConnectedOut {
            event: "connected",
            protocol: protocol.as_deref(),
            version: version.as_deref(),
        })
        .unwrap_or_default(),
        Frame::Start(start) => serde_json::to_string(&StartEnvelope {
            event: "start",
            stream_sid: &start.stream_sid,
            start: StartBody {
                stream_sid: &start.stream_sid,
                call_sid: &start.call_sid,
                custom_parameters: &start.custom_parameters,
            },
        })
        .unwrap_or_default(),
        Frame::Media(media) => serde_json::to_string(&MediaEnvelope {
            event: "media",
            stream_sid: &media.stream_sid,
            media: MediaBody {
                payload: STANDARD.encode(&media.payload),
            },
        })
        .unwrap_or_default(),
        Frame::Stop { stream_sid } => serde_json::to_string(&StopEnvelope {
            event: "stop",
            stream_sid: stream_sid.as_deref(),
        })
        .unwrap_or_default(),
        Frame::Mark { stream_sid, name } => serde_json::to_string(&MarkEnvelope {
            event: "mark",
            stream_sid: stream_sid.as_deref(),
            mark: MarkBody { name },
        })
        .unwrap_or_default(),
    }
}

/// Session context bootstrapped from the `start` frame (ready for the
/// domain-core `CallSession` in T-013).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionContext {
    /// Call identifier from the WS path, cross-checked against `start`.
    pub call_sid: String,
    /// Provider stream identifier.
    pub stream_sid: String,
    /// Tenant from the `tenant` custom parameter (ADR-013 seeded `personal`).
    pub tenant: String,
    /// Short-lived session token minted by the T-010 webhook.
    pub session: String,
    /// Tokenized caller identity (alias + label + masked); never raw digits.
    pub caller: CallerContext,
}

/// Session bootstrap failure.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BootstrapError {
    /// `start.callSid` differs from the WS path — refuse the stream.
    #[error("start callSid does not match the stream path")]
    CallSidMismatch,
    /// A required custom parameter is missing or empty.
    #[error("missing or empty start parameter: {0}")]
    MissingParameter(&'static str),
}

impl SessionContext {
    /// Bootstraps from the path `call_sid` and the parsed `start` frame.
    pub fn bootstrap(call_sid: &str, start: &StartFrame) -> Result<Self, BootstrapError> {
        if start.call_sid != call_sid {
            return Err(BootstrapError::CallSidMismatch);
        }
        let parameter = |name: &'static str| {
            start
                .custom_parameters
                .get(name)
                .filter(|v| !v.is_empty())
                .cloned()
                .ok_or(BootstrapError::MissingParameter(name))
        };
        let alias = parameter("alias")?;
        let masked = parameter("masked")?;
        let label = start
            .custom_parameters
            .get("label")
            .filter(|value| !value.is_empty())
            .cloned();
        Ok(Self {
            call_sid: call_sid.to_owned(),
            stream_sid: start.stream_sid.clone(),
            tenant: parameter("tenant")?,
            session: parameter("session")?,
            caller: CallerContext {
                alias: ports::pii_vault::CallerAlias::new(alias),
                label: label.map(ports::pii_vault::Label::new),
                masked,
            },
        })
    }
}

/// One inbound audio frame: μ-law decoded to PCM i16 samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFrame {
    /// PCM i16 samples (8 kHz mono).
    pub pcm: Vec<i16>,
}

/// Outbound message produced by the session app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outbound {
    /// PCM i16 audio (8 kHz mono) — encoded to μ-law and base64 on the wire.
    Audio(Vec<i16>),
    /// Playback mark; the provider echoes `mark` once playout reaches it.
    Mark(String),
}

/// Serializes an outbound message into a `media` or `mark` JSON frame for
/// `stream_sid`.
pub fn serialize_outbound(stream_sid: &str, outbound: &Outbound) -> String {
    match outbound {
        Outbound::Audio(pcm) => serialize_frame(&Frame::Media(PayloadFrame {
            stream_sid: stream_sid.to_owned(),
            payload: mulaw::encode_all(pcm),
        })),
        Outbound::Mark(name) => serialize_frame(&Frame::Mark {
            stream_sid: Some(stream_sid.to_owned()),
            name: name.clone(),
        }),
    }
}

/// Boxed session app future.
pub type BoxFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Factory invoked once per connection after `start` bootstraps the context.
/// The returned future is the app loop (echo in T-012, pipeline later); it
/// reads [`AudioFrame`]s from the bounded inbound receiver and writes
/// [`Outbound`] messages to the bounded outbound sender.
pub type SessionFactory = Arc<
    dyn Fn(SessionContext, mpsc::Receiver<AudioFrame>, mpsc::Sender<Outbound>) -> BoxFuture
        + Send
        + Sync,
>;

/// Default T-011 factory: no application logic yet — drains inbound audio and
/// keeps the stream open until the provider stops it (T-012 replaces it).
pub fn noop_factory() -> SessionFactory {
    Arc::new(|_ctx, mut inbound, outbound| {
        Box::pin(async move {
            // Hold the outbound sender: dropping it would end the pump loop.
            let _keep_open = outbound;
            while inbound.recv().await.is_some() {}
        })
    })
}

/// Minimal transport abstraction over the WS socket so the pump is testable
/// without a real network connection.
#[async_trait]
pub trait Transport: Send {
    /// Next inbound message; `None` when the socket is closed or errored.
    async fn recv(&mut self) -> Option<Message>;
    /// Sends a message; `false` when the socket write failed.
    async fn send(&mut self, message: Message) -> bool;
}

pub(crate) struct SocketTransport {
    socket: WebSocket,
}

impl SocketTransport {
    pub(crate) fn new(socket: WebSocket) -> Self {
        Self { socket }
    }
}

#[async_trait]
impl Transport for SocketTransport {
    async fn recv(&mut self) -> Option<Message> {
        match self.socket.recv().await? {
            Ok(message) => Some(message),
            Err(err) => {
                tracing::warn!(%err, "media stream ws recv error");
                None
            }
        }
    }

    async fn send(&mut self, message: Message) -> bool {
        self.socket.send(message).await.is_ok()
    }
}

/// Router exposing `GET /gateway/media/{call_sid}` (WebSocket upgrade).
pub fn router(factory: SessionFactory) -> Router {
    Router::new()
        .route("/gateway/media/{call_sid}", get(media_ws))
        .with_state(factory)
}

async fn media_ws(
    State(factory): State<SessionFactory>,
    Path(call_sid): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    if !is_valid_call_sid(&call_sid) {
        return (StatusCode::BAD_REQUEST, "rejected").into_response();
    }
    ws.on_upgrade(move |socket| serve(socket, call_sid, factory))
        .into_response()
}

/// Serves one Media Streams WebSocket connection to completion.
pub async fn serve(socket: WebSocket, call_sid: String, factory: SessionFactory) {
    let mut transport = SocketTransport::new(socket);
    serve_transport(&mut transport, &call_sid, factory).await;
}

/// Provider-agnostic inbound outcome of one media-stream text frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// Handshake or control frame — ignored by the pump.
    Ignored,
    /// Stream start carrying identifiers and custom parameters.
    Start(StartFrame),
    /// Decoded mono PCM16 8 kHz audio samples.
    Audio(Vec<i16>),
    /// Stream stop — ends the session.
    Stop,
}

/// Wire codec for one media-stream protocol, plugged into [`serve_codec`].
pub trait StreamCodec: Send + Sync {
    /// Parses one inbound text frame into a [`StreamEvent`].
    fn parse_inbound(&self, text: &str) -> Result<StreamEvent, FrameError>;
    /// Serializes one outbound message into a provider text frame.
    fn encode_outbound(&self, stream_sid: &str, outbound: &Outbound) -> String;
}

/// Twilio Media Streams codec: camelCase JSON + base64 μ-law payloads.
#[derive(Debug, Clone, Copy, Default)]
pub struct TwilioCodec;

impl StreamCodec for TwilioCodec {
    fn parse_inbound(&self, text: &str) -> Result<StreamEvent, FrameError> {
        Ok(match parse_frame(text)? {
            Frame::Connected { .. } | Frame::Mark { .. } => StreamEvent::Ignored,
            Frame::Start(start) => StreamEvent::Start(start),
            Frame::Media(media) => StreamEvent::Audio(mulaw::decode_all(&media.payload)),
            Frame::Stop { .. } => StreamEvent::Stop,
        })
    }

    fn encode_outbound(&self, stream_sid: &str, outbound: &Outbound) -> String {
        serialize_outbound(stream_sid, outbound)
    }
}

/// Runs the frame pump over any [`Transport`] using the Twilio codec and
/// cross-checking `start.callSid` against `call_sid`.
pub async fn serve_transport<T: Transport>(
    transport: &mut T,
    call_sid: &str,
    factory: SessionFactory,
) {
    serve_codec(transport, Some(call_sid), &TwilioCodec, factory).await;
}

/// Bounded grace period for the session app to finish cleanup (for example
/// leaving a voice room) after the media stream closes, before it is aborted.
const APP_SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_millis(500);

/// Runs the frame pump over any [`Transport`] with a provider [`StreamCodec`]:
/// waits for `connected`/`start`, bootstraps the [`SessionContext`], spawns
/// the session app, then relays decoded audio inbound and [`Outbound`]
/// messages back until `stop`, close, or an app/socket failure. When
/// `expected_call_sid` is `None` the validated `start.call_sid` identifies the
/// call; otherwise it must match `start.call_sid`.
pub async fn serve_codec<T: Transport>(
    transport: &mut T,
    expected_call_sid: Option<&str>,
    codec: &dyn StreamCodec,
    factory: SessionFactory,
) {
    let Some(ctx) = await_start(transport, expected_call_sid, codec).await else {
        return;
    };
    let (inbound_tx, inbound_rx) = mpsc::channel(INBOUND_CAPACITY);
    let (outbound_tx, mut outbound_rx) = mpsc::channel(OUTBOUND_CAPACITY);
    tracing::info!(
        call_sid = %ctx.call_sid,
        stream_sid = %ctx.stream_sid,
        tenant = %ctx.tenant,
        "media stream started"
    );
    let app = factory(ctx.clone(), inbound_rx, outbound_tx);
    let mut app_handle = tokio::spawn(app);
    loop {
        tokio::select! {
            incoming = transport.recv() => {
                let Some(message) = incoming else { break; };
                match message {
                    Message::Text(text) => match codec.parse_inbound(text.as_str()) {
                        Ok(StreamEvent::Audio(pcm)) => {
                            match inbound_tx.try_send(AudioFrame { pcm }) {
                                Ok(()) | Err(TrySendError::Full(_)) => {}
                                Err(TrySendError::Closed(_)) => break,
                            }
                        }
                        Ok(StreamEvent::Stop) => break,
                        Ok(_) => {}
                        Err(err) => tracing::warn!(
                            call_sid = %ctx.call_sid,
                            %err,
                            "media stream frame rejected"
                        ),
                    },
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            outgoing = outbound_rx.recv() => {
                let Some(out) = outgoing else { break; };
                let text = codec.encode_outbound(&ctx.stream_sid, &out);
                if !transport.send(Message::Text(text.into())).await {
                    break;
                }
            }
        }
    }
    let _ = transport.send(Message::Close(None)).await;
    drop(inbound_tx);
    if tokio::time::timeout(APP_SHUTDOWN_GRACE, &mut app_handle)
        .await
        .is_err()
    {
        app_handle.abort();
    }
    tracing::info!(call_sid = %ctx.call_sid, "media stream stopped");
}

async fn await_start<T: Transport>(
    transport: &mut T,
    expected_call_sid: Option<&str>,
    codec: &dyn StreamCodec,
) -> Option<SessionContext> {
    loop {
        let message = transport.recv().await?;
        match message {
            Message::Text(text) => match codec.parse_inbound(text.as_str()) {
                Ok(StreamEvent::Start(start)) => {
                    let call_sid = match expected_call_sid {
                        Some(expected) => expected,
                        None => {
                            if !is_valid_call_sid(&start.call_sid) {
                                tracing::warn!("media stream bootstrap rejected: invalid call_sid");
                                return None;
                            }
                            start.call_sid.as_str()
                        }
                    };
                    match SessionContext::bootstrap(call_sid, &start) {
                        Ok(ctx) => return Some(ctx),
                        Err(err) => {
                            tracing::warn!(call_sid, %err, "media stream bootstrap rejected");
                            return None;
                        }
                    }
                }
                Ok(StreamEvent::Ignored) => {}
                Ok(_) => tracing::warn!("media stream frame before start ignored"),
                Err(err) => {
                    tracing::warn!(%err, "media stream frame rejected before start");
                }
            },
            Message::Close(_) => return None,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    const CALL_SID: &str = "CA123";
    const STREAM_SID: &str = "MZ123";
    const FIXTURE_CONNECTED: &str = r#"{"event":"connected","protocol":"Call","version":"1.0.0"}"#;
    const FIXTURE_START: &str = r#"{"event":"start","streamSid":"MZ123","start":{"streamSid":"MZ123","callSid":"CA123","customParameters":{"alias":"CALLER-42","masked":"91xxxxxx3210","session":"sess-1","tenant":"personal"}}}"#;
    const FIXTURE_MEDIA: &str =
        r#"{"event":"media","streamSid":"MZ123","media":{"payload":"/4AAfg=="}}"#;
    const FIXTURE_STOP: &str = r#"{"event":"stop","streamSid":"MZ123"}"#;
    const FIXTURE_MARK: &str =
        r#"{"event":"mark","streamSid":"MZ123","mark":{"name":"briefing-done"}}"#;

    #[test]
    fn fixtures_round_trip_bit_exact() {
        for fixture in [
            FIXTURE_CONNECTED,
            FIXTURE_START,
            FIXTURE_MEDIA,
            FIXTURE_STOP,
            FIXTURE_MARK,
        ] {
            let parsed = parse_frame(fixture);
            assert!(parsed.is_ok(), "parse failed for {fixture}: {parsed:?}");
            if let Ok(frame) = parsed {
                let serialized = serialize_frame(&frame);
                assert_eq!(serialized, fixture, "bit-exact round trip failed");
                assert_eq!(parse_frame(&serialized), Ok(frame));
            }
        }
    }

    #[test]
    fn media_fixture_payload_is_decoded_mulaw() {
        assert_eq!(
            parse_frame(FIXTURE_MEDIA),
            Ok(Frame::Media(PayloadFrame {
                stream_sid: STREAM_SID.to_owned(),
                payload: vec![0xFF, 0x80, 0x00, 0x7E],
            }))
        );
    }

    #[test]
    fn full_twilio_start_frame_with_extra_fields_is_accepted() {
        let full = r#"{"event":"start","sequenceNumber":"1","streamSid":"MZ123","start":{"streamSid":"MZ123","accountSid":"AC000","callSid":"CA123","tracks":["inbound"],"mediaFormat":{"encoding":"audio/x-mulaw","sampleRate":8000,"channels":1},"customParameters":{"alias":"CALLER-42","masked":"91xxxxxx3210","tenant":"personal","session":"sess-1"}}}"#;
        assert_eq!(
            parse_frame(full),
            Ok(Frame::Start(StartFrame {
                stream_sid: STREAM_SID.to_owned(),
                call_sid: CALL_SID.to_owned(),
                custom_parameters: BTreeMap::from([
                    ("alias".to_owned(), "CALLER-42".to_owned()),
                    ("masked".to_owned(), "91xxxxxx3210".to_owned()),
                    ("session".to_owned(), "sess-1".to_owned()),
                    ("tenant".to_owned(), "personal".to_owned()),
                ]),
            }))
        );
    }

    #[test]
    fn full_twilio_stop_frame_with_stop_object_is_accepted() {
        let full = r#"{"event":"stop","sequenceNumber":"9","streamSid":"MZ123","stop":{"accountSid":"AC000","callSid":"CA123"}}"#;
        assert_eq!(
            parse_frame(full),
            Ok(Frame::Stop {
                stream_sid: Some(STREAM_SID.to_owned())
            })
        );
    }

    #[test]
    fn malformed_frames_are_rejected_without_panic() {
        assert!(matches!(parse_frame("not json"), Err(FrameError::Json(_))));
        assert!(matches!(parse_frame(""), Err(FrameError::Json(_))));
        assert!(matches!(parse_frame("null"), Err(FrameError::Json(_))));
        assert!(matches!(parse_frame("[]"), Err(FrameError::Json(_))));
        assert!(matches!(
            parse_frame(r#"{"event":"media"}"#),
            Err(FrameError::MissingField("media"))
        ));
        assert!(matches!(
            parse_frame(r#"{"event":"media","streamSid":"MZ123"}"#),
            Err(FrameError::MissingField("media"))
        ));
        assert!(matches!(
            parse_frame(r#"{"event":"media","streamSid":"MZ123","media":{}}"#),
            Err(FrameError::MissingField("media.payload"))
        ));
        assert!(matches!(
            parse_frame(r#"{"event":"media","streamSid":"MZ123","media":{"payload":""}}"#),
            Err(FrameError::InvalidPayload)
        ));
        assert!(matches!(
            parse_frame(r#"{"event":"media","streamSid":"MZ123","media":{"payload":"!!!"}}"#),
            Err(FrameError::InvalidPayload)
        ));
        assert!(matches!(
            parse_frame(r#"{"event":"media","media":{"payload":"/4AAfg=="}}"#),
            Err(FrameError::MissingField("streamSid"))
        ));
        assert!(matches!(
            parse_frame(r#"{"event":"start"}"#),
            Err(FrameError::MissingField("start"))
        ));
        assert!(matches!(
            parse_frame(r#"{"event":"start","start":{"streamSid":"MZ123"}}"#),
            Err(FrameError::MissingField("start.callSid"))
        ));
        assert!(matches!(
            parse_frame(r#"{"event":"start","start":{"streamSid":"","callSid":"CA123"}}"#),
            Err(FrameError::MissingField("start.streamSid"))
        ));
        assert!(matches!(
            parse_frame(
                r#"{"event":"start","start":{"streamSid":"MZ123","callSid":"CA123","customParameters":{"tenant":7}}}"#
            ),
            Err(FrameError::Json(_))
        ));
        assert!(matches!(
            parse_frame(r#"{"event":"mark","streamSid":"MZ123","mark":{}}"#),
            Err(FrameError::MissingField("mark.name"))
        ));
        assert_eq!(
            parse_frame(r#"{"event":"dtmf","digit":"1"}"#),
            Err(FrameError::UnknownEvent("dtmf".to_owned()))
        );
        // Garbage inputs never panic.
        for garbage in ["{", "}", "\u{0}", r#"{"event":1}"#, &"[".repeat(100)] {
            assert!(parse_frame(garbage).is_err());
        }
    }

    fn start_frame(tenant: &str, session: &str) -> StartFrame {
        StartFrame {
            stream_sid: STREAM_SID.to_owned(),
            call_sid: CALL_SID.to_owned(),
            custom_parameters: BTreeMap::from([
                ("alias".to_owned(), "CALLER-42".to_owned()),
                ("label".to_owned(), "Bhai".to_owned()),
                ("masked".to_owned(), "91xxxxxx3210".to_owned()),
                ("session".to_owned(), session.to_owned()),
                ("tenant".to_owned(), tenant.to_owned()),
            ]),
        }
    }

    #[test]
    fn bootstrap_reads_tenant_and_session_from_start_params() {
        let ctx = SessionContext::bootstrap(CALL_SID, &start_frame("personal", "sess-1"));
        assert_eq!(
            ctx,
            Ok(SessionContext {
                call_sid: CALL_SID.to_owned(),
                stream_sid: STREAM_SID.to_owned(),
                tenant: "personal".to_owned(),
                session: "sess-1".to_owned(),
                caller: CallerContext {
                    alias: ports::pii_vault::CallerAlias::new("CALLER-42"),
                    label: Some(ports::pii_vault::Label::new("Bhai")),
                    masked: "91xxxxxx3210".to_owned(),
                },
            })
        );
    }

    #[test]
    fn bootstrap_rejects_mismatched_call_sid_and_missing_params() {
        let mut wrong = start_frame("personal", "sess-1");
        wrong.call_sid = "CA999".to_owned();
        assert_eq!(
            SessionContext::bootstrap(CALL_SID, &wrong),
            Err(BootstrapError::CallSidMismatch)
        );
        assert_eq!(
            SessionContext::bootstrap(CALL_SID, &start_frame("", "sess-1")),
            Err(BootstrapError::MissingParameter("tenant"))
        );
        assert_eq!(
            SessionContext::bootstrap(CALL_SID, &start_frame("personal", "")),
            Err(BootstrapError::MissingParameter("session"))
        );
        let empty = StartFrame {
            stream_sid: STREAM_SID.to_owned(),
            call_sid: CALL_SID.to_owned(),
            custom_parameters: BTreeMap::new(),
        };
        assert_eq!(
            SessionContext::bootstrap(CALL_SID, &empty),
            Err(BootstrapError::MissingParameter("alias"))
        );
        let mut no_alias = start_frame("personal", "sess-1");
        no_alias.custom_parameters.remove("alias");
        assert_eq!(
            SessionContext::bootstrap(CALL_SID, &no_alias),
            Err(BootstrapError::MissingParameter("alias"))
        );
        let mut no_masked = start_frame("personal", "sess-1");
        no_masked.custom_parameters.remove("masked");
        assert_eq!(
            SessionContext::bootstrap(CALL_SID, &no_masked),
            Err(BootstrapError::MissingParameter("masked"))
        );
    }

    struct FakeTransport {
        inbound: mpsc::Receiver<Message>,
        outbound: mpsc::Sender<Message>,
    }

    #[async_trait]
    impl Transport for FakeTransport {
        async fn recv(&mut self) -> Option<Message> {
            self.inbound.recv().await
        }

        async fn send(&mut self, message: Message) -> bool {
            self.outbound.send(message).await.is_ok()
        }
    }

    async fn next_text(rx: &mut mpsc::Receiver<Message>) -> Option<String> {
        match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
            Ok(Some(Message::Text(text))) => Some(text.as_str().to_owned()),
            _ => None,
        }
    }

    #[tokio::test]
    async fn pump_echoes_audio_and_bootstraps_session_from_start() {
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let (ctx_tx, mut ctx_rx) = mpsc::channel(1);
        let factory: SessionFactory = Arc::new(move |ctx, mut inbound, outbound| {
            let ctx_tx = ctx_tx.clone();
            Box::pin(async move {
                if ctx_tx.send(ctx).await.is_err() {
                    return;
                }
                while let Some(frame) = inbound.recv().await {
                    if outbound.send(Outbound::Audio(frame.pcm)).await.is_err() {
                        break;
                    }
                }
            })
        });
        let mut transport = FakeTransport {
            inbound: in_rx,
            outbound: out_tx,
        };
        let handle =
            tokio::spawn(async move { serve_transport(&mut transport, CALL_SID, factory).await });

        assert!(in_tx
            .send(Message::Text(FIXTURE_CONNECTED.into()))
            .await
            .is_ok());
        assert!(in_tx
            .send(Message::Text(FIXTURE_START.into()))
            .await
            .is_ok());
        let ctx = tokio::time::timeout(Duration::from_secs(5), ctx_rx.recv()).await;
        assert!(matches!(
            ctx,
            Ok(Some(SessionContext { ref call_sid, ref tenant, ref session, .. }))
                if call_sid == CALL_SID && tenant == "personal" && session == "sess-1"
        ));

        // Malformed frame between media frames is skipped, not fatal.
        assert!(in_tx.send(Message::Text("not json".into())).await.is_ok());
        assert!(in_tx
            .send(Message::Text(FIXTURE_MEDIA.into()))
            .await
            .is_ok());
        let echoed = next_text(&mut out_rx).await;
        assert_eq!(echoed.as_deref(), Some(FIXTURE_MEDIA));

        assert!(in_tx.send(Message::Text(FIXTURE_STOP.into())).await.is_ok());
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))), "pump did not stop on stop");
    }

    #[tokio::test]
    async fn pump_sends_mark_frames() {
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let factory: SessionFactory = Arc::new(|_ctx, _inbound, outbound| {
            Box::pin(async move {
                let _ = outbound
                    .send(Outbound::Mark("briefing-done".to_owned()))
                    .await;
            })
        });
        let mut transport = FakeTransport {
            inbound: in_rx,
            outbound: out_tx,
        };
        let handle =
            tokio::spawn(async move { serve_transport(&mut transport, CALL_SID, factory).await });
        assert!(in_tx
            .send(Message::Text(FIXTURE_START.into()))
            .await
            .is_ok());
        let mark = next_text(&mut out_rx).await;
        assert_eq!(mark.as_deref(), Some(FIXTURE_MARK));
        // App finished -> outbound sender dropped -> pump ends on its own.
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
    }

    #[tokio::test]
    async fn pump_rejects_start_with_mismatched_call_sid() {
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, _out_rx) = mpsc::channel(16);
        let called = Arc::new(AtomicBool::new(false));
        let called_flag = Arc::clone(&called);
        let factory: SessionFactory = Arc::new(move |_ctx, _inbound, _outbound| {
            called_flag.store(true, Ordering::SeqCst);
            Box::pin(async {})
        });
        let mut transport = FakeTransport {
            inbound: in_rx,
            outbound: out_tx,
        };
        let bad_start = r#"{"event":"start","streamSid":"MZ123","start":{"streamSid":"MZ123","callSid":"CA999","customParameters":{"session":"s","tenant":"personal"}}}"#;
        assert!(in_tx.send(Message::Text(bad_start.into())).await.is_ok());
        assert!(in_tx.send(Message::Text(FIXTURE_STOP.into())).await.is_ok());
        let handle =
            tokio::spawn(async move { serve_transport(&mut transport, CALL_SID, factory).await });
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
        assert!(!called.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn noop_factory_keeps_stream_open_until_stop() {
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, _out_rx) = mpsc::channel(16);
        let mut transport = FakeTransport {
            inbound: in_rx,
            outbound: out_tx,
        };
        let factory = noop_factory();
        let handle =
            tokio::spawn(async move { serve_transport(&mut transport, CALL_SID, factory).await });
        assert!(in_tx
            .send(Message::Text(FIXTURE_START.into()))
            .await
            .is_ok());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !handle.is_finished(),
            "noop session must stay open after start"
        );
        assert!(in_tx
            .send(Message::Text(FIXTURE_MEDIA.into()))
            .await
            .is_ok());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!handle.is_finished(), "noop session must accept media");
        assert!(in_tx.send(Message::Text(FIXTURE_STOP.into())).await.is_ok());
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
    }

    #[test]
    fn outbound_audio_serializes_to_media_frame() {
        let pcm = mulaw::decode_all(&[0xFF, 0x80, 0x00, 0x7E]);
        let text = serialize_outbound(STREAM_SID, &Outbound::Audio(pcm));
        assert_eq!(text, FIXTURE_MEDIA);
    }

    #[tokio::test]
    async fn pump_gives_app_grace_to_clean_up_on_stop() {
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, _out_rx) = mpsc::channel(16);
        let cleaned = Arc::new(AtomicBool::new(false));
        let cleaned_flag = Arc::clone(&cleaned);
        let factory: SessionFactory = Arc::new(move |_ctx, mut inbound, _outbound| {
            let cleaned_flag = Arc::clone(&cleaned_flag);
            Box::pin(async move {
                while inbound.recv().await.is_some() {}
                tokio::time::sleep(Duration::from_millis(20)).await;
                cleaned_flag.store(true, Ordering::SeqCst);
            })
        });
        let mut transport = FakeTransport {
            inbound: in_rx,
            outbound: out_tx,
        };
        let handle =
            tokio::spawn(async move { serve_transport(&mut transport, CALL_SID, factory).await });
        assert!(in_tx
            .send(Message::Text(FIXTURE_START.into()))
            .await
            .is_ok());
        assert!(in_tx.send(Message::Text(FIXTURE_STOP.into())).await.is_ok());
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
        assert!(
            cleaned.load(Ordering::SeqCst),
            "app cleanup must finish before the pump returns"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn pump_aborts_app_that_ignores_shutdown_after_grace() {
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, _out_rx) = mpsc::channel(16);
        let factory: SessionFactory =
            Arc::new(|_ctx, _inbound, _outbound| Box::pin(std::future::pending::<()>()));
        let mut transport = FakeTransport {
            inbound: in_rx,
            outbound: out_tx,
        };
        let handle =
            tokio::spawn(async move { serve_transport(&mut transport, CALL_SID, factory).await });
        assert!(in_tx
            .send(Message::Text(FIXTURE_START.into()))
            .await
            .is_ok());
        assert!(in_tx.send(Message::Text(FIXTURE_STOP.into())).await.is_ok());
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(
            matches!(joined, Ok(Ok(()))),
            "stuck app must be aborted after the grace period"
        );
    }

    #[tokio::test]
    async fn pump_drops_inbound_when_app_stalls_and_still_sees_stop() {
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, _out_rx) = mpsc::channel(16);
        // App that never drains inbound (simulates a stalled bridge/room).
        let factory: SessionFactory = Arc::new(|_ctx, inbound, outbound| {
            Box::pin(async move {
                let _held = (inbound, outbound);
                std::future::pending::<()>().await;
            })
        });
        let mut transport = FakeTransport {
            inbound: in_rx,
            outbound: out_tx,
        };
        let handle =
            tokio::spawn(async move { serve_transport(&mut transport, CALL_SID, factory).await });
        assert!(in_tx
            .send(Message::Text(FIXTURE_START.into()))
            .await
            .is_ok());
        for _ in 0..(INBOUND_CAPACITY + 8) {
            assert!(in_tx
                .send(Message::Text(FIXTURE_MEDIA.into()))
                .await
                .is_ok());
        }
        assert!(in_tx.send(Message::Text(FIXTURE_STOP.into())).await.is_ok());
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(
            matches!(joined, Ok(Ok(()))),
            "full inbound queue must not block the pump"
        );
    }
}
