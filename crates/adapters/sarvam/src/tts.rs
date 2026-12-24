//! Streaming Sarvam Bulbul v4 Flash TTS client (feature `client`, T-028).
//!
//! Implements [`ports::tts::Tts`] over the verified WebSocket protocol
//! (`config` → `text` → `flush` → `audio`… → `event: final`). One persistent
//! connection is kept warm across sentences; changed voice parameters send a
//! fresh `config` before the next sentence, which the server applies
//! immediately (verified protocol note: a new `config` updates settings and
//! flushes the current buffer first). Audio messages are decoded to PCM16 mono
//! chunks and forwarded to the consumer as they arrive — never buffered into a
//! full utterance.
//!
//! The API key travels only in the WebSocket subprotocol
//! `api-subscription-key.<key>` (docs: browsers cannot set headers; the same
//! subprotocol auth was verified in T-025) and is never logged.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use ports::tts::{
    AudioChunk, AudioStream, Error as TtsError, Language, Request, Result as TtsResult, Tts,
    VoiceParams,
};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::sync::OwnedMutexGuard;
use tokio::time::timeout;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::config::{Config, DEFAULT_MODEL};

/// Connect/handshake timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Outbound send timeout.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// Proactively refresh a connection before the server's 60 s idle close
/// (verified docs: server closes an idle socket with error 408 after 60 s).
const IDLE_REUSE_LIMIT: Duration = Duration::from_secs(45);
/// Per-`text` message character limit documented by Sarvam.
const MAX_TEXT_CHARS: usize = 2_500;
/// Bounded chunk channel between the socket reader task and the consumer.
const CHUNK_CHANNEL_CAPACITY: usize = 64;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Streaming Sarvam TTS client (Bulbul v4 Flash).
pub struct Client {
    config: Config,
    connection: Arc<tokio::sync::Mutex<Option<Connection>>>,
}

impl Client {
    /// Creates a client from validated configuration. The TCP/WebSocket
    /// connection opens lazily on the first [`Tts::stream`] call.
    pub fn new(config: Config) -> Self {
        Self {
            config,
            connection: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    /// Configuration used by this client (API key redacted in `Debug`).
    pub fn config(&self) -> &Config {
        &self.config
    }

    fn ws_url(&self) -> String {
        let endpoint = self.config.ws_endpoint();
        let separator = if endpoint.contains('?') { '&' } else { '?' };
        let model = DEFAULT_MODEL.replace(':', "%3A");
        format!("{endpoint}{separator}model={model}&send_completion_event=true")
    }

    async fn connect(&self) -> TtsResult<Connection> {
        let mut request = self
            .ws_url()
            .into_client_request()
            .map_err(|_| TtsError::ServerError)?;
        let protocol = format!("api-subscription-key.{}", self.config.api_key());
        let header = HeaderValue::from_str(&protocol).map_err(|_| TtsError::AuthFailed)?;
        request
            .headers_mut()
            .insert("sec-websocket-protocol", header);
        let connected = timeout(CONNECT_TIMEOUT, connect_async(request)).await;
        let (socket, _response) = match connected {
            Ok(Ok(pair)) => pair,
            Ok(Err(err)) => return Err(map_connect_error(&err)),
            Err(_) => return Err(TtsError::Timeout),
        };
        Ok(Connection {
            socket,
            configured: None,
            last_used: Instant::now(),
        })
    }

    async fn prepare(&self, slot: &mut Option<Connection>, params: &VoiceParams) -> TtsResult<()> {
        if slot
            .as_ref()
            .is_some_and(|conn| conn.last_used.elapsed() > IDLE_REUSE_LIMIT)
        {
            *slot = None;
        }
        if slot.is_none() {
            *slot = Some(self.connect().await?);
        }
        let Some(conn) = slot.as_mut() else {
            return Err(TtsError::ServerError);
        };
        if conn.configured.as_ref() != Some(params) {
            let message = config_message(
                params,
                self.config.sample_rate_hz(),
                self.config.temperature(),
            );
            send_json(&mut conn.socket, &message).await?;
            conn.configured = Some(params.clone());
        }
        Ok(())
    }

    async fn send_synthesis(&self, slot: &mut Option<Connection>, text: &str) -> TtsResult<()> {
        let Some(conn) = slot.as_mut() else {
            return Err(TtsError::StreamDropped);
        };
        for part in split_text(text) {
            let message = json!({"type": "text", "data": {"text": part}});
            send_json(&mut conn.socket, &message).await?;
        }
        send_json(&mut conn.socket, &json!({"type": "flush"})).await
    }
}

#[async_trait]
impl Tts for Client {
    async fn stream(&self, req: &Request<'_>) -> TtsResult<AudioStream> {
        req.params.validate()?;
        let text = req.text.trim();
        if text.is_empty() {
            return Err(TtsError::InvalidParams("text must not be empty"));
        }
        let mut guard = self.connection.clone().lock_owned().await;
        let mut attempt = 0u8;
        loop {
            if attempt > 0 {
                *guard = None;
            }
            self.prepare(&mut guard, req.params).await?;
            match self.send_synthesis(&mut guard, text).await {
                Ok(()) => break,
                Err(_) if attempt == 0 => attempt = 1,
                Err(err) => return Err(err),
            }
        }
        if let Some(conn) = guard.as_mut() {
            conn.last_used = Instant::now();
        }
        let sample_rate_hz = self.config.sample_rate_hz();
        let (tx, rx) = mpsc::channel::<TtsResult<AudioChunk>>(CHUNK_CHANNEL_CAPACITY);
        tokio::spawn(read_chunks(guard, tx, sample_rate_hz));
        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        Ok(Box::pin(stream))
    }
}

struct Connection {
    socket: Socket,
    configured: Option<VoiceParams>,
    last_used: Instant,
}

enum ReadOutcome {
    Closed,
    Message(Option<Result<Message, WsError>>),
}

async fn read_chunks(
    mut guard: OwnedMutexGuard<Option<Connection>>,
    tx: mpsc::Sender<TtsResult<AudioChunk>>,
    sample_rate_hz: u32,
) {
    let mut leftover: Option<u8> = None;
    loop {
        let outcome = match guard.as_mut() {
            None => {
                drop(guard);
                let _ = tx.send(Err(TtsError::StreamDropped)).await;
                return;
            }
            Some(conn) => {
                let closed = tx.closed();
                tokio::pin!(closed);
                let next = conn.socket.next();
                tokio::pin!(next);
                tokio::select! {
                    _ = &mut closed => ReadOutcome::Closed,
                    message = &mut next => ReadOutcome::Message(message),
                }
            }
        };
        match outcome {
            ReadOutcome::Closed => {
                // Consumer dropped the stream (barge-in): close the socket so
                // the next synthesis starts clean instead of reading stale audio.
                *guard = None;
                return;
            }
            ReadOutcome::Message(None) => {
                *guard = None;
                drop(guard);
                let _ = tx.send(Err(TtsError::StreamDropped)).await;
                return;
            }
            ReadOutcome::Message(Some(Err(err))) => {
                *guard = None;
                drop(guard);
                let _ = tx.send(Err(map_stream_error(&err))).await;
                return;
            }
            ReadOutcome::Message(Some(Ok(Message::Text(text)))) => {
                match parse_server_message(text.as_str(), sample_rate_hz, &mut leftover) {
                    ServerAction::Audio(chunk) => {
                        if tx.send(Ok(chunk)).await.is_err() {
                            *guard = None;
                            return;
                        }
                    }
                    ServerAction::Final => {
                        if let Some(conn) = guard.as_mut() {
                            conn.last_used = Instant::now();
                        }
                        return;
                    }
                    ServerAction::Ignore => {}
                    ServerAction::Error(err) => {
                        *guard = None;
                        drop(guard);
                        let _ = tx.send(Err(err)).await;
                        return;
                    }
                }
            }
            ReadOutcome::Message(Some(Ok(Message::Binary(bytes)))) => {
                let parsed = std::str::from_utf8(&bytes)
                    .ok()
                    .map(|text| parse_server_message(text, sample_rate_hz, &mut leftover));
                match parsed {
                    Some(ServerAction::Audio(chunk)) => {
                        if tx.send(Ok(chunk)).await.is_err() {
                            *guard = None;
                            return;
                        }
                    }
                    Some(ServerAction::Final) => {
                        if let Some(conn) = guard.as_mut() {
                            conn.last_used = Instant::now();
                        }
                        return;
                    }
                    Some(ServerAction::Ignore) | None => {}
                    Some(ServerAction::Error(err)) => {
                        *guard = None;
                        drop(guard);
                        let _ = tx.send(Err(err)).await;
                        return;
                    }
                }
            }
            ReadOutcome::Message(Some(Ok(Message::Close(_)))) => {
                *guard = None;
                drop(guard);
                let _ = tx.send(Err(TtsError::StreamDropped)).await;
                return;
            }
            ReadOutcome::Message(Some(Ok(
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_),
            ))) => {}
        }
    }
}

enum ServerAction {
    Audio(AudioChunk),
    Final,
    Ignore,
    Error(TtsError),
}

fn parse_server_message(raw: &str, sample_rate_hz: u32, leftover: &mut Option<u8>) -> ServerAction {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return ServerAction::Error(TtsError::ServerError);
    };
    match value.get("type").and_then(Value::as_str) {
        Some("audio") => {
            let Some(encoded) = value.pointer("/data/audio").and_then(Value::as_str) else {
                return ServerAction::Error(TtsError::ServerError);
            };
            let Ok(mut bytes) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
                return ServerAction::Error(TtsError::ServerError);
            };
            if let Some(previous) = leftover.take() {
                let mut combined = Vec::with_capacity(bytes.len() + 1);
                combined.push(previous);
                combined.extend_from_slice(&bytes);
                bytes = combined;
            }
            let (pairs, remainder) = bytes.as_chunks::<2>();
            if let Some(byte) = remainder.first() {
                *leftover = Some(*byte);
            }
            let samples: Vec<i16> = pairs.iter().map(|pair| i16::from_le_bytes(*pair)).collect();
            if samples.is_empty() {
                ServerAction::Ignore
            } else {
                ServerAction::Audio(AudioChunk::new(samples, sample_rate_hz))
            }
        }
        Some("event") => {
            if value.pointer("/data/event_type").and_then(Value::as_str) == Some("final") {
                ServerAction::Final
            } else {
                ServerAction::Ignore
            }
        }
        Some("error") => {
            let code = value
                .pointer("/data/code")
                .and_then(Value::as_i64)
                .and_then(|value| u16::try_from(value).ok())
                .unwrap_or(0);
            ServerAction::Error(map_status(code))
        }
        _ => ServerAction::Ignore,
    }
}

fn config_message(params: &VoiceParams, sample_rate_hz: u32, temperature: f64) -> Value {
    let language_code = match params.language {
        Language::Hinglish | Language::Hindi => "hi-IN",
        Language::English => "en-IN",
    };
    json!({
        "type": "config",
        "data": {
            "language_code": language_code,
            "speaker": params.voice,
            "output_audio_codec": "linear16",
            "speech_sample_rate": sample_rate_hz,
            "pace": params.rate,
            "temperature": temperature,
        }
    })
}

async fn send_json(socket: &mut Socket, value: &Value) -> TtsResult<()> {
    let text = serde_json::to_string(value).map_err(|_| TtsError::ServerError)?;
    let sent = socket.send(Message::Text(text.into()));
    match timeout(SEND_TIMEOUT, sent).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(TtsError::StreamDropped),
        Err(_) => Err(TtsError::Timeout),
    }
}

fn split_text(text: &str) -> Vec<&str> {
    if text.chars().count() <= MAX_TEXT_CHARS {
        return vec![text];
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut count = 0usize;
    for (index, _) in text.char_indices() {
        if count == MAX_TEXT_CHARS {
            parts.push(&text[start..index]);
            start = index;
            count = 0;
        }
        count += 1;
    }
    if start < text.len() {
        parts.push(&text[start..]);
    }
    parts
}

fn map_connect_error(err: &WsError) -> TtsError {
    match err {
        WsError::Http(response) => map_status(response.status().as_u16()),
        WsError::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => TtsError::Timeout,
        WsError::Io(_) => TtsError::StreamDropped,
        _ => TtsError::ServerError,
    }
}

fn map_stream_error(err: &WsError) -> TtsError {
    match err {
        WsError::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => TtsError::Timeout,
        _ => TtsError::StreamDropped,
    }
}

fn map_status(status: u16) -> TtsError {
    match status {
        401 | 403 => TtsError::AuthFailed,
        402 => TtsError::BudgetExceeded,
        408 => TtsError::Timeout,
        429 => TtsError::RateLimited,
        _ => TtsError::ServerError,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_message_maps_voice_rate_language_and_defaults() {
        let hinglish = VoiceParams::new("shubh_enhi_ads", Language::Hinglish, 1.15);
        let message = config_message(&hinglish, 8_000, 0.6);
        assert_eq!(
            message.pointer("/type").and_then(Value::as_str),
            Some("config")
        );
        assert_eq!(
            message
                .pointer("/data/language_code")
                .and_then(Value::as_str),
            Some("hi-IN")
        );
        assert_eq!(
            message.pointer("/data/speaker").and_then(Value::as_str),
            Some("shubh_enhi_ads")
        );
        assert_eq!(
            message
                .pointer("/data/output_audio_codec")
                .and_then(Value::as_str),
            Some("linear16")
        );
        assert_eq!(
            message
                .pointer("/data/speech_sample_rate")
                .and_then(Value::as_u64),
            Some(8_000)
        );
        assert_eq!(
            message.pointer("/data/pace").and_then(Value::as_f64),
            Some(1.15)
        );
        assert_eq!(
            message.pointer("/data/temperature").and_then(Value::as_f64),
            Some(0.6)
        );

        let hindi = VoiceParams::new("aayan_hi_conversational", Language::Hindi, 0.8);
        assert_eq!(
            config_message(&hindi, 8_000, 0.6)
                .pointer("/data/language_code")
                .and_then(Value::as_str),
            Some("hi-IN")
        );
        let english = VoiceParams::new("shubh_en_ads", Language::English, 1.0);
        assert_eq!(
            config_message(&english, 8_000, 0.6)
                .pointer("/data/language_code")
                .and_then(Value::as_str),
            Some("en-IN")
        );
    }

    #[test]
    fn split_text_respects_character_limit_without_breaking_utf8() {
        let short = "नमस्ते, कैसे हो?";
        assert_eq!(split_text(short), vec![short]);

        let long = "क".repeat(MAX_TEXT_CHARS + 5);
        let parts = split_text(&long);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].chars().count(), MAX_TEXT_CHARS);
        assert_eq!(parts[1].chars().count(), 5);
        assert_eq!(parts.concat(), long);

        let exact = "a".repeat(MAX_TEXT_CHARS);
        assert_eq!(split_text(&exact).len(), 1);
    }

    #[test]
    fn server_messages_decode_audio_and_final() {
        let mut leftover = None;
        let pcm = [1i16, -2, 300, -400];
        let bytes: Vec<u8> = pcm.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        let raw = json!({"type": "audio", "data": {"audio": encoded}}).to_string();
        let chunk = match parse_server_message(&raw, 8_000, &mut leftover) {
            ServerAction::Audio(chunk) => Some(chunk),
            _ => None,
        };
        assert!(chunk.is_some());
        if let Some(chunk) = chunk {
            assert_eq!(chunk.samples(), &pcm);
            assert_eq!(chunk.sample_rate_hz(), 8_000);
        }
        let final_event = json!({"type": "event", "data": {"event_type": "final"}}).to_string();
        assert!(matches!(
            parse_server_message(&final_event, 8_000, &mut leftover),
            ServerAction::Final
        ));
        let error = json!({"type": "error", "data": {"code": 408, "message": "idle"}}).to_string();
        assert!(matches!(
            parse_server_message(&error, 8_000, &mut leftover),
            ServerAction::Error(TtsError::Timeout)
        ));
    }

    #[test]
    fn odd_byte_pcm_chunks_are_carried_across_messages() {
        let mut leftover = None;
        let first = base64::engine::general_purpose::STANDARD.encode([0x01u8]);
        let raw_first = json!({"type": "audio", "data": {"audio": first}}).to_string();
        assert!(matches!(
            parse_server_message(&raw_first, 8_000, &mut leftover),
            ServerAction::Ignore
        ));
        let second = base64::engine::general_purpose::STANDARD.encode([0x02u8]);
        let raw_second = json!({"type": "audio", "data": {"audio": second}}).to_string();
        let chunk = match parse_server_message(&raw_second, 8_000, &mut leftover) {
            ServerAction::Audio(chunk) => Some(chunk),
            _ => None,
        };
        assert!(chunk.is_some());
        if let Some(chunk) = chunk {
            assert_eq!(chunk.samples(), &[i16::from_le_bytes([0x01, 0x02])]);
        }
    }

    #[test]
    fn status_codes_map_to_typed_errors() {
        assert_eq!(map_status(401), TtsError::AuthFailed);
        assert_eq!(map_status(403), TtsError::AuthFailed);
        assert_eq!(map_status(402), TtsError::BudgetExceeded);
        assert_eq!(map_status(408), TtsError::Timeout);
        assert_eq!(map_status(429), TtsError::RateLimited);
        assert_eq!(map_status(500), TtsError::ServerError);
    }
}
