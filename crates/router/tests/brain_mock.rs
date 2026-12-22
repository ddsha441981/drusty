//! Mock provider server suite for the OpenAI-compatible brain adapter (T-017).
//!
//! A tiny raw-TCP HTTP/1.1 server drives every error class and the happy SSE
//! path without any external account or network access.

use std::time::Duration;

use futures_util::StreamExt;
use ports::brain::{Brain, ChatMessage, Error, Request, Role, TokenChunk};
use router::openai::Client;
use router::vault::SecretKey;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

const SECRET: &str = "brain-mock-secret-1234567890";
const FIRST_TOKEN_BUDGET: Duration = Duration::from_millis(500);

#[derive(Clone)]
struct MockReply {
    status: u16,
    chunks: Vec<&'static str>,
    delay_before_headers: Duration,
    chunk_delay: Duration,
    truncate: bool,
}

impl MockReply {
    fn ok(chunks: Vec<&'static str>) -> Self {
        Self {
            status: 200,
            chunks,
            delay_before_headers: Duration::ZERO,
            chunk_delay: Duration::ZERO,
            truncate: false,
        }
    }

    fn status(status: u16) -> Self {
        Self::ok(Vec::new()).with_status(status)
    }

    fn with_status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }

    fn with_header_delay(mut self, delay: Duration) -> Self {
        self.delay_before_headers = delay;
        self
    }

    fn with_chunk_delay(mut self, delay: Duration) -> Self {
        self.chunk_delay = delay;
        self
    }

    fn truncated(mut self) -> Self {
        self.truncate = true;
        self
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn request_complete(buffer: &[u8]) -> bool {
    let Some(header_end) = find_subslice(buffer, b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).to_ascii_lowercase();
    let content_length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    buffer.len() >= header_end + 4 + content_length
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        429 => "Too Many Requests",
        _ => "Error",
    }
}

async fn spawn_mock(
    reply: MockReply,
) -> Option<(String, oneshot::Receiver<String>, JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await.ok()?;
    let addr = listener.local_addr().ok()?;
    let (tx, rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let Ok(read) = socket.read(&mut chunk).await else {
                return;
            };
            if read == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..read]);
            if request_complete(&buffer) {
                break;
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&buffer).into_owned());
        tokio::time::sleep(reply.delay_before_headers).await;
        let head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            reply.status,
            reason(reply.status)
        );
        if socket.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        for chunk in &reply.chunks {
            let frame = format!("{:x}\r\n{}\r\n", chunk.len(), chunk);
            if socket.write_all(frame.as_bytes()).await.is_err() {
                return;
            }
            let _ = socket.flush().await;
            if !reply.chunk_delay.is_zero() {
                tokio::time::sleep(reply.chunk_delay).await;
            }
        }
        if !reply.truncate {
            let _ = socket.write_all(b"0\r\n\r\n").await;
        }
        let _ = socket.flush().await;
    });
    Some((format!("http://{addr}"), rx, handle))
}

fn sample_messages() -> [ChatMessage<'static>; 2] {
    [
        ChatMessage {
            role: Role::System,
            content: "sys",
        },
        ChatMessage {
            role: Role::User,
            content: "hello",
        },
    ]
}

fn sample_request<'a>(messages: &'a [ChatMessage<'a>]) -> Request<'a> {
    Request {
        model: "test-model",
        temperature: Some(0.3),
        messages,
    }
}

#[tokio::test]
async fn brain_mock_streams_tokens_shapes_request_and_meets_first_token_budget() {
    let reply = MockReply::ok(vec![
        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hel",
        "lo\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\" world\"}}]}\n\n",
        "data: [DONE]\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"never\"}}]}\n\n",
    ]);
    let Some((base_url, request_rx, handle)) = spawn_mock(reply).await else {
        return;
    };
    let Some(client) = Client::new(
        format!("{base_url}/v1"),
        SecretKey::new(SECRET),
        Duration::from_secs(2),
    )
    .ok() else {
        return;
    };
    let messages = sample_messages();
    let request = sample_request(&messages);
    let started = tokio::time::Instant::now();
    let stream = client.stream(&request).await;
    assert!(stream.is_ok());
    let Ok(mut stream) = stream else { return };

    let mut tokens: Vec<String> = Vec::new();
    let mut first_token: Option<Duration> = None;
    let mut stream_error: Option<Error> = None;
    while let Some(item) = stream.next().await {
        match item {
            Ok(TokenChunk { text }) => {
                if first_token.is_none() {
                    first_token = Some(started.elapsed());
                }
                tokens.push(text);
            }
            Err(err) => {
                stream_error = Some(err);
                break;
            }
        }
    }
    assert_eq!(stream_error, None);
    assert_eq!(tokens, vec!["Hello".to_owned(), " world".to_owned()]);
    let latency = first_token.unwrap_or(Duration::MAX);
    assert!(
        latency < FIRST_TOKEN_BUDGET,
        "first token latency {latency:?} exceeded {FIRST_TOKEN_BUDGET:?}"
    );

    let request_text = request_rx.await.unwrap_or_default();
    assert!(
        request_text.starts_with("POST /v1/chat/completions HTTP/1.1"),
        "request: {request_text}"
    );
    let lower = request_text.to_ascii_lowercase();
    assert!(
        lower.contains(&format!(
            "authorization: bearer {}",
            SECRET.to_ascii_lowercase()
        )),
        "request: {request_text}"
    );
    let body = request_text
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap_or("");
    let json: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    assert_eq!(json["model"], "test-model");
    assert_eq!(json["stream"], true);
    let temperature = json["temperature"].as_f64().unwrap_or(0.0);
    assert!(
        (temperature - 0.3).abs() < 0.001,
        "temperature: {temperature}"
    );
    assert_eq!(json["messages"][0]["role"], "system");
    assert_eq!(json["messages"][0]["content"], "sys");
    assert_eq!(json["messages"][1]["role"], "user");
    assert_eq!(json["messages"][1]["content"], "hello");
    let _ = handle.await;
}

#[tokio::test]
async fn brain_mock_error_matrix_maps_every_class() {
    let cases: [(u16, Error); 6] = [
        (429, Error::RateLimited),
        (401, Error::AuthFailed),
        (403, Error::AuthFailed),
        (402, Error::BudgetExceeded),
        (500, Error::ServerError),
        (400, Error::ServerError),
    ];
    for (status, expected) in cases {
        let Some((base_url, _request_rx, handle)) = spawn_mock(MockReply::status(status)).await
        else {
            return;
        };
        let Some(client) = Client::new(
            format!("{base_url}/v1"),
            SecretKey::new(SECRET),
            Duration::from_secs(2),
        )
        .ok() else {
            return;
        };
        let messages = sample_messages();
        let request = sample_request(&messages);
        let result = client.stream(&request).await;
        assert!(
            matches!(&result, Err(err) if *err == expected),
            "status {status}: got {:?}",
            result.err()
        );
        let _ = handle.await;
    }
}

#[tokio::test]
async fn brain_mock_slow_headers_map_to_timeout() {
    let reply = MockReply::ok(Vec::new()).with_header_delay(Duration::from_millis(400));
    let Some((base_url, _request_rx, handle)) = spawn_mock(reply).await else {
        return;
    };
    let Some(client) = Client::new(
        format!("{base_url}/v1"),
        SecretKey::new(SECRET),
        Duration::from_millis(80),
    )
    .ok() else {
        return;
    };
    let messages = sample_messages();
    let request = sample_request(&messages);
    let result = client.stream(&request).await;
    assert!(
        matches!(&result, Err(Error::Timeout)),
        "got {:?}",
        result.err()
    );
    handle.abort();
}

#[tokio::test]
async fn brain_mock_drop_mid_stream_surfaces_stream_dropped() {
    let reply = MockReply::ok(vec![
        "data: {\"choices\":[{\"delta\":{\"content\":\"one\"}}]}\n\n",
    ])
    .with_chunk_delay(Duration::from_millis(20))
    .truncated();
    let Some((base_url, _request_rx, handle)) = spawn_mock(reply).await else {
        return;
    };
    let Some(client) = Client::new(
        format!("{base_url}/v1"),
        SecretKey::new(SECRET),
        Duration::from_secs(2),
    )
    .ok() else {
        return;
    };
    let messages = sample_messages();
    let request = sample_request(&messages);
    let stream = client.stream(&request).await;
    assert!(stream.is_ok());
    let Ok(mut stream) = stream else { return };

    let mut items: Vec<Result<TokenChunk, Error>> = Vec::new();
    while let Some(item) = stream.next().await {
        items.push(item);
    }
    assert!(
        matches!(items.first(), Some(Ok(TokenChunk { text })) if text == "one"),
        "items: {items:?}"
    );
    assert!(
        matches!(items.get(1), Some(Err(Error::StreamDropped))),
        "items: {items:?}"
    );
    assert_eq!(items.len(), 2, "items: {items:?}");
    let _ = handle.await;
}

#[tokio::test]
async fn brain_mock_malformed_sse_surfaces_stream_dropped() {
    let reply = MockReply::ok(vec!["data: not-json\n\n"]);
    let Some((base_url, _request_rx, handle)) = spawn_mock(reply).await else {
        return;
    };
    let Some(client) = Client::new(
        format!("{base_url}/v1"),
        SecretKey::new(SECRET),
        Duration::from_secs(2),
    )
    .ok() else {
        return;
    };
    let messages = sample_messages();
    let request = sample_request(&messages);
    let stream = client.stream(&request).await;
    assert!(stream.is_ok());
    let Ok(mut stream) = stream else { return };
    let first = stream.next().await;
    assert!(
        matches!(first, Some(Err(Error::StreamDropped))),
        "first: {first:?}"
    );
    assert!(stream.next().await.is_none());
    let _ = handle.await;
}

#[tokio::test]
async fn brain_mock_clean_done_ends_stream_without_error() {
    let reply = MockReply::ok(vec![
        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
        "data: [DONE]\n\n",
    ]);
    let Some((base_url, _request_rx, handle)) = spawn_mock(reply).await else {
        return;
    };
    let Some(client) = Client::new(
        format!("{base_url}/v1"),
        SecretKey::new(SECRET),
        Duration::from_secs(2),
    )
    .ok() else {
        return;
    };
    let messages = sample_messages();
    let request = sample_request(&messages);
    let stream = client.stream(&request).await;
    assert!(stream.is_ok());
    let Ok(mut stream) = stream else { return };
    let mut texts = Vec::new();
    while let Some(item) = stream.next().await {
        if let Ok(chunk) = item {
            texts.push(chunk.text);
        }
    }
    assert_eq!(texts, vec!["ok".to_owned()]);
    let _ = handle.await;
}
