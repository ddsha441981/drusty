//! Adapter client: holds validated configuration and implements the Telephony port (T-009/T-010).
//!
//! `inbound_twiml` renders the typed stream-connect TwiML and `dial_app_twiml`
//! renders the owner loop-guard `<Dial><Client>` TwiML (T-014). The REST-backed
//! operations land with the takeover and whisper-briefing tickets (T-048/T-050)
//! and return [`ports::telephony::Error::Unsupported`] until then.

use async_trait::async_trait;
use ports::telephony::{
    AppIdentity, AudioRef, CallSid, Error, InboundParams, LegId, Result, Telephony, TwiML,
};

use crate::config::Config;
use crate::twiml;

/// Twilio adapter handle holding validated configuration.
#[derive(Debug, Clone)]
pub struct Client {
    config: Config,
}

impl Client {
    /// Creates an adapter handle from validated configuration.
    pub fn new(config: Config) -> Self {
        Self { config }
    }

    /// Borrows the configuration this client was built with.
    pub fn config(&self) -> &Config {
        &self.config
    }
}

#[async_trait]
impl Telephony for Client {
    async fn inbound_twiml(&self, p: &InboundParams) -> Result<TwiML> {
        Ok(twiml::inbound_connect_stream(p))
    }

    async fn dial_app_identity(&self, _id: &AppIdentity) -> Result<LegId> {
        Err(Error::Unsupported)
    }

    async fn dial_app_twiml(&self, id: &AppIdentity) -> Result<TwiML> {
        Ok(twiml::dial_client(id))
    }

    async fn hangup(&self, _call: &CallSid) -> Result<()> {
        Err(Error::Unsupported)
    }

    async fn play_to_owner_leg(&self, _leg: LegId, _audio: AudioRef) -> Result<()> {
        Err(Error::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::task::{Context, Poll, Waker};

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

    fn client() -> Option<Client> {
        Config::new("AC123", "secret").ok().map(Client::new)
    }

    #[test]
    fn client_holds_config() {
        let built = client();
        assert!(built.is_some());
        if let Some(client) = built {
            assert_eq!(client.config().account_sid(), "AC123");
            assert_eq!(client.config().auth_token(), "secret");
        }
    }

    #[test]
    fn inbound_twiml_renders_stream_document() {
        if let Some(client) = client() {
            let params = InboundParams {
                call_sid: CallSid::new("CA123"),
                stream_url: "wss://gateway.test/gateway/media/CA123".to_owned(),
                stream_params: BTreeMap::from([("tenant".to_owned(), "personal".to_owned())]),
                greeting: "Namaste, AI assistant recording".to_owned(),
            };
            let result = poll_now(client.inbound_twiml(&params));
            assert!(matches!(
                &result,
                Some(Ok(doc)) if doc.as_str().contains("wss://gateway.test/gateway/media/CA123")
            ));
        }
    }

    #[test]
    fn dial_app_twiml_renders_client_dial_without_pstn() {
        if let Some(client) = client() {
            let result = poll_now(client.dial_app_twiml(&AppIdentity::new("owner-app")));
            assert!(matches!(
                &result,
                Some(Ok(doc)) if doc.as_str()
                    == "<Response><Dial><Client>owner-app</Client></Dial></Response>"
            ));
            if let Some(Ok(doc)) = result {
                assert!(!doc.as_str().contains("<Number>"));
            }
        }
    }

    #[test]
    fn pending_operations_return_unsupported() {
        if let Some(client) = client() {
            let dial = poll_now(client.dial_app_identity(&AppIdentity::new("owner-app")));
            assert!(matches!(dial, Some(Err(Error::Unsupported))));

            let hangup = poll_now(client.hangup(&CallSid::new("CA123")));
            assert!(matches!(hangup, Some(Err(Error::Unsupported))));

            let play = poll_now(client.play_to_owner_leg(
                LegId::new("leg-1"),
                AudioRef::Url("https://example.test/a.ulaw".to_owned()),
            ));
            assert!(matches!(play, Some(Err(Error::Unsupported))));
        }
    }
}
