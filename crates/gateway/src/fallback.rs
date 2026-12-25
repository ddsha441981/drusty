//! Failsafe fallback TwiML + voicemail action routes (T-015, ADR-003).
//!
//! `POST /telephony/voice/fallback` is the Twilio `FallbackUrl` answer: a
//! static `<Dial timeout="20"><Client>owner-app</Client></Dial>` followed by
//! `<Record>` voicemail capture — never a PSTN dial of the owner. It reads no
//! state and needs no signature: the document is static and PII-free, so it
//! answers even when the rest of the gateway is failing.
//!
//! `POST /telephony/voicemail` is the `<Record action=…>` webhook: signed like
//! the inbound webhook, logs the recording event (call sid only, never the
//! recording URL) and acknowledges with `<Hangup/>`.

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use ports::telephony::{CallSid, TwiML};

use crate::webhook::{
    is_valid_call_sid, parse_form, reject, request_signature, signed_url, twiml_response,
    InboundState,
};

/// Seconds `<Dial>` waits on the app VoIP leg before voicemail capture.
pub const FALLBACK_TIMEOUT_SECS: u32 = 20;

/// Action URL the `<Record>` verb posts to when the recording ends.
pub const VOICEMAIL_ACTION: &str = "/telephony/voicemail";

/// Builds the static failsafe TwiML document (dial the owner app VoIP leg,
/// then capture voicemail — never a PSTN `<Number>`, ADR-003). Shared by the
/// `FallbackUrl` route and inbound hard-failure answers (T-052).
pub fn failsafe_twiml(identity: &ports::telephony::AppIdentity) -> TwiML {
    twilio::twiml::failsafe(identity, FALLBACK_TIMEOUT_SECS, VOICEMAIL_ACTION)
}

#[derive(Clone)]
struct Inner {
    fallback_twiml: TwiML,
    auth_token: String,
    public_url: String,
}

/// Router exposing the fallback and voicemail action routes.
pub fn router(state: InboundState) -> Router {
    let inner = Inner {
        fallback_twiml: failsafe_twiml(&state.owner_app_identity),
        auth_token: state.auth_token,
        public_url: state.public_url,
    };
    Router::new()
        .route("/telephony/voice/fallback", post(fallback))
        .route("/telephony/voicemail", post(voicemail))
        .layer(DefaultBodyLimit::max(crate::webhook::MAX_BODY_BYTES))
        .with_state(inner)
}

async fn fallback(State(inner): State<Inner>) -> Response {
    tracing::info!(
        event = "fallback_twiml_served",
        source = "fallback_url",
        "failsafe fallback twiml served"
    );
    twiml_response(inner.fallback_twiml.clone())
}

async fn voicemail(
    State(inner): State<Inner>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(signature) = request_signature(&headers) else {
        return reject("missing_signature", StatusCode::FORBIDDEN);
    };
    let params = parse_form(&body);
    let url = signed_url(&inner.public_url, &uri);
    if !twilio::signature::verify(&inner.auth_token, &url, &params, &signature) {
        return reject("invalid_signature", StatusCode::FORBIDDEN);
    }
    let call_sid = match params.get("CallSid").map(String::as_str) {
        Some(raw) if is_valid_call_sid(raw) => CallSid::new(raw),
        _ => return reject("invalid_call_sid", StatusCode::BAD_REQUEST),
    };
    tracing::info!(
        call_sid = %call_sid,
        event = "voicemail_recording",
        has_recording = params.contains_key("RecordingUrl"),
        "voicemail recording action received"
    );
    twiml_response(twilio::twiml::voicemail_ack())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::{header, Request};
    use tower::ServiceExt;

    use super::*;
    use crate::test_log::{capture_logs, captured_text};

    const TOKEN: &str = "test-auth-token-0123456789";
    const ACCOUNT_SID: &str = "AC00000000000000000000000000000001";
    const CALL_SID: &str = "CA1234567890abcdef1234567890abcdef";
    const PUBLIC_URL: &str = "https://gateway.test";
    // HMAC-SHA1 over https://gateway.test/telephony/voicemail with params
    // CallSid=CALL_SID, RecordingSid=RE123.
    const VOICEMAIL_SIG: &str = "vQLg863N8JZImWll2BHvK5bvaKw=";
    // Same URL, params CallSid=CALL_SID, RecordingSid=RE123,
    // RecordingUrl=https://api.twilio.com/recordings/RE123.
    const VOICEMAIL_FULL_SIG: &str = "dVOXaVmctlPd9D/U1qmqpi4Rabc=";
    // Same URL, params CallSid=CA/../evil, RecordingSid=RE123.
    const VOICEMAIL_BAD_CALL_SID_SIG: &str = "bz8DXkknCEuC/g2rMvtomH1TFV8=";

    fn state() -> Option<InboundState> {
        let config = twilio::Config::new(ACCOUNT_SID, TOKEN).ok()?;
        Some(InboundState {
            telephony: Arc::new(twilio::Client::new(config)),
            auth_token: TOKEN.to_owned(),
            account_sid: ACCOUNT_SID.to_owned(),
            public_url: PUBLIC_URL.to_owned(),
            owner_number: None,
            owner_app_identity: ports::telephony::AppIdentity::new("owner-app"),
            pii: None,
            labels: Arc::new(crate::identity::MemoryLabels::new()),
            config: Arc::new(crate::config::Store::new(
                crate::config::Config::code_defaults(),
            )),
            flow: Arc::new(policy::ToggleStore::new(policy::ToggleState::On)),
            pool: None,
        })
    }

    async fn post_to(
        path: &str,
        params: &[(&str, &str)],
        signature: Option<&str>,
    ) -> Result<(StatusCode, String), String> {
        let state = state().ok_or("state setup failed")?;
        let body = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(params)
            .finish();
        let mut builder = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(sig) = signature {
            builder = builder.header(twilio::signature::SIGNATURE_HEADER, sig);
        }
        let request = builder.body(Body::from(body)).map_err(|e| e.to_string())?;
        let response = router(state)
            .oneshot(request)
            .await
            .map_err(|e| e.to_string())?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .map_err(|e| e.to_string())?;
        Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
    }

    #[tokio::test]
    async fn fallback_serves_dial_app_then_voicemail_record() {
        let result = post_to("/telephony/voice/fallback", &[], None).await;
        assert!(matches!(result, Ok((StatusCode::OK, _))));
        if let Ok((_, body)) = result {
            assert_eq!(
                body,
                "<Response><Dial timeout=\"20\"><Client>owner-app</Client></Dial>\
                 <Record transcribe=\"false\" action=\"/telephony/voicemail\"/></Response>"
            );
            assert!(!body.contains("<Number>"));
        }
    }

    #[tokio::test]
    async fn voicemail_rejects_unsigned_request() {
        let params = [("CallSid", CALL_SID), ("RecordingSid", "RE123")];
        let result = post_to("/telephony/voicemail", &params, None).await;
        assert!(matches!(result, Ok((StatusCode::FORBIDDEN, _))));
    }

    #[tokio::test]
    async fn voicemail_rejects_tampered_params() {
        let params = [("CallSid", CALL_SID), ("RecordingSid", "RE999")];
        let result = post_to("/telephony/voicemail", &params, Some(VOICEMAIL_SIG)).await;
        assert!(matches!(result, Ok((StatusCode::FORBIDDEN, _))));
    }

    #[tokio::test]
    async fn voicemail_rejects_bad_signature() {
        let params = [("CallSid", CALL_SID), ("RecordingSid", "RE123")];
        let result = post_to("/telephony/voicemail", &params, Some("bad")).await;
        assert!(matches!(result, Ok((StatusCode::FORBIDDEN, _))));
    }

    #[tokio::test]
    async fn voicemail_logs_event_and_acknowledges() {
        capture_logs();
        let params = [
            ("CallSid", CALL_SID),
            ("RecordingSid", "RE123"),
            ("RecordingUrl", "https://api.twilio.com/recordings/RE123"),
        ];
        let result = post_to("/telephony/voicemail", &params, Some(VOICEMAIL_FULL_SIG)).await;
        assert!(matches!(result, Ok((StatusCode::OK, _))));
        if let Ok((_, body)) = result {
            assert_eq!(body, "<Response><Hangup/></Response>");
        }
        let logs = captured_text();
        assert!(
            logs.contains("\"event\":\"voicemail_recording\""),
            "logs: {logs}"
        );
        assert!(logs.contains("\"has_recording\":true"), "logs: {logs}");
        assert!(
            !logs.contains("api.twilio.com"),
            "recording URL leaked: {logs}"
        );
    }

    #[tokio::test]
    async fn voicemail_rejects_bad_call_sid() {
        let params = [("CallSid", "CA/../evil"), ("RecordingSid", "RE123")];
        let result = post_to(
            "/telephony/voicemail",
            &params,
            Some(VOICEMAIL_BAD_CALL_SID_SIG),
        )
        .await;
        assert!(matches!(result, Ok((StatusCode::BAD_REQUEST, _))));
    }
}
