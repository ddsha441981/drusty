//! Telephony port: provider-agnostic call control used at the edge of the call path (T-009).
//!
//! Every telephony adapter implements [`Telephony`]; the core and gateway only
//! ever see this trait and its value types (ADR-014). Takeover dials a VoIP app
//! leg only — never a PSTN dial to the owner's SIM (ADR-003).

use std::collections::BTreeMap;
use std::fmt;

use async_trait::async_trait;

/// Provider-assigned identifier for a call.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CallSid(String);

impl CallSid {
    /// Wraps a provider call identifier.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Borrows the identifier as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CallSid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Provider-assigned identifier for a call leg (for example the owner's VoIP leg).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LegId(String);

impl LegId {
    /// Wraps a leg identifier.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Borrows the identifier as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for LegId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Rendered TwiML XML document returned by a telephony adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TwiML(String);

impl TwiML {
    /// Wraps a rendered TwiML XML document.
    pub fn new(xml: impl Into<String>) -> Self {
        Self(xml.into())
    }

    /// Borrows the XML document as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consumes the wrapper and returns the XML document.
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for TwiML {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Parameters passed to an adapter when answering an inbound call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundParams {
    /// Provider call identifier for the inbound call.
    pub call_sid: CallSid,
    /// WebSocket URL the provider's media stream must connect to.
    pub stream_url: String,
    /// Key/value parameters attached to the media stream `start` event
    /// (tenant id, short-lived session token — never secrets).
    pub stream_params: BTreeMap<String, String>,
    /// Greeting spoken before the media stream connects; carries the
    /// AI-recording consent disclosure (ADR-009, T-038). Empty skips the line.
    pub greeting: String,
}

/// Outbound call request that attaches a media stream once the callee answers
/// (outbound AI calls and sandbox call checks — T-082).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamCall {
    /// Callee number in E.164 that rings (provider `From` on connect calls).
    pub to_number: String,
    /// Caller ID (virtual number) shown to the callee.
    pub caller_id: String,
    /// WebSocket URL the provider streams media to after the call is answered.
    pub stream_url: String,
}

/// Identity of the owner's companion-app VoIP client to dial for takeover (ADR-003).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppIdentity(String);

impl AppIdentity {
    /// Wraps an app client identity.
    pub fn new(identity: impl Into<String>) -> Self {
        Self(identity.into())
    }

    /// Borrows the identity as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Reference to audio played on a single leg (whisper briefing, ADR-018).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioRef {
    /// Audio the provider fetches from a URL.
    Url(String),
    /// Raw 8 kHz μ-law mono audio bytes (media stream audio format).
    Mulaw8k(Vec<u8>),
}

/// Errors returned by telephony operations; callers branch on these variants.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Provider rejected the configured credentials.
    #[error("telephony authentication failed")]
    AuthFailed,
    /// Provider throttled the request; retry later with backoff.
    #[error("telephony rate limited")]
    RateLimited,
    /// Provider did not respond in time.
    #[error("telephony request timed out")]
    Timeout,
    /// Provider returned a server-side error.
    #[error("telephony provider server error")]
    ServerError,
    /// Request was rejected as invalid and must not be retried as-is.
    #[error("telephony request invalid")]
    InvalidRequest,
    /// An in-progress call leg or media stream dropped unexpectedly.
    #[error("telephony stream dropped")]
    StreamDropped,
    /// The adapter does not support this operation yet.
    #[error("telephony operation not supported")]
    Unsupported,
}

/// Result alias for telephony operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Provider-agnostic telephony operations used by the gateway (architecture-spec §2).
///
/// Ports are consumed as `Arc<dyn Telephony>`; `#[async_trait]` keeps the trait
/// dyn-compatible.
#[async_trait]
pub trait Telephony: Send + Sync {
    /// Builds the TwiML answer for an inbound call, pointing its media stream at the gateway.
    async fn inbound_twiml(&self, p: &InboundParams) -> Result<TwiML>;

    /// Dials the owner's companion-app VoIP identity and returns the new leg (ADR-003).
    async fn dial_app_identity(&self, id: &AppIdentity) -> Result<LegId>;

    /// Places an outbound call whose answered media streams to `call.stream_url`,
    /// returning the provider call identifier.
    ///
    /// Defaults to [`Error::Unsupported`] so adapters without outbound stream
    /// calls opt in when they support it (T-082).
    async fn place_stream_call(&self, _call: &StreamCall) -> Result<CallSid> {
        Err(Error::Unsupported)
    }

    /// Renders the loop-guard TwiML that routes an inbound call straight to the
    /// owner's companion-app VoIP leg — no screening, no media stream (ADR-003).
    ///
    /// Defaults to [`Error::Unsupported`] so adapters without TwiML live here
    /// can opt in later.
    async fn dial_app_twiml(&self, _id: &AppIdentity) -> Result<TwiML> {
        Err(Error::Unsupported)
    }

    /// Ends an active call.
    async fn hangup(&self, call: &CallSid) -> Result<()>;

    /// Plays briefing audio to an owner leg only (whisper briefing, ADR-018).
    async fn play_to_owner_leg(&self, leg: LegId, audio: AudioRef) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::task::{Context, Poll, Waker};

    use super::*;

    /// Minimal test double proving the trait is implementable and object-safe.
    struct MockTelephony;

    #[async_trait]
    impl Telephony for MockTelephony {
        async fn inbound_twiml(&self, p: &InboundParams) -> Result<TwiML> {
            Ok(TwiML::new(format!(
                "<Response><Connect><Stream url=\"{}\" /></Connect></Response>",
                p.stream_url
            )))
        }

        async fn dial_app_identity(&self, id: &AppIdentity) -> Result<LegId> {
            Ok(LegId::new(format!("leg-{}", id.as_str())))
        }

        async fn hangup(&self, _call: &CallSid) -> Result<()> {
            Ok(())
        }

        async fn play_to_owner_leg(&self, _leg: LegId, _audio: AudioRef) -> Result<()> {
            Ok(())
        }
    }

    fn assert_telephony<T: Telephony + 'static>() {}

    /// Polls a future that is expected to be immediately ready (the mock never yields).
    fn poll_now<F: std::future::Future>(fut: F) -> Option<F::Output> {
        let mut fut = std::pin::pin!(fut);
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(value) => Some(value),
            Poll::Pending => None,
        }
    }

    #[test]
    fn newtypes_expose_accessors_and_display() {
        let call_sid = CallSid::new("CA-test");
        assert_eq!(call_sid.as_str(), "CA-test");
        assert_eq!(call_sid.to_string(), "CA-test");

        let leg = LegId::new("leg-1");
        assert_eq!(leg.as_str(), "leg-1");
        assert_eq!(leg.to_string(), "leg-1");

        let identity = AppIdentity::new("owner-app");
        assert_eq!(identity.as_str(), "owner-app");

        let twiml = TwiML::new("<Response />");
        assert_eq!(twiml.as_str(), "<Response />");
        assert_eq!(twiml.to_string(), "<Response />");
        assert_eq!(twiml.into_string(), "<Response />");
    }

    #[test]
    fn inbound_params_carry_stream_configuration() {
        let params = InboundParams {
            call_sid: CallSid::new("CA-test"),
            stream_url: "wss://example.test/gateway/media/CA-test".to_owned(),
            stream_params: BTreeMap::from([("tenant".to_owned(), "personal".to_owned())]),
            greeting: "Namaste".to_owned(),
        };
        assert_eq!(
            params.stream_params.get("tenant").map(String::as_str),
            Some("personal")
        );
        assert!(params.stream_url.starts_with("wss://"));
    }

    #[test]
    fn error_variants_have_distinct_messages() {
        assert_eq!(
            Error::AuthFailed.to_string(),
            "telephony authentication failed"
        );
        assert_eq!(Error::RateLimited.to_string(), "telephony rate limited");
        assert_eq!(Error::Timeout.to_string(), "telephony request timed out");
        assert_eq!(
            Error::ServerError.to_string(),
            "telephony provider server error"
        );
        assert_eq!(
            Error::InvalidRequest.to_string(),
            "telephony request invalid"
        );
        assert_eq!(Error::StreamDropped.to_string(), "telephony stream dropped");
        assert_eq!(
            Error::Unsupported.to_string(),
            "telephony operation not supported"
        );
    }

    #[test]
    fn stream_call_carries_dial_and_stream_targets() {
        let call = StreamCall {
            to_number: "+919800000000".to_owned(),
            caller_id: "08040000000".to_owned(),
            stream_url: "wss://example.test/media".to_owned(),
        };
        assert_eq!(call.to_number, "+919800000000");
        assert!(call.stream_url.starts_with("wss://"));
    }

    #[test]
    fn place_stream_call_defaults_to_unsupported() {
        let telephony: Arc<dyn Telephony> = Arc::new(MockTelephony);
        let call = StreamCall {
            to_number: "+919800000000".to_owned(),
            caller_id: "08040000000".to_owned(),
            stream_url: "wss://example.test/media".to_owned(),
        };
        assert!(matches!(
            poll_now(telephony.place_stream_call(&call)),
            Some(Err(Error::Unsupported))
        ));
    }

    #[test]
    fn mock_passes_dyn_telephony_contract() {
        assert_telephony::<MockTelephony>();
        let telephony: Arc<dyn Telephony> = Arc::new(MockTelephony);

        let params = InboundParams {
            call_sid: CallSid::new("CA-test"),
            stream_url: "wss://example.test/gateway/media/CA-test".to_owned(),
            stream_params: BTreeMap::new(),
            greeting: "Namaste".to_owned(),
        };
        let twiml = poll_now(telephony.inbound_twiml(&params));
        assert!(matches!(
            &twiml,
            Some(Ok(doc)) if doc.as_str().contains("wss://example.test/gateway/media/CA-test")
        ));

        let leg = poll_now(telephony.dial_app_identity(&AppIdentity::new("owner-app")));
        assert!(matches!(&leg, Some(Ok(id)) if id.as_str() == "leg-owner-app"));

        assert!(matches!(
            poll_now(telephony.hangup(&params.call_sid)),
            Some(Ok(()))
        ));

        let played = poll_now(telephony.play_to_owner_leg(
            LegId::new("leg-owner-app"),
            AudioRef::Mulaw8k(vec![0xFF; 160]),
        ));
        assert!(matches!(played, Some(Ok(()))));

        let played_url = poll_now(telephony.play_to_owner_leg(
            LegId::new("leg-owner-app"),
            AudioRef::Url("https://example.test/briefing.ulaw".to_owned()),
        ));
        assert!(matches!(played_url, Some(Ok(()))));
    }
}
