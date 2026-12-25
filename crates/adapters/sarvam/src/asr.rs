//! Streaming Sarvam Saaras v4 ASR client (feature `client`, T-027, ADR-024).
//!
//! Implements [`ports::asr::Asr`] over the verified realtime WebSocket
//! protocol: connect with `model=saaras%3Av4`, `language_code=hi-IN`,
//! `stream_type=fast`, `endpointing=vad`, `encoding=linear16`,
//! `sample_rate=16000`, `silence_duration_ms=500`, `mode=codemix`; send
//! `{event:audio_input}` messages with base64 PCM16 and `{event:end}` when the
//! audio input closes; receive `transcript.partial`, `transcript.final` and
//! `session.end` events.
//!
//! Partials and finals are forwarded to the consumer as they arrive. Transport
//! drops mid-utterance trigger a reconnect with exponential backoff: audio
//! received since the last final is kept in a bounded replay buffer and
//! replayed on the new connection, so no audio is lost beyond that buffer.
//!
//! The API key travels only in the WebSocket subprotocol
//! `api-subscription-key.<key>` and is never logged.

use std::collections::VecDeque;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use ports::asr::{
    Asr, AudioChunk, AudioStream, Error as AsrError, Event, Result as AsrResult, TranscriptStream,
    SAMPLE_RATE_HZ,
};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::{sleep, sleep_until, timeout, Instant};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::config::AsrSettings;

/// Connect/handshake timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Outbound send timeout.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// Bounded event channel between the session task and the consumer.
const EVENT_CHANNEL_CAPACITY: usize = 32;
/// Replay chunks are re-sent in 100 ms slices (16 kHz mono PCM16).
const REPLAY_CHUNK_BYTES: usize = 3_200;
/// Cap on preallocated replay buffer memory.
const REPLAY_PREALLOC_CAP: usize = 64 * 1024;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Streaming Sarvam ASR client (Saaras v4, `mode=codemix`).
pub struct Client {
    config: AsrSettings,
}

impl Client {
    /// Creates a client from validated configuration. Connections open lazily
    /// when [`Asr::stream`] is called.
    pub fn new(config: AsrSettings) -> Self {
        Self { config }
    }

    /// Configuration used by this client (API key redacted in `Debug`).
    pub fn config(&self) -> &AsrSettings {
        &self.config
    }
}

#[async_trait]
impl Asr for Client {
    async fn stream(&self, audio: AudioStream) -> AsrResult<TranscriptStream> {
        let socket = connect_socket(&self.config).await?;
        let (tx, rx) = mpsc::channel::<AsrResult<Event>>(EVENT_CHANNEL_CAPACITY);
        let config = self.config.clone();
        tokio::spawn(run_session(config, socket, audio, tx));
        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        Ok(Box::pin(stream))
    }
}

async fn connect_socket(config: &AsrSettings) -> AsrResult<Socket> {
    let mut request = config
        .ws_url()
        .into_client_request()
        .map_err(|_| AsrError::ServerError)?;
    let protocol = format!("api-subscription-key.{}", config.api_key());
    let header = HeaderValue::from_str(&protocol).map_err(|_| AsrError::AuthFailed)?;
    request
        .headers_mut()
        .insert("sec-websocket-protocol", header);
    match timeout(CONNECT_TIMEOUT, connect_async(request)).await {
        Ok(Ok((socket, _response))) => Ok(socket),
        Ok(Err(err)) => Err(map_connect_error(&err)),
        Err(_) => Err(AsrError::Timeout),
    }
}

/// Bounded byte queue for the in-progress utterance; when full the oldest
/// audio is dropped first.
struct UtteranceBuffer {
    bytes: VecDeque<u8>,
    max_bytes: usize,
}

impl UtteranceBuffer {
    fn new(max_bytes: usize) -> Self {
        let cap = max_bytes.min(REPLAY_PREALLOC_CAP);
        Self {
            bytes: VecDeque::with_capacity(cap),
            max_bytes: max_bytes.max(2),
        }
    }

    fn push(&mut self, byte: u8) {
        while self.bytes.len() >= self.max_bytes {
            let _ = self.bytes.pop_front();
        }
        self.bytes.push_back(byte);
    }

    fn push_samples(&mut self, samples: &[i16]) {
        for &sample in samples {
            for byte in sample.to_le_bytes() {
                self.push(byte);
            }
        }
    }

    fn clear(&mut self) {
        self.bytes.clear();
    }

    fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn replay_chunks(&self) -> Vec<Vec<u8>> {
        let mut chunks = Vec::new();
        let mut current = Vec::with_capacity(REPLAY_CHUNK_BYTES.min(self.bytes.len()));
        for &byte in &self.bytes {
            current.push(byte);
            if current.len() == REPLAY_CHUNK_BYTES {
                chunks.push(std::mem::take(&mut current));
                current.reserve(REPLAY_CHUNK_BYTES);
            }
        }
        if !current.is_empty() {
            chunks.push(current);
        }
        chunks
    }
}

fn push_chunk(buffer: &mut UtteranceBuffer, chunk: &AudioChunk) -> AsrResult<()> {
    if chunk.sample_rate_hz() != SAMPLE_RATE_HZ {
        return Err(AsrError::UnsupportedSampleRate);
    }
    buffer.push_samples(chunk.samples());
    Ok(())
}

enum ServerAction {
    Partial(String),
    Final(String),
    SessionEnd,
    Ignore,
    Error(AsrError),
}

fn parse_server_message(raw: &str) -> ServerAction {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return ServerAction::Error(AsrError::ServerError);
    };
    let kind = value
        .get("event")
        .and_then(Value::as_str)
        .or_else(|| value.get("type").and_then(Value::as_str));
    match kind {
        Some("transcript.partial") => {
            let text = value
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if text.is_empty() {
                ServerAction::Ignore
            } else {
                ServerAction::Partial(text.to_owned())
            }
        }
        Some("transcript.final") => ServerAction::Final(
            value
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_owned(),
        ),
        Some("session.end") => ServerAction::SessionEnd,
        Some("error") => ServerAction::Error(map_status(error_code(&value))),
        _ => ServerAction::Ignore,
    }
}

fn error_code(value: &Value) -> u16 {
    value
        .get("code")
        .or_else(|| value.pointer("/data/code"))
        .and_then(Value::as_u64)
        .and_then(|code| u16::try_from(code).ok())
        .unwrap_or(0)
}

async fn send_audio_bytes(socket: &mut Socket, pcm: &[u8]) -> AsrResult<()> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(pcm);
    let message = json!({
        "event": "audio_input",
        "audio": encoded,
        "sample_rate": SAMPLE_RATE_HZ,
        "encoding": "linear16",
    });
    send_json(socket, &message).await
}

async fn send_end(socket: &mut Socket) -> AsrResult<()> {
    send_json(socket, &json!({"event": "end"})).await
}

async fn send_json(socket: &mut Socket, value: &Value) -> AsrResult<()> {
    let text = serde_json::to_string(value).map_err(|_| AsrError::ServerError)?;
    match timeout(SEND_TIMEOUT, socket.send(Message::Text(text.into()))).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(AsrError::StreamDropped),
        Err(_) => Err(AsrError::Timeout),
    }
}

async fn send_replay(socket: &mut Socket, buffer: &UtteranceBuffer) -> AsrResult<()> {
    for chunk in buffer.replay_chunks() {
        send_audio_bytes(socket, &chunk).await?;
    }
    Ok(())
}

enum Step {
    Socket(Option<Result<Message, WsError>>),
    Audio(Option<AudioChunk>),
    ConsumerClosed,
    FinalizeTimeout,
}

enum ReconnectOutcome {
    Connected(Box<Socket>),
    ConnectFailed(AsrError),
    InputError(AsrError),
    ConsumerClosed,
}

/// Waits the attempt's backoff delay while draining audio into the replay
/// buffer, then tries one connection.
async fn reconnect_once(
    config: &AsrSettings,
    attempt: u32,
    audio: &mut AudioStream,
    input_done: &mut bool,
    buffer: &mut UtteranceBuffer,
    tx: &mpsc::Sender<AsrResult<Event>>,
) -> ReconnectOutcome {
    let sleeper = sleep(config.backoff_delay(attempt));
    tokio::pin!(sleeper);
    let mut elapsed = false;
    while !elapsed && !*input_done {
        if tx.is_closed() {
            return ReconnectOutcome::ConsumerClosed;
        }
        tokio::select! {
            _ = &mut sleeper => {
                elapsed = true;
            }
            chunk = audio.next() => match chunk {
                Some(chunk) => {
                    if let Err(err) = push_chunk(buffer, &chunk) {
                        return ReconnectOutcome::InputError(err);
                    }
                }
                None => {
                    *input_done = true;
                }
            },
        }
    }
    if !elapsed && *input_done {
        (&mut sleeper).await;
    }
    match connect_socket(config).await {
        Ok(socket) => ReconnectOutcome::Connected(Box::new(socket)),
        Err(err) => ReconnectOutcome::ConnectFailed(err),
    }
}

enum MessageOutcome {
    Continue,
    Reconnect,
    Done,
    ConsumerClosed,
}

async fn handle_ws_message(
    message: Message,
    buffer: &mut UtteranceBuffer,
    input_done: bool,
    end_sent: bool,
    tx: &mpsc::Sender<AsrResult<Event>>,
) -> MessageOutcome {
    let parsed = match message {
        Message::Text(text) => Some(parse_server_message(text.as_str())),
        Message::Binary(bytes) => std::str::from_utf8(&bytes).ok().map(parse_server_message),
        Message::Close(_) => return MessageOutcome::Reconnect,
        Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => return MessageOutcome::Continue,
    };
    match parsed {
        None => MessageOutcome::Continue,
        Some(ServerAction::Ignore) => MessageOutcome::Continue,
        Some(ServerAction::Partial(text)) => {
            let event = Event::Partial { text };
            if tx.send(Ok(event)).await.is_err() {
                MessageOutcome::ConsumerClosed
            } else {
                MessageOutcome::Continue
            }
        }
        Some(ServerAction::Final(text)) => {
            buffer.clear();
            if !text.is_empty() {
                let event = Event::Final { text };
                if tx.send(Ok(event)).await.is_err() {
                    return MessageOutcome::ConsumerClosed;
                }
            }
            if input_done && end_sent {
                MessageOutcome::Done
            } else {
                MessageOutcome::Continue
            }
        }
        Some(ServerAction::SessionEnd) => {
            if input_done {
                MessageOutcome::Done
            } else {
                MessageOutcome::Reconnect
            }
        }
        Some(ServerAction::Error(err)) => {
            let _ = tx.send(Err(err)).await;
            MessageOutcome::Done
        }
    }
}

async fn run_session(
    config: AsrSettings,
    initial_socket: Socket,
    mut audio: AudioStream,
    tx: mpsc::Sender<AsrResult<Event>>,
) {
    let mut socket: Option<Socket> = Some(initial_socket);
    let mut buffer = UtteranceBuffer::new(config.max_replay_bytes());
    let mut input_done = false;
    let mut end_sent = false;
    let mut replay_pending = false;
    let mut deadline: Option<Instant> = None;
    let mut reconnect_attempt: u32 = 0;
    let mut last_error = AsrError::StreamDropped;

    loop {
        if tx.is_closed() {
            break;
        }
        if socket.is_none() {
            reconnect_attempt = reconnect_attempt.saturating_add(1);
            if reconnect_attempt > config.reconnect_max_attempts() {
                let _ = tx.send(Err(last_error.clone())).await;
                break;
            }
            match reconnect_once(
                &config,
                reconnect_attempt,
                &mut audio,
                &mut input_done,
                &mut buffer,
                &tx,
            )
            .await
            {
                ReconnectOutcome::Connected(new_socket) => {
                    socket = Some(*new_socket);
                    replay_pending = true;
                    end_sent = false;
                    deadline = None;
                    last_error = AsrError::StreamDropped;
                }
                ReconnectOutcome::ConnectFailed(err) => {
                    last_error = err;
                    socket = None;
                    continue;
                }
                ReconnectOutcome::InputError(err) => {
                    let _ = tx.send(Err(err)).await;
                    break;
                }
                ReconnectOutcome::ConsumerClosed => break,
            }
        }
        if replay_pending {
            let sent = match socket.as_mut() {
                Some(ws) => send_replay(ws, &buffer).await.is_ok(),
                None => false,
            };
            if !sent {
                socket = None;
                continue;
            }
            replay_pending = false;
        }
        if input_done && !end_sent {
            let sent = match socket.as_mut() {
                Some(ws) => send_end(ws).await.is_ok(),
                None => false,
            };
            if !sent {
                socket = None;
                continue;
            }
            end_sent = true;
            deadline = Some(Instant::now() + config.finalize_timeout());
        }
        let step = {
            let Some(ws) = socket.as_mut() else {
                continue;
            };
            let next_socket = ws.next();
            tokio::pin!(next_socket);
            let closed = tx.closed();
            tokio::pin!(closed);
            if input_done {
                let wait_until =
                    deadline.unwrap_or_else(|| Instant::now() + config.finalize_timeout());
                tokio::select! {
                    _ = &mut closed => Step::ConsumerClosed,
                    message = &mut next_socket => Step::Socket(message),
                    _ = sleep_until(wait_until) => Step::FinalizeTimeout,
                }
            } else {
                let next_audio = audio.next();
                tokio::pin!(next_audio);
                tokio::select! {
                    _ = &mut closed => Step::ConsumerClosed,
                    message = &mut next_socket => Step::Socket(message),
                    chunk = &mut next_audio => Step::Audio(chunk),
                }
            }
        };
        match step {
            Step::ConsumerClosed => {
                break;
            }
            Step::FinalizeTimeout => {
                let _ = tx.send(Err(AsrError::Timeout)).await;
                break;
            }
            Step::Audio(None) => {
                input_done = true;
            }
            Step::Audio(Some(chunk)) => {
                if let Err(err) = push_chunk(&mut buffer, &chunk) {
                    let _ = tx.send(Err(err)).await;
                    break;
                }
                if chunk.is_empty() {
                    continue;
                }
                let sent = match socket.as_mut() {
                    Some(ws) => send_audio_bytes(ws, &chunk_bytes(&chunk)).await.is_ok(),
                    None => false,
                };
                if !sent {
                    socket = None;
                }
            }
            Step::Socket(None) => {
                socket = None;
                if input_done && end_sent && buffer.is_empty() {
                    break;
                }
            }
            Step::Socket(Some(Err(_))) => {
                socket = None;
            }
            Step::Socket(Some(Ok(message))) => {
                let had_event = match &message {
                    Message::Text(text) => !matches!(
                        parse_server_message(text.as_str()),
                        ServerAction::Ignore | ServerAction::Error(_)
                    ),
                    Message::Binary(bytes) => std::str::from_utf8(bytes).ok().is_some_and(|text| {
                        !matches!(
                            parse_server_message(text),
                            ServerAction::Ignore | ServerAction::Error(_)
                        )
                    }),
                    _ => false,
                };
                let outcome =
                    handle_ws_message(message, &mut buffer, input_done, end_sent, &tx).await;
                if had_event {
                    reconnect_attempt = 0;
                }
                match outcome {
                    MessageOutcome::Continue => {}
                    MessageOutcome::Reconnect => {
                        socket = None;
                    }
                    MessageOutcome::Done => break,
                    MessageOutcome::ConsumerClosed => {
                        break;
                    }
                }
            }
        }
    }
}

fn chunk_bytes(chunk: &AudioChunk) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(chunk.samples().len().saturating_mul(2));
    for &sample in chunk.samples() {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn map_connect_error(err: &WsError) -> AsrError {
    match err {
        WsError::Http(response) => map_status(response.status().as_u16()),
        WsError::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => AsrError::Timeout,
        WsError::Io(_) => AsrError::StreamDropped,
        _ => AsrError::ServerError,
    }
}

fn map_status(status: u16) -> AsrError {
    match status {
        401 | 403 => AsrError::AuthFailed,
        402 => AsrError::BudgetExceeded,
        408 => AsrError::Timeout,
        429 => AsrError::RateLimited,
        _ => AsrError::ServerError,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_messages_parse_partial_final_end_and_error() {
        assert!(matches!(
            parse_server_message(r#"{"event":"transcript.partial","text":" नमस्ते "}"#),
            ServerAction::Partial(text) if text == "नमस्ते"
        ));
        assert!(matches!(
            parse_server_message(r#"{"event":"transcript.partial","text":"  "}"#),
            ServerAction::Ignore
        ));
        assert!(matches!(
            parse_server_message(r#"{"event":"transcript.final","text":"नमस्ते, कैसे हो?"}"#),
            ServerAction::Final(text) if text == "नमस्ते, कैसे हो?"
        ));
        assert!(matches!(
            parse_server_message(r#"{"event":"session.end","audio_duration_s":1.2}"#),
            ServerAction::SessionEnd
        ));
        assert!(matches!(
            parse_server_message(r#"{"event":"error","code":429}"#),
            ServerAction::Error(AsrError::RateLimited)
        ));
        assert!(matches!(
            parse_server_message(r#"{"type":"error","data":{"code":401}}"#),
            ServerAction::Error(AsrError::AuthFailed)
        ));
        assert!(matches!(
            parse_server_message("not json"),
            ServerAction::Error(AsrError::ServerError)
        ));
        assert!(matches!(
            parse_server_message(r#"{"event":"unknown"}"#),
            ServerAction::Ignore
        ));
    }

    #[test]
    fn replay_buffer_is_bounded_and_chunks_on_100ms_boundaries() {
        let mut buffer = UtteranceBuffer::new(4_000);
        buffer.push_samples(&[1i16; 1_600]);
        assert_eq!(buffer.replay_chunks().len(), 1);
        assert_eq!(buffer.replay_chunks()[0].len(), 3_200);

        buffer.push_samples(&[2i16; 1_600]);
        let chunks = buffer.replay_chunks();
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].len(), 3_200);
        assert_eq!(chunks[1].len(), 800);
        let total: usize = chunks.iter().map(Vec::len).sum();
        assert_eq!(total, 4_000, "bounded at max_bytes");

        buffer.clear();
        assert!(buffer.is_empty());
        assert!(buffer.replay_chunks().is_empty());
    }

    #[test]
    fn push_chunk_rejects_non_16k_audio() {
        let mut buffer = UtteranceBuffer::new(1_000);
        let bad = AudioChunk::new(vec![1, 2], 8_000);
        assert_eq!(
            push_chunk(&mut buffer, &bad).err(),
            Some(AsrError::UnsupportedSampleRate)
        );
        assert!(buffer.is_empty());
        let good = AudioChunk::new(vec![1, -2], SAMPLE_RATE_HZ);
        assert!(push_chunk(&mut buffer, &good).is_ok());
        assert_eq!(buffer.bytes.len(), 4);
    }

    #[test]
    fn status_codes_map_to_typed_errors() {
        assert_eq!(map_status(401), AsrError::AuthFailed);
        assert_eq!(map_status(403), AsrError::AuthFailed);
        assert_eq!(map_status(402), AsrError::BudgetExceeded);
        assert_eq!(map_status(408), AsrError::Timeout);
        assert_eq!(map_status(429), AsrError::RateLimited);
        assert_eq!(map_status(500), AsrError::ServerError);
    }
}
