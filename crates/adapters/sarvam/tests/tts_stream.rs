//! T-028 streaming TTS adapter tests against a local fake Sarvam WebSocket.
//!
//! No external credentials or network: the fake server implements the
//! verified `config` → `text` → `flush` → `audio`… → `event: final` protocol
//! and gates the second audio chunk on the test consumer acknowledging the
//! first. If the adapter buffered a full utterance, `stream.next()` would
//! never resolve before `final` and the test would time out.

use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use ports::tts::{
    Error as TtsError, Language, Request, Tts, VoiceParams, TELEPHONY_SAMPLE_RATE_HZ,
};
use sarvam::{Config, TtsClient};
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::handshake::server::{
    Request as HandshakeRequest, Response as HandshakeResponse,
};
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

type Ws = WebSocketStream<TcpStream>;

#[derive(Default)]
struct ServerLog {
    connections: AtomicUsize,
    subprotocols: Mutex<Vec<String>>,
    queries: Mutex<Vec<String>>,
    configs: Mutex<Vec<Value>>,
    texts: Mutex<Vec<String>>,
    events: Mutex<Vec<String>>,
    flushes: AtomicUsize,
}

impl ServerLog {
    fn push(list: &Mutex<Vec<String>>, value: String) {
        if let Ok(mut guard) = list.lock() {
            guard.push(value);
        }
    }

    fn configs(&self) -> Vec<Value> {
        self.configs
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn texts(&self) -> Vec<String> {
        self.texts
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn events(&self) -> Vec<String> {
        self.events
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn subprotocols(&self) -> Vec<String> {
        self.subprotocols
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn queries(&self) -> Vec<String> {
        self.queries
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

async fn send_audio(ws: &mut Ws, samples: &[i16]) -> bool {
    let bytes: Vec<u8> = samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    let message = json!({"type": "audio", "data": {"audio": encoded}}).to_string();
    ws.send(Message::Text(message.into())).await.is_ok()
}

async fn send_final(ws: &mut Ws) -> bool {
    let message = json!({"type": "event", "data": {"event_type": "final"}}).to_string();
    ws.send(Message::Text(message.into())).await.is_ok()
}

async fn serve_connection(mut ws: Ws, log: Arc<ServerLog>, ack: Option<oneshot::Receiver<()>>) {
    let mut ack = ack;
    loop {
        let next = tokio::time::timeout(Duration::from_secs(5), ws.next()).await;
        let message = match next {
            Ok(Some(Ok(message))) => message,
            _ => return,
        };
        let Message::Text(text) = message else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else {
            continue;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("config") => {
                ServerLog::push(&log.events, "config".to_owned());
                if let Some(data) = value.get("data") {
                    if let Ok(mut list) = log.configs.lock() {
                        list.push(data.clone());
                    }
                }
            }
            Some("text") => {
                ServerLog::push(&log.events, "text".to_owned());
                if let Some(chunk) = value.pointer("/data/text").and_then(Value::as_str) {
                    ServerLog::push(&log.texts, chunk.to_owned());
                }
            }
            Some("flush") => {
                ServerLog::push(&log.events, "flush".to_owned());
                let index = log.flushes.fetch_add(1, Ordering::SeqCst);
                if index == 0 {
                    if !send_audio(&mut ws, &[1i16; 160]).await {
                        return;
                    }
                    if let Some(rx) = ack.take() {
                        let _ = tokio::time::timeout(Duration::from_secs(2), rx).await;
                    }
                    if !send_audio(&mut ws, &[2i16; 80]).await {
                        return;
                    }
                    if !send_audio(&mut ws, &[3i16; 64]).await {
                        return;
                    }
                } else {
                    if !send_audio(&mut ws, &[4i16; 100]).await {
                        return;
                    }
                    if !send_audio(&mut ws, &[5i16; 60]).await {
                        return;
                    }
                }
                if !send_final(&mut ws).await {
                    return;
                }
            }
            _ => {}
        }
    }
}

async fn spawn_server(
    ack: Option<oneshot::Receiver<()>>,
) -> (String, Arc<ServerLog>, JoinHandle<()>) {
    let log = Arc::new(ServerLog::default());
    let listener = TcpListener::bind("127.0.0.1:0").await;
    let Ok(listener) = listener else {
        return (String::new(), log, tokio::spawn(async {}));
    };
    let Ok(addr) = listener.local_addr() else {
        return (String::new(), log, tokio::spawn(async {}));
    };
    let url = format!("ws://{addr}/text-to-speech/ws");
    let server_log = log.clone();
    let handle = tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        server_log.connections.fetch_add(1, Ordering::SeqCst);
        let callback_log = server_log.clone();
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
        let Ok(ws) = ws else {
            return;
        };
        serve_connection(ws, server_log, ack).await;
    });
    (url, log, handle)
}

fn elapsed_ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

#[tokio::test]
async fn streams_chunks_before_final_reuses_connection_and_applies_param_change() {
    let (ack_tx, ack_rx) = oneshot::channel();
    let (url, log, handle) = spawn_server(Some(ack_rx)).await;
    assert!(!url.is_empty(), "fake server failed to bind");
    let config = Config::new("test-key").and_then(|config| config.with_endpoint(url));
    assert!(config.is_ok());
    let Ok(config) = config else {
        handle.abort();
        return;
    };
    let client = TtsClient::new(config);

    let params_one = VoiceParams::new("shubh_enhi_ads", Language::Hinglish, 1.0);
    let sent_at = Instant::now();
    let stream_one = client
        .stream(&Request {
            text: "नमस्ते, कैसे हो?",
            params: &params_one,
        })
        .await;
    assert!(
        stream_one.is_ok(),
        "stream_one failed: {:?}",
        stream_one.as_ref().err()
    );
    let mut chunks = Vec::new();
    let mut timing_ms = Vec::new();
    let mut stream_failed = false;
    if let Ok(mut stream) = stream_one {
        let first = tokio::time::timeout(Duration::from_secs(2), stream.next()).await;
        let first_chunk = match first {
            Ok(Some(Ok(chunk))) => Some(chunk),
            _ => None,
        };
        assert!(
            first_chunk.is_some(),
            "first chunk must arrive before final while server waits for ack"
        );
        if let Some(chunk) = first_chunk {
            timing_ms.push(elapsed_ms(sent_at));
            chunks.push(chunk);
            // Unblocks the server to emit remaining chunks and `final`.
            let _ = ack_tx.send(());
            while let Some(item) = stream.next().await {
                match item {
                    Ok(chunk) => {
                        timing_ms.push(elapsed_ms(sent_at));
                        chunks.push(chunk);
                    }
                    Err(_) => {
                        stream_failed = true;
                        break;
                    }
                }
            }
        }
    }
    assert!(!stream_failed, "first stream errored");
    assert_eq!(chunks.len(), 3);
    assert_eq!(
        chunks
            .iter()
            .map(|chunk| chunk.samples().len())
            .collect::<Vec<_>>(),
        vec![160, 80, 64]
    );
    assert!(chunks
        .iter()
        .all(|chunk| chunk.sample_rate_hz() == TELEPHONY_SAMPLE_RATE_HZ));

    // Hot path param change: same warm connection, new config before next text.
    let params_two = VoiceParams::new("aayan_hi_conversational", Language::Hindi, 1.25);
    let stream_two = client
        .stream(&Request {
            text: "दूसरा वाक्य।",
            params: &params_two,
        })
        .await;
    assert!(stream_two.is_ok());
    let mut second_chunks = 0usize;
    if let Ok(mut stream) = stream_two {
        while let Some(item) = stream.next().await {
            if item.is_ok() {
                second_chunks += 1;
            }
        }
    }
    assert_eq!(second_chunks, 2);

    // Same params again: no redundant config message.
    let stream_three = client
        .stream(&Request {
            text: "तीसरा वाक्य।",
            params: &params_two,
        })
        .await;
    assert!(stream_three.is_ok());
    let mut third_chunks = 0usize;
    if let Ok(mut stream) = stream_three {
        while let Some(item) = stream.next().await {
            if item.is_ok() {
                third_chunks += 1;
            }
        }
    }
    assert_eq!(third_chunks, 2);

    assert_eq!(log.connections.load(Ordering::SeqCst), 1);
    assert_eq!(
        log.events(),
        vec!["config", "text", "flush", "config", "text", "flush", "text", "flush"]
    );
    assert_eq!(
        log.texts(),
        vec!["नमस्ते, कैसे हो?", "दूसरा वाक्य।", "तीसरा वाक्य।"]
    );
    let configs = log.configs();
    assert_eq!(configs.len(), 2);
    assert_eq!(configs[0]["speaker"], "shubh_enhi_ads");
    assert_eq!(configs[0]["pace"], 1.0);
    assert_eq!(configs[0]["language_code"], "hi-IN");
    assert_eq!(configs[0]["output_audio_codec"], "linear16");
    assert_eq!(configs[0]["speech_sample_rate"], 8000);
    assert_eq!(configs[1]["speaker"], "aayan_hi_conversational");
    assert_eq!(configs[1]["pace"], 1.25);
    assert_eq!(configs[1]["language_code"], "hi-IN");
    let subprotocols = log.subprotocols();
    assert_eq!(subprotocols, vec!["api-subscription-key.test-key"]);
    let queries = log.queries();
    assert_eq!(queries.len(), 1);
    assert!(queries[0].contains("model=bulbul%3Av4-flash"));
    assert!(queries[0].contains("send_completion_event=true"));

    let total = timing_ms.last().copied().unwrap_or(0.0);
    let _ = writeln!(
        std::io::stderr().lock(),
        "tts_chunk_timing: chunks=3 first_chunk_ms={:.2} chunk2_ms={:.2} final_ms={:.2} total_ms={:.2} (first chunk delivered before server sent chunks 2-3 and final)",
        timing_ms.first().copied().unwrap_or(0.0),
        timing_ms.get(1).copied().unwrap_or(0.0),
        timing_ms.get(2).copied().unwrap_or(0.0),
        total
    );
    handle.abort();
}

#[tokio::test]
async fn server_error_message_maps_to_typed_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await;
    assert!(listener.is_ok());
    let Ok(listener) = listener else {
        return;
    };
    let Ok(addr) = listener.local_addr() else {
        return;
    };
    let handle = tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let ws = accept_hdr_async(
            stream,
            |request: &HandshakeRequest, mut response: HandshakeResponse| {
                if let Some(protocol) = request
                    .headers()
                    .get("sec-websocket-protocol")
                    .and_then(|value| value.to_str().ok())
                {
                    if let Ok(value) = HeaderValue::from_str(protocol) {
                        response
                            .headers_mut()
                            .insert("sec-websocket-protocol", value);
                    }
                }
                Ok(response)
            },
        )
        .await;
        let Ok(mut ws) = ws else {
            return;
        };
        loop {
            let next = tokio::time::timeout(Duration::from_secs(5), ws.next()).await;
            let Ok(Some(Ok(Message::Text(text)))) = next else {
                return;
            };
            let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else {
                continue;
            };
            if value.get("type").and_then(Value::as_str) == Some("flush") {
                let error =
                    json!({"type": "error", "data": {"code": 429, "message": "rate limited"}});
                let _ = ws.send(Message::Text(error.to_string().into())).await;
                return;
            }
        }
    });
    let config = Config::new("test-key")
        .and_then(|config| config.with_endpoint(format!("ws://{addr}/text-to-speech/ws")));
    assert!(config.is_ok());
    let Ok(config) = config else {
        handle.abort();
        return;
    };
    let client = TtsClient::new(config);
    let params = VoiceParams::new("shubh_enhi_ads", Language::Hinglish, 1.0);
    let stream = client
        .stream(&Request {
            text: "hello",
            params: &params,
        })
        .await;
    assert!(stream.is_ok(), "stream failed: {:?}", stream.as_ref().err());
    if let Ok(mut stream) = stream {
        let item = tokio::time::timeout(Duration::from_secs(2), stream.next()).await;
        assert!(matches!(item, Ok(Some(Err(TtsError::RateLimited)))));
    }
    handle.abort();
}

#[tokio::test]
async fn invalid_requests_fail_before_connecting() {
    let config = Config::new("test-key")
        .and_then(|config| config.with_endpoint("ws://127.0.0.1:1/text-to-speech/ws"));
    assert!(config.is_ok());
    let Ok(config) = config else {
        return;
    };
    let client = TtsClient::new(config);

    let good = VoiceParams::new("shubh_enhi_ads", Language::Hinglish, 1.0);
    let empty = client
        .stream(&Request {
            text: "   ",
            params: &good,
        })
        .await;
    assert!(matches!(empty, Err(TtsError::InvalidParams(_))));

    let bad_rate = VoiceParams::new("shubh_enhi_ads", Language::Hinglish, 9.0);
    let invalid = client
        .stream(&Request {
            text: "hello",
            params: &bad_rate,
        })
        .await;
    assert!(matches!(invalid, Err(TtsError::InvalidParams(_))));
}
