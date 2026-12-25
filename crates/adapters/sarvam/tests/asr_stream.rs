//! T-027 streaming ASR adapter tests against a local fake Sarvam WebSocket.
//!
//! No external credentials or network: the fake server implements the verified
//! realtime ASR protocol (`audio_input` → `transcript.partial` /
//! `transcript.final` / `session.end`), can drop the connection mid-utterance
//! and can close every connection to exercise reconnect backoff.

use std::collections::HashMap;
use std::io::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use ports::asr::{Asr, AudioChunk, AudioStream, Error as AsrError, Event, SAMPLE_RATE_HZ};
use sarvam::{AsrClient, AsrSettings};
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::handshake::server::{
    Request as HandshakeRequest, Response as HandshakeResponse,
};
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

type Ws = WebSocketStream<TcpStream>;

#[derive(Clone)]
enum Behavior {
    Happy { final_text: String },
    DropAfterFirstAudioThenHappy { final_text: String },
    ErrorOnFirstAudio { code: u16 },
    AlwaysClose,
}

#[derive(Default)]
struct ServerLog {
    connections: AtomicUsize,
    subprotocols: Mutex<Vec<String>>,
    queries: Mutex<Vec<String>>,
    audio_by_conn: Mutex<HashMap<usize, Vec<u8>>>,
    audio_messages: Mutex<Vec<Value>>,
    ends: AtomicUsize,
    connection_times: Mutex<Vec<Instant>>,
}

impl ServerLog {
    fn push(list: &Mutex<Vec<String>>, value: String) {
        if let Ok(mut guard) = list.lock() {
            guard.push(value);
        }
    }

    fn lock_vec<T: Clone>(list: &Mutex<Vec<T>>) -> Vec<T> {
        match list.lock() {
            Ok(guard) => guard.clone(),
            Err(_) => Vec::new(),
        }
    }

    fn push_audio(&self, index: usize, bytes: &[u8]) {
        if let Ok(mut map) = self.audio_by_conn.lock() {
            map.entry(index).or_default().extend_from_slice(bytes);
        }
    }

    fn audio_for(&self, index: usize) -> Vec<u8> {
        match self.audio_by_conn.lock() {
            Ok(map) => map.get(&index).cloned().unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    fn all_audio(&self) -> Vec<u8> {
        match self.audio_by_conn.lock() {
            Ok(map) => {
                let mut keys: Vec<usize> = map.keys().copied().collect();
                keys.sort_unstable();
                let mut out = Vec::new();
                for key in keys {
                    if let Some(bytes) = map.get(&key) {
                        out.extend_from_slice(bytes);
                    }
                }
                out
            }
            Err(_) => Vec::new(),
        }
    }

    fn subprotocols(&self) -> Vec<String> {
        Self::lock_vec(&self.subprotocols)
    }

    fn queries(&self) -> Vec<String> {
        Self::lock_vec(&self.queries)
    }

    fn audio_messages(&self) -> Vec<Value> {
        Self::lock_vec(&self.audio_messages)
    }

    fn connection_times(&self) -> Vec<Instant> {
        Self::lock_vec(&self.connection_times)
    }
}

async fn send_json(ws: &mut Ws, value: &Value) {
    let _ = ws.send(Message::Text(value.to_string().into())).await;
}

async fn next_json(ws: &mut Ws) -> Option<Value> {
    loop {
        let next = tokio::time::timeout(Duration::from_secs(5), ws.next()).await;
        match next {
            Ok(Some(Ok(Message::Text(text)))) => {
                if let Ok(value) = serde_json::from_str::<Value>(text.as_str()) {
                    return Some(value);
                }
            }
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
            _ => return None,
        }
    }
}

fn decode_audio(value: &Value) -> Vec<u8> {
    value
        .get("audio")
        .and_then(Value::as_str)
        .and_then(|encoded| {
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .ok()
        })
        .unwrap_or_default()
}

async fn serve_happy(ws: &mut Ws, log: Arc<ServerLog>, index: usize, final_text: &str) {
    let mut partial_sent = false;
    while let Some(value) = next_json(ws).await {
        match value.get("event").and_then(Value::as_str) {
            Some("audio_input") => {
                if let Ok(mut messages) = log.audio_messages.lock() {
                    messages.push(value.clone());
                }
                let bytes = decode_audio(&value);
                log.push_audio(index, &bytes);
                if !partial_sent {
                    partial_sent = true;
                    send_json(ws, &json!({"event": "transcript.partial", "text": "नमस्ते"})).await;
                }
            }
            Some("end") => {
                log.ends.fetch_add(1, Ordering::SeqCst);
                send_json(
                    ws,
                    &json!({"event": "transcript.final", "text": final_text}),
                )
                .await;
                send_json(
                    ws,
                    &json!({"event": "session.end", "audio_duration_s": 1.0}),
                )
                .await;
                let _ = ws.close(None).await;
                return;
            }
            _ => {}
        }
    }
}

async fn spawn_server(behavior: Behavior) -> (String, Arc<ServerLog>, JoinHandle<()>) {
    let log = Arc::new(ServerLog::default());
    let listener = TcpListener::bind("127.0.0.1:0").await;
    let Ok(listener) = listener else {
        return (String::new(), log, tokio::spawn(async {}));
    };
    let Ok(addr) = listener.local_addr() else {
        return (String::new(), log, tokio::spawn(async {}));
    };
    let url = format!("ws://{addr}/speech-to-text-realtime/ws");
    let server_log = log.clone();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let index = server_log.connections.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut times) = server_log.connection_times.lock() {
                times.push(Instant::now());
            }
            let log_for_conn = server_log.clone();
            let behavior_for_conn = behavior.clone();
            tokio::spawn(async move {
                let callback_log = log_for_conn.clone();
                let ws = accept_hdr_async(
                    stream,
                    move |request: &HandshakeRequest, mut response: HandshakeResponse| {
                        if let Some(protocol) = request
                            .headers()
                            .get("sec-websocket-protocol")
                            .and_then(|value| value.to_str().ok())
                        {
                            ServerLog::push(&callback_log.subprotocols, protocol.to_owned());
                            if let Ok(value) = HeaderValue::from_str(protocol) {
                                response
                                    .headers_mut()
                                    .insert("sec-websocket-protocol", value);
                            }
                        }
                        ServerLog::push(
                            &callback_log.queries,
                            request.uri().query().unwrap_or("").to_owned(),
                        );
                        Ok(response)
                    },
                )
                .await;
                let Ok(mut ws) = ws else {
                    return;
                };
                match behavior_for_conn {
                    Behavior::Happy { final_text } => {
                        serve_happy(&mut ws, log_for_conn, index, &final_text).await;
                    }
                    Behavior::DropAfterFirstAudioThenHappy { final_text } => {
                        if index == 0 {
                            if let Some(value) = next_json(&mut ws).await {
                                let bytes = decode_audio(&value);
                                log_for_conn.push_audio(index, &bytes);
                                send_json(
                                    &mut ws,
                                    &json!({"event": "transcript.partial", "text": "नमस्ते"}),
                                )
                                .await;
                            }
                            let _ = ws.close(None).await;
                            return;
                        }
                        serve_happy(&mut ws, log_for_conn, index, &final_text).await;
                    }
                    Behavior::ErrorOnFirstAudio { code } => {
                        if next_json(&mut ws).await.is_some() {
                            send_json(&mut ws, &json!({"event": "error", "code": code})).await;
                        }
                        let _ = ws.close(None).await;
                    }
                    Behavior::AlwaysClose => {
                        let _ = ws.close(None).await;
                    }
                }
            });
        }
    });
    (url, log, handle)
}

fn config_for(url: &str, base_ms: u64, max_ms: u64, attempts: u32) -> Option<AsrSettings> {
    AsrSettings::new("test-key")
        .and_then(|config| config.with_endpoint(format!("{url}?x=1")))
        .and_then(|config| {
            config.with_reconnect_policy(
                Duration::from_millis(base_ms),
                Duration::from_millis(max_ms),
                attempts,
            )
        })
        .ok()
}

fn chunk_from_bytes(bytes: &[u8]) -> AudioChunk {
    let (pairs, _) = bytes.as_chunks::<2>();
    let samples: Vec<i16> = pairs.iter().map(|pair| i16::from_le_bytes(*pair)).collect();
    AudioChunk::new(samples, SAMPLE_RATE_HZ)
}

fn pcm_bytes(samples: &[i16]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect()
}

#[tokio::test]
async fn streams_partial_before_end_and_sends_verified_protocol() {
    let (url, log, handle) = spawn_server(Behavior::Happy {
        final_text: "नमस्ते, कैसे हो?".to_owned(),
    })
    .await;
    assert!(!url.is_empty(), "fake server failed to bind");
    let Some(config) = config_for(&url, 10, 40, 3) else {
        handle.abort();
        return;
    };
    let client = AsrClient::new(config);

    let (audio_tx, audio_rx) = mpsc::channel::<AudioChunk>(4);
    let audio: AudioStream = Box::pin(futures_util::stream::unfold(
        audio_rx,
        |mut rx| async move { rx.recv().await.map(|chunk| (chunk, rx)) },
    ));
    let started = Instant::now();
    let stream = client.stream(audio).await;
    assert!(stream.is_ok(), "stream failed: {:?}", stream.as_ref().err());
    let Ok(mut stream) = stream else {
        handle.abort();
        return;
    };

    let first_pcm = pcm_bytes(&[1i16, -2, 3, -4]);
    assert!(audio_tx.send(chunk_from_bytes(&first_pcm)).await.is_ok());
    // The partial must arrive while the audio input is still open/streaming.
    let first = tokio::time::timeout(Duration::from_secs(2), stream.next()).await;
    assert!(
        matches!(first, Ok(Some(Ok(Event::Partial { .. })))),
        "expected partial before input closed, got {first:?}"
    );
    let partial_ms = started.elapsed().as_secs_f64() * 1000.0;

    let second_pcm = pcm_bytes(&[5i16; 320]);
    let mut expected = first_pcm.clone();
    expected.extend_from_slice(&second_pcm);
    assert!(audio_tx.send(chunk_from_bytes(&second_pcm)).await.is_ok());
    drop(audio_tx);

    let mut finals = Vec::new();
    let mut stream_error: Option<AsrError> = None;
    while let Some(item) = stream.next().await {
        match item {
            Ok(Event::Final { text }) => finals.push(text),
            Ok(Event::Partial { .. }) => {}
            Err(err) => {
                stream_error = Some(err);
                break;
            }
        }
    }
    assert!(stream_error.is_none(), "stream errored: {stream_error:?}");
    assert_eq!(finals, vec!["नमस्ते, कैसे हो?".to_owned()]);

    let queries = log.queries();
    assert_eq!(queries.len(), 1);
    let query = &queries[0];
    assert!(query.contains("language_code=hi-IN"));
    assert!(query.contains("model=saaras%3Av4"));
    assert!(query.contains("stream_type=fast"));
    assert!(query.contains("endpointing=vad"));
    assert!(query.contains("encoding=linear16"));
    assert!(query.contains("sample_rate=16000"));
    assert!(query.contains("silence_duration_ms=500"));
    assert!(query.contains("mode=codemix"));
    assert_eq!(log.subprotocols(), vec!["api-subscription-key.test-key"]);
    let messages = log.audio_messages();
    assert!(!messages.is_empty());
    assert_eq!(
        messages[0].get("sample_rate").and_then(Value::as_u64),
        Some(16_000)
    );
    assert_eq!(
        messages[0].get("encoding").and_then(Value::as_str),
        Some("linear16")
    );
    assert_eq!(log.all_audio(), expected);
    assert_eq!(log.ends.load(Ordering::SeqCst), 1);
    let _ = writeln!(
        std::io::stderr().lock(),
        "asr_stream_timing: first_partial_ms={partial_ms:.2} final_text=नमस्ते,_कैसे_हो? audio_bytes={}",
        expected.len()
    );
    handle.abort();
}

#[tokio::test]
async fn reconnect_replays_buffered_utterance_without_audio_loss() {
    let (url, log, handle) = spawn_server(Behavior::DropAfterFirstAudioThenHappy {
        final_text: "नमस्ते, कैसे हो?".to_owned(),
    })
    .await;
    assert!(!url.is_empty(), "fake server failed to bind");
    let Some(config) = config_for(&url, 20, 80, 3) else {
        handle.abort();
        return;
    };
    let client = AsrClient::new(config);
    let (audio_tx, audio_rx) = mpsc::channel::<AudioChunk>(4);
    let audio: AudioStream = Box::pin(futures_util::stream::unfold(
        audio_rx,
        |mut rx| async move { rx.recv().await.map(|chunk| (chunk, rx)) },
    ));
    let stream = client.stream(audio).await;
    assert!(stream.is_ok(), "stream failed: {:?}", stream.as_ref().err());
    let Ok(mut stream) = stream else {
        handle.abort();
        return;
    };

    let first_pcm = pcm_bytes(&[10i16, -20, 30, -40]);
    assert!(audio_tx.send(chunk_from_bytes(&first_pcm)).await.is_ok());
    let first = tokio::time::timeout(Duration::from_secs(2), stream.next()).await;
    assert!(
        matches!(first, Ok(Some(Ok(Event::Partial { .. })))),
        "expected partial from first connection, got {first:?}"
    );
    let second_pcm = pcm_bytes(&[50i16; 400]);
    assert!(audio_tx.send(chunk_from_bytes(&second_pcm)).await.is_ok());
    drop(audio_tx);

    let mut finals = Vec::new();
    let mut partials = 1usize;
    let mut stream_error: Option<AsrError> = None;
    while let Some(item) = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .unwrap_or(None)
    {
        match item {
            Ok(Event::Final { text }) => finals.push(text),
            Ok(Event::Partial { .. }) => partials += 1,
            Err(err) => {
                stream_error = Some(err);
                break;
            }
        }
    }
    assert!(
        stream_error.is_none(),
        "stream errored after reconnect: {stream_error:?}"
    );
    assert_eq!(finals, vec!["नमस्ते, कैसे हो?".to_owned()]);
    assert_eq!(log.connections.load(Ordering::SeqCst), 2, "one reconnect");
    let first_conn = log.audio_for(0);
    let resumed_conn = log.audio_for(1);
    assert_eq!(first_conn, first_pcm, "first chunk reached connection 1");
    let mut expected = first_pcm;
    expected.extend_from_slice(&second_pcm);
    assert_eq!(
        resumed_conn, expected,
        "replayed buffer + live audio after reconnect must cover the full utterance"
    );
    assert_eq!(
        log.ends.load(Ordering::SeqCst),
        1,
        "end sent on resumed session"
    );
    assert!(partials >= 1);
    handle.abort();
}

#[tokio::test]
async fn reconnect_backoff_caps_attempts_and_reports_drop() {
    let (url, log, handle) = spawn_server(Behavior::AlwaysClose).await;
    assert!(!url.is_empty(), "fake server failed to bind");
    // Initial connection + 3 reconnect attempts; backoff 10, 20, 40 ms.
    let Some(config) = config_for(&url, 10, 40, 3) else {
        handle.abort();
        return;
    };
    let client = AsrClient::new(config);
    let audio: AudioStream = Box::pin(futures_util::stream::pending());
    let stream = client.stream(audio).await;
    assert!(
        stream.is_ok(),
        "initial connect failed: {:?}",
        stream.as_ref().err()
    );
    let Ok(mut stream) = stream else {
        handle.abort();
        return;
    };
    let item = tokio::time::timeout(Duration::from_secs(2), stream.next()).await;
    assert!(
        matches!(item, Ok(Some(Err(AsrError::StreamDropped)))),
        "expected StreamDropped after attempts exhausted, got {item:?}"
    );
    assert_eq!(log.connections.load(Ordering::SeqCst), 4);
    let times = log.connection_times();
    assert_eq!(times.len(), 4);
    if times.len() == 4 {
        let gaps: Vec<u128> = times
            .windows(2)
            .map(|pair| pair[1].duration_since(pair[0]).as_millis())
            .collect();
        assert!(gaps[0] >= 5, "first backoff too short: {gaps:?}");
        assert!(gaps[1] >= 10, "second backoff too short: {gaps:?}");
        assert!(gaps[2] >= 25, "third backoff too short: {gaps:?}");
        let _ = writeln!(
            std::io::stderr().lock(),
            "asr_reconnect_backoff_gaps_ms={gaps:?} attempts=3"
        );
    }
    handle.abort();
}

#[tokio::test]
async fn server_error_event_maps_to_typed_error() {
    let (url, _log, handle) = spawn_server(Behavior::ErrorOnFirstAudio { code: 429 }).await;
    assert!(!url.is_empty(), "fake server failed to bind");
    let Some(config) = config_for(&url, 10, 40, 2) else {
        handle.abort();
        return;
    };
    let client = AsrClient::new(config);
    let (audio_tx, audio_rx) = mpsc::channel::<AudioChunk>(2);
    let audio: AudioStream = Box::pin(futures_util::stream::unfold(
        audio_rx,
        |mut rx| async move { rx.recv().await.map(|chunk| (chunk, rx)) },
    ));
    let stream = client.stream(audio).await;
    assert!(stream.is_ok());
    let Ok(mut stream) = stream else {
        handle.abort();
        return;
    };
    let _ = audio_tx
        .send(AudioChunk::new(vec![1, 2, 3, 4], SAMPLE_RATE_HZ))
        .await;
    let item = tokio::time::timeout(Duration::from_secs(2), stream.next()).await;
    assert!(matches!(item, Ok(Some(Err(AsrError::RateLimited)))));
    handle.abort();
}

#[tokio::test]
async fn unsupported_sample_rate_is_rejected() {
    let (url, _log, handle) = spawn_server(Behavior::Happy {
        final_text: "unused".to_owned(),
    })
    .await;
    assert!(!url.is_empty(), "fake server failed to bind");
    let Some(config) = config_for(&url, 10, 40, 2) else {
        handle.abort();
        return;
    };
    let client = AsrClient::new(config);
    let (audio_tx, audio_rx) = mpsc::channel::<AudioChunk>(2);
    let audio: AudioStream = Box::pin(futures_util::stream::unfold(
        audio_rx,
        |mut rx| async move { rx.recv().await.map(|chunk| (chunk, rx)) },
    ));
    let stream = client.stream(audio).await;
    assert!(stream.is_ok());
    let Ok(mut stream) = stream else {
        handle.abort();
        return;
    };
    let _ = audio_tx.send(AudioChunk::new(vec![1, 2], 8_000)).await;
    let item = tokio::time::timeout(Duration::from_secs(2), stream.next()).await;
    assert!(matches!(
        item,
        Ok(Some(Err(AsrError::UnsupportedSampleRate)))
    ));
    handle.abort();
}
