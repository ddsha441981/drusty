//! Exotel adapter client: validated configuration, REST calls and the Telephony
//! port implementation (T-082).
//!
//! Surfaces:
//! - `inbound_twiml` renders the ExoML `<StartStream>` answer document.
//! - `place_stream_call` places a Connect Voice AI call (outbound, answered
//!   media streams to `StreamUrl`, `StreamType=bidirectional`).
//! - `play_to_owner_leg` posts an ExoML `<StartPlay>` leg action (URL audio).
//! - `dial_app_identity` / `dial_app_twiml` / `hangup` return
//!   [`Error::Unsupported`]: Exotel has no `<Client>` VoIP identity dial (the
//!   takeover leg stays on Twilio Voice SDK, T-068) and hangup is a two-step
//!   ActiveLegs lookup that lands with the Exotel call-control path (ADR-022).

use std::time::Duration;

use async_trait::async_trait;
use ports::telephony::{
    AppIdentity, AudioRef, CallSid, Error, InboundParams, LegId, Result, StreamCall, Telephony,
    TwiML,
};
use serde_json::Value;

use crate::config::Config;
use crate::exoml::{self, StartPlay};

/// Default HTTP timeout for one Exotel API request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Errors produced while constructing the adapter client.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// HTTP client construction failed.
    #[error("exotel http client error")]
    Http(#[from] reqwest::Error),
}

/// Exotel adapter handle holding validated configuration and the HTTP client.
#[derive(Debug, Clone)]
pub struct Client {
    config: Config,
    http: reqwest::Client,
    api_base: String,
    cpaas_base: String,
}

impl Client {
    /// Creates a client using the subdomain-derived API bases.
    pub fn new(config: Config) -> std::result::Result<Self, BuildError> {
        let api_base = config.api_base();
        let cpaas_base = config.cpaas_base();
        Self::with_bases(config, api_base, cpaas_base)
    }

    /// Creates a client pointed at explicit API bases (tests, local proxies).
    pub fn with_bases(
        config: Config,
        api_base: impl Into<String>,
        cpaas_base: impl Into<String>,
    ) -> std::result::Result<Self, BuildError> {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        Ok(Self {
            config,
            http,
            api_base: api_base.into(),
            cpaas_base: cpaas_base.into(),
        })
    }

    /// Borrows the validated configuration.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// v1 Voice API base in use.
    pub fn api_base(&self) -> &str {
        &self.api_base
    }

    /// ExoML (CPAAS) API base in use.
    pub fn cpaas_base(&self) -> &str {
        &self.cpaas_base
    }

    fn map_status(status: reqwest::StatusCode) -> Error {
        match status.as_u16() {
            401 | 403 => Error::AuthFailed,
            429 => Error::RateLimited,
            400 | 404 | 422 => Error::InvalidRequest,
            408 => Error::Timeout,
            _ => Error::ServerError,
        }
    }

    fn map_transport(err: &reqwest::Error) -> Error {
        if err.is_timeout() {
            Error::Timeout
        } else {
            Error::ServerError
        }
    }
}

#[async_trait]
impl Telephony for Client {
    async fn inbound_twiml(&self, p: &InboundParams) -> Result<TwiML> {
        Ok(exoml::inbound_stream(p))
    }

    async fn dial_app_identity(&self, _id: &AppIdentity) -> Result<LegId> {
        Err(Error::Unsupported)
    }

    async fn dial_app_twiml(&self, _id: &AppIdentity) -> Result<TwiML> {
        Err(Error::Unsupported)
    }

    async fn hangup(&self, _call: &CallSid) -> Result<()> {
        Err(Error::Unsupported)
    }

    async fn place_stream_call(&self, call: &StreamCall) -> Result<CallSid> {
        let endpoint = format!("{}/Calls/connect.json", self.api_base);
        let form = [
            ("From", call.to_number.as_str()),
            ("CallerId", call.caller_id.as_str()),
            ("StreamUrl", call.stream_url.as_str()),
            ("StreamType", "bidirectional"),
        ];
        let response = self
            .http
            .post(endpoint)
            .basic_auth(self.config.api_key(), Some(self.config.api_token()))
            .form(&form)
            .send()
            .await
            .map_err(|err| Self::map_transport(&err))?;
        let status = response.status();
        if !status.is_success() {
            return Err(Self::map_status(status));
        }
        let body: Value = response
            .json()
            .await
            .map_err(|err| Self::map_transport(&err))?;
        parse_connect_response(&body).ok_or(Error::ServerError)
    }

    async fn play_to_owner_leg(&self, leg: LegId, audio: AudioRef) -> Result<()> {
        let AudioRef::Url(url) = audio else {
            return Err(Error::Unsupported);
        };
        let endpoint = format!("{}/legs/{}/actions", self.cpaas_base, leg.as_str());
        let body = leg_action_body(&StartPlay { url }.to_exoml());
        let response = self
            .http
            .post(endpoint)
            .basic_auth(self.config.api_key(), Some(self.config.api_token()))
            .json(&body)
            .send()
            .await
            .map_err(|err| Self::map_transport(&err))?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(Self::map_status(status))
        }
    }
}

/// Extracts `Call.Sid` from the Connect Voice AI response body.
fn parse_connect_response(body: &Value) -> Option<CallSid> {
    let sid = body.get("Call")?.get("Sid")?.as_str()?.trim();
    if sid.is_empty() {
        None
    } else {
        Some(CallSid::new(sid))
    }
}

/// JSON body for an ExoML leg action (`POST /legs/{leg_sid}/actions`).
fn leg_action_body(doc: &TwiML) -> Value {
    serde_json::json!({ "exoml": doc.as_str() })
}

#[cfg(test)]
mod tests {
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use tokio::task::JoinHandle;

    use super::*;

    fn poll_now<F: std::future::Future>(fut: F) -> Option<F::Output> {
        let mut fut = std::pin::pin!(fut);
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(value) => Some(value),
            Poll::Pending => None,
        }
    }

    fn config() -> Option<Config> {
        Config::new(
            "solo616",
            "key-1",
            "token-1",
            "api.exotel.com",
            "08040270204",
        )
        .ok()
    }

    fn client() -> Option<Client> {
        config().and_then(|cfg| Client::new(cfg).ok())
    }

    #[derive(Clone)]
    struct MockReply {
        status: u16,
        body: &'static str,
    }

    fn request_complete(buffer: &[u8]) -> bool {
        let Some(header_end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") else {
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
            let response = format!(
                "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.status,
                reason(reply.status),
                reply.body.len(),
                reply.body
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.flush().await;
        });
        Some((format!("http://{addr}"), rx, handle))
    }

    fn reason(status: u16) -> &'static str {
        match status {
            200 => "OK",
            400 => "Bad Request",
            401 => "Unauthorized",
            429 => "Too Many Requests",
            _ => "Error",
        }
    }

    fn mocked(api_base: &str) -> Option<Client> {
        config().and_then(|cfg| Client::with_bases(cfg, api_base, api_base).ok())
    }

    fn stream_call() -> StreamCall {
        StreamCall {
            to_number: "+919800000000".to_owned(),
            caller_id: "08040270204".to_owned(),
            stream_url: "wss://gw.test/exotel/media".to_owned(),
        }
    }

    #[test]
    fn client_holds_config_and_derived_bases() {
        let Some(client) = client() else { return };
        assert_eq!(client.config().account_sid(), "solo616");
        assert_eq!(
            client.api_base(),
            "https://api.exotel.com/v1/Accounts/solo616"
        );
        assert_eq!(
            client.cpaas_base(),
            "https://cpaas-api.exotel.com/v2/accounts/solo616"
        );
    }

    #[test]
    fn inbound_twiml_renders_exoml_start_stream() {
        let Some(client) = client() else { return };
        let params = InboundParams {
            call_sid: CallSid::new("a1b2c3"),
            stream_url: "wss://gw.test/exotel/media".to_owned(),
            stream_params: [("tenant".to_owned(), "personal".to_owned())]
                .into_iter()
                .collect(),
            greeting: "Namaste".to_owned(),
        };
        let result = poll_now(client.inbound_twiml(&params));
        assert!(matches!(
            &result,
            Some(Ok(doc)) if doc.as_str().contains("<StartStream url=\"wss://gw.test/exotel/media?tenant=personal\"")
                && doc.as_str().contains("streamType=\"bidirectional\"")
        ));
    }

    #[test]
    fn identity_dial_and_hangup_are_unsupported() {
        let Some(client) = client() else { return };
        assert!(matches!(
            poll_now(client.dial_app_identity(&AppIdentity::new("owner-app"))),
            Some(Err(Error::Unsupported))
        ));
        assert!(matches!(
            poll_now(client.dial_app_twiml(&AppIdentity::new("owner-app"))),
            Some(Err(Error::Unsupported))
        ));
        assert!(matches!(
            poll_now(client.hangup(&CallSid::new("CA123"))),
            Some(Err(Error::Unsupported))
        ));
        assert!(matches!(
            poll_now(
                client.play_to_owner_leg(LegId::new("leg-1"), AudioRef::Mulaw8k(vec![0xFF; 160]))
            ),
            Some(Err(Error::Unsupported))
        ));
    }

    #[test]
    fn connect_response_parsing() {
        let body = serde_json::json!({"Call": {"Sid": "a1b2c3d4", "Status": "in-progress"}});
        assert_eq!(
            parse_connect_response(&body),
            Some(CallSid::new("a1b2c3d4"))
        );
        assert_eq!(
            parse_connect_response(&serde_json::json!({"Call": {"Sid": "  "}})),
            None
        );
        assert_eq!(parse_connect_response(&serde_json::json!({})), None);
        assert_eq!(
            parse_connect_response(&serde_json::json!({"Call": {}})),
            None
        );
    }

    #[test]
    fn leg_action_body_wraps_exoml_document() {
        let doc = StartPlay {
            url: "https://cdn.test/a.wav".to_owned(),
        }
        .to_exoml();
        let body = leg_action_body(&doc);
        assert_eq!(body["exoml"], doc.as_str());
    }

    #[tokio::test]
    async fn place_stream_call_posts_connect_form_and_parses_sid() {
        let reply = MockReply {
            status: 200,
            body: "{\"Call\":{\"Sid\":\"call-777\",\"Status\":\"in-progress\"}}",
        };
        let Some((base, request_rx, handle)) = spawn_mock(reply).await else {
            return;
        };
        let Some(client) = mocked(&base) else { return };
        let result = client.place_stream_call(&stream_call()).await;
        assert_eq!(result, Ok(CallSid::new("call-777")));
        let raw = request_rx.await.unwrap_or_default();
        let lower = raw.to_ascii_lowercase();
        assert!(raw.starts_with("POST /Calls/connect.json HTTP/1.1"));
        assert!(lower.contains("authorization: basic "));
        assert!(lower.contains("content-type: application/x-www-form-urlencoded"));
        assert!(raw.contains("From=%2B919800000000"));
        assert!(raw.contains("CallerId=08040270204"));
        assert!(raw.contains("StreamUrl=wss%3A%2F%2Fgw.test%2Fexotel%2Fmedia"));
        assert!(raw.contains("StreamType=bidirectional"));
        handle.abort();
        let _ = Duration::from_millis(1);
    }

    #[tokio::test]
    async fn place_stream_call_maps_http_errors() {
        for (status, expected) in [
            (401, Error::AuthFailed),
            (400, Error::InvalidRequest),
            (429, Error::RateLimited),
            (500, Error::ServerError),
        ] {
            let reply = MockReply {
                status,
                body: "{\"RestException\":{\"Message\":\"nope\"}}",
            };
            let Some((base, _rx, handle)) = spawn_mock(reply).await else {
                return;
            };
            let Some(client) = mocked(&base) else { return };
            let result = client.place_stream_call(&stream_call()).await;
            assert_eq!(result, Err(expected));
            handle.abort();
        }
    }

    #[tokio::test]
    async fn play_to_owner_leg_posts_exoml_leg_action() {
        let reply = MockReply {
            status: 200,
            body: "{}",
        };
        let Some((base, request_rx, handle)) = spawn_mock(reply).await else {
            return;
        };
        let Some(client) = mocked(&base) else { return };
        let result = client
            .play_to_owner_leg(
                LegId::new("leg-9"),
                AudioRef::Url("https://cdn.test/brief.wav".to_owned()),
            )
            .await;
        assert_eq!(result, Ok(()));
        let raw = request_rx.await.unwrap_or_default();
        let lower = raw.to_ascii_lowercase();
        assert!(raw.starts_with("POST /legs/leg-9/actions HTTP/1.1"));
        assert!(lower.contains("authorization: basic "));
        assert!(lower.contains("content-type: application/json"));
        assert!(raw.contains("<StartPlay url=\\\"https://cdn.test/brief.wav\\\"></StartPlay>"));
        handle.abort();
    }
}
