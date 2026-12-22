//! OpenAI-compatible chat-completions adapter (T-017, ADR-010, F-13).
//!
//! `POST {base_url}/chat/completions` with `stream: true`, `Authorization:
//! Bearer <vault key>`, model/temperature/messages from the route entry.
//! Responses are `text/event-stream`; `data:` payloads carry
//! `choices[0].delta.content` deltas and end with `data: [DONE]`.
//!
//! Error mapping: 401/403 → AuthFailed, 402 → BudgetExceeded, 429 →
//! RateLimited, other non-2xx → ServerError, connect/read timeout → Timeout,
//! body drop or corrupt payload mid-stream → StreamDropped.

use std::collections::VecDeque;
use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use ports::brain::{Brain, Error, Request, Result, TokenChunk, TokenStream};
use reqwest::StatusCode;

use crate::sse;
use crate::vault::SecretKey;

/// Default connect + read (time-to-first-token / inter-chunk stall) timeout.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// Adapter handle: one OpenAI-compatible base URL plus its vault key.
pub struct Client {
    http: reqwest::Client,
    base_url: String,
    api_key: SecretKey,
    timeout: Duration,
}

impl Client {
    /// Builds a client for an OpenAI-compatible base URL (e.g. `…/v1`).
    ///
    /// `timeout` bounds connecting and each read (first token / stall).
    pub fn new(base_url: impl Into<String>, api_key: SecretKey, timeout: Duration) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(timeout)
            .read_timeout(timeout)
            .build()
            .map_err(|_| Error::ServerError)?;
        Ok(Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            api_key,
            timeout,
        })
    }
}

#[async_trait]
impl Brain for Client {
    async fn stream(&self, req: &Request<'_>) -> Result<TokenStream> {
        let url = format!("{}/chat/completions", self.base_url);
        let messages: Vec<serde_json::Value> = req
            .messages
            .iter()
            .map(|message| {
                serde_json::json!({"role": message.role.as_str(), "content": message.content})
            })
            .collect();
        let mut body = serde_json::json!({
            "model": req.model,
            "stream": true,
            "messages": messages,
        });
        if let Some(temperature) = req.temperature {
            body["temperature"] = serde_json::json!(temperature);
        }
        let response = tokio::time::timeout(
            self.timeout,
            self.http
                .post(&url)
                .bearer_auth(self.api_key.expose())
                .json(&body)
                .send(),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(map_transport)?;
        if !response.status().is_success() {
            return Err(map_status(response.status()));
        }
        Ok(decode_stream(response.bytes_stream()))
    }
}

fn map_status(status: StatusCode) -> Error {
    match status.as_u16() {
        401 | 403 => Error::AuthFailed,
        402 => Error::BudgetExceeded,
        429 => Error::RateLimited,
        _ => Error::ServerError,
    }
}

fn map_transport(err: reqwest::Error) -> Error {
    if err.is_timeout() {
        Error::Timeout
    } else {
        Error::ServerError
    }
}

enum Payload {
    Token(String),
    Done,
    Skip,
    Invalid,
}

fn parse_payload(data: &str) -> Payload {
    if data.trim() == "[DONE]" {
        return Payload::Done;
    }
    let Ok(json) = serde_json::from_str::<serde_json::Value>(data) else {
        return Payload::Invalid;
    };
    let Some(content) = json
        .pointer("/choices/0/delta/content")
        .and_then(|value| value.as_str())
    else {
        return Payload::Skip;
    };
    if content.is_empty() {
        return Payload::Skip;
    }
    Payload::Token(content.to_owned())
}

struct StreamState<S> {
    bytes: Pin<Box<S>>,
    decoder: sse::Decoder,
    pending: VecDeque<Result<TokenChunk>>,
    finished: bool,
}

fn decode_stream<S>(bytes: S) -> TokenStream
where
    S: Stream<Item = reqwest::Result<Bytes>> + Send + 'static,
{
    let state = StreamState {
        bytes: Box::pin(bytes),
        decoder: sse::Decoder::new(),
        pending: VecDeque::new(),
        finished: false,
    };
    let stream = futures_util::stream::unfold(state, |mut state| async move {
        loop {
            if let Some(item) = state.pending.pop_front() {
                if item.is_err() {
                    state.finished = true;
                }
                return Some((item, state));
            }
            if state.finished {
                return None;
            }
            match state.bytes.next().await {
                Some(Ok(chunk)) => {
                    for payload in state.decoder.push(&chunk) {
                        match parse_payload(&payload) {
                            Payload::Done => {
                                state.finished = true;
                                break;
                            }
                            Payload::Skip => {}
                            Payload::Token(text) => {
                                state.pending.push_back(Ok(TokenChunk { text }));
                            }
                            Payload::Invalid => {
                                state.pending.push_back(Err(Error::StreamDropped));
                            }
                        }
                    }
                }
                Some(Err(_)) => {
                    state.pending.push_back(Err(Error::StreamDropped));
                }
                None => {
                    state.finished = true;
                }
            }
        }
    });
    Box::pin(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_maps_http_statuses_to_error_classes() {
        assert_eq!(map_status(StatusCode::UNAUTHORIZED), Error::AuthFailed);
        assert_eq!(map_status(StatusCode::FORBIDDEN), Error::AuthFailed);
        assert_eq!(
            map_status(StatusCode::PAYMENT_REQUIRED),
            Error::BudgetExceeded
        );
        assert_eq!(
            map_status(StatusCode::TOO_MANY_REQUESTS),
            Error::RateLimited
        );
        assert_eq!(
            map_status(StatusCode::INTERNAL_SERVER_ERROR),
            Error::ServerError
        );
        assert_eq!(map_status(StatusCode::BAD_GATEWAY), Error::ServerError);
        assert_eq!(map_status(StatusCode::BAD_REQUEST), Error::ServerError);
    }

    #[test]
    fn openai_parses_sse_payload_shapes() {
        assert!(matches!(parse_payload("[DONE]"), Payload::Done));
        assert!(matches!(
            parse_payload("{\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}"),
            Payload::Token(text) if text == "Hi"
        ));
        assert!(matches!(
            parse_payload("{\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}"),
            Payload::Skip
        ));
        assert!(matches!(
            parse_payload("{\"choices\":[{\"delta\":{\"content\":\"\"}}]}"),
            Payload::Skip
        ));
        assert!(matches!(parse_payload("not-json"), Payload::Invalid));
    }
}
