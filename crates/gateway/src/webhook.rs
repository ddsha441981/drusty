//! Signed inbound telephony webhook: `POST /telephony/voice/inbound` (T-010/T-014).
//!
//! Order of checks: signature header → form parse → signature verification →
//! account/tenant resolution → `CallSid` validation → owner loop guard →
//! typed TwiML answer. Rejections emit a structured `security` log event and
//! never log caller numbers or the auth token.

use std::collections::BTreeMap;
use std::sync::Arc;

use sqlx::PgPool;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use ports::pii_vault::PiiVault;
use ports::telephony::{AppIdentity, CallSid, InboundParams, Telephony, TwiML};

use crate::identity::{self, CallerContext, ContactLabels};

/// Maximum accepted webhook body size (provider form posts are a few KB).
pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024;

/// v1 single seeded tenant (ADR-013); the SaaS flip replaces this with a lookup.
const DEFAULT_TENANT: &str = "personal";

/// Default companion-app VoIP identity rung by the loop guard (ADR-003).
pub const DEFAULT_OWNER_APP_IDENTITY: &str = "owner-app";

/// Maximum `CallSid` length accepted from the provider.
const MAX_CALL_SID_LEN: usize = 64;

/// Shared state for the inbound webhook route.
#[derive(Clone)]
pub struct InboundState {
    /// Telephony adapter that renders the answer TwiML.
    pub telephony: Arc<dyn Telephony>,
    /// Provider auth token for signature validation — never logged.
    pub auth_token: String,
    /// Provider account identifier expected in `AccountSid`.
    pub account_sid: String,
    /// External https base URL of the gateway (signature URL + wss stream URL).
    pub public_url: String,
    /// Owner's phone number for the loop guard (ADR-003) — never logged.
    /// `None` disables the guard (every caller is screened).
    pub owner_number: Option<String>,
    /// Companion-app VoIP identity rung on the loop-guard path.
    pub owner_app_identity: AppIdentity,
    /// PII vault for caller tokenization at call start; `None` falls back to
    /// the unknown-caller alias (fail-safe).
    pub pii: Option<Arc<dyn PiiVault>>,
    /// Contact label lookup (`contact_labels`) by tenant + alias.
    pub labels: Arc<dyn ContactLabels>,
    /// Hot-reloadable gateway configuration (greeting / consent line).
    pub config: Arc<crate::config::Store>,
    /// Hot-reloadable Direct toggle (T-051; ADR-017) selecting the inbound
    /// routing branch and owner notification copy.
    pub flow: Arc<policy::ToggleStore>,
    /// Postgres pool for the `calls.consent_note` row; `None` logs only
    /// (fail-safe: a dead DB never produces a dead call).
    pub pool: Option<PgPool>,
}

/// Router exposing the inbound webhook route.
pub fn router(state: InboundState) -> Router {
    Router::new()
        .route("/telephony/voice/inbound", post(inbound))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

async fn inbound(
    State(state): State<InboundState>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(signature) = request_signature(&headers) else {
        return reject("missing_signature", StatusCode::FORBIDDEN);
    };

    let params = parse_form(&body);
    let url = signed_url(&state.public_url, &uri);
    if !twilio::signature::verify(&state.auth_token, &url, &params, &signature) {
        return reject("invalid_signature", StatusCode::FORBIDDEN);
    }

    if params.get("AccountSid").map(String::as_str) != Some(state.account_sid.as_str()) {
        return reject("unknown_account", StatusCode::FORBIDDEN);
    }

    let call_sid = match params.get("CallSid").map(String::as_str) {
        Some(raw) if is_valid_call_sid(raw) => CallSid::new(raw),
        _ => return reject("invalid_call_sid", StatusCode::BAD_REQUEST),
    };

    // Tokenize the caller at call start (T-034; ADR-015): downstream only
    // ever sees alias + label + masked, never the raw `From` number.
    let tenant = identity::tenant_for(DEFAULT_TENANT);
    let caller = identity::resolve_caller(
        tenant,
        params.get("From").map(String::as_str),
        state.pii.as_deref(),
        &*state.labels,
    )
    .await;

    // Loop guard (ADR-003): the owner calling their own number skips screening
    // entirely and is routed straight to the app VoIP leg — never a PSTN dial.
    if is_owner_caller(
        params.get("From").map(String::as_str),
        state.owner_number.as_deref(),
    ) {
        tracing::info!(
            call_sid = %call_sid,
            alias = %caller.alias,
            event = "loop_guard",
            "owner caller routed straight to app leg"
        );
        return match state
            .telephony
            .dial_app_twiml(&state.owner_app_identity)
            .await
        {
            Ok(twiml) => twiml_response(twiml),
            Err(err) => {
                tracing::error!(call_sid = %call_sid, error = %err, "loop-guard twiml render failed");
                hard_failure_fallback(&state, &call_sid, "loop_guard_telephony_error")
            }
        };
    }

    // Call-flow branch (T-051; ADR-017): Direct ON = AI-first (`*21*`);
    // Direct OFF = ring-me-first, carrier forwards only missed/busy calls
    // (`*61*`/`*67*`) and the forwarded arrival is still answered here with
    // forwarded-arrival notification copy.
    let toggle = state.flow.current();
    let branch = policy::RoutingBranch::from(toggle);
    tracing::info!(
        call_sid = %call_sid,
        direct = toggle.as_str(),
        branch = branch.as_str(),
        event = "call_flow_branch",
        "inbound call flow branch resolved"
    );

    let Some(stream_url) = stream_url(&state.public_url, &call_sid) else {
        return hard_failure_fallback(&state, &call_sid, "invalid_public_url");
    };

    let greeting = state.config.current().greeting.clone();
    let inbound = InboundParams {
        call_sid: call_sid.clone(),
        stream_url,
        stream_params: stream_params(&caller),
        greeting,
    };

    match state.telephony.inbound_twiml(&inbound).await {
        Ok(twiml) => {
            tracing::info!(call_sid = %call_sid, "inbound webhook accepted");
            tracing::info!(
                call_sid = %call_sid,
                alias = %caller.alias,
                event = "consent",
                "consent disclosure line served in greeting"
            );
            if let Some(pool) = &state.pool {
                if let Err(err) =
                    crate::consent::record_note(pool, tenant, &call_sid, &caller.alias).await
                {
                    tracing::warn!(
                        call_sid = %call_sid,
                        error = %err,
                        event = "consent_record_failed",
                        "consent note persistence failed"
                    );
                }
            }
            twiml_response(twiml)
        }
        Err(err) => {
            tracing::error!(call_sid = %call_sid, error = %err, "inbound twiml render failed");
            hard_failure_fallback(&state, &call_sid, "telephony_error")
        }
    }
}

/// Answers a gateway hard failure with the static failsafe fallback TwiML
/// (T-052, ADR-003) instead of a bare 500, so the caller still reaches the
/// owner app VoIP leg / voicemail. The document is static and PII-free; the
/// `FallbackUrl` route remains for gateway-down/timeout cases.
fn hard_failure_fallback(
    state: &InboundState,
    call_sid: &CallSid,
    reason: &'static str,
) -> Response {
    tracing::warn!(
        call_sid = %call_sid,
        event = "fallback_twiml_served",
        reason,
        hard_failure = true,
        "gateway hard failure; serving failsafe fallback twiml"
    );
    twiml_response(crate::fallback::failsafe_twiml(&state.owner_app_identity))
}

pub(crate) fn twiml_response(twiml: TwiML) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/xml; charset=utf-8")],
        twiml.into_string(),
    )
        .into_response()
}

/// Compares the caller's `From` against the configured owner number on digits
/// only (E.164 `+` and formatting ignored). An unset owner number never matches.
fn is_owner_caller(from: Option<&str>, owner_number: Option<&str>) -> bool {
    let (Some(from), Some(owner)) = (from, owner_number) else {
        return false;
    };
    let owner = digits_only(owner);
    !owner.is_empty() && digits_only(from) == owner
}

fn digits_only(raw: &str) -> String {
    raw.chars().filter(char::is_ascii_digit).collect()
}

pub(crate) fn reject(reason: &'static str, status: StatusCode) -> Response {
    tracing::warn!(
        event = "security",
        kind = "inbound_webhook_rejected",
        reason,
        status = status.as_u16(),
        "inbound webhook rejected"
    );
    (status, "rejected").into_response()
}

/// Extracts the provider signature header when present and non-empty.
pub(crate) fn request_signature(headers: &HeaderMap) -> Option<String> {
    headers
        .get(twilio::signature::SIGNATURE_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub(crate) fn parse_form(body: &[u8]) -> BTreeMap<String, String> {
    form_urlencoded::parse(body)
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

pub(crate) fn signed_url(public_url: &str, uri: &Uri) -> String {
    let base = public_url.trim_end_matches('/');
    match uri.query() {
        Some(query) => format!("{base}{}?{query}", uri.path()),
        None => format!("{base}{}", uri.path()),
    }
}

fn stream_url(public_url: &str, call_sid: &CallSid) -> Option<String> {
    let host = public_url.trim_end_matches('/').strip_prefix("https://")?;
    if host.is_empty() || host.contains('/') {
        return None;
    }
    Some(format!("wss://{host}/gateway/media/{call_sid}"))
}

pub(crate) fn is_valid_call_sid(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_CALL_SID_LEN
        && raw.chars().all(|ch| ch.is_ascii_alphanumeric())
}

fn stream_params(caller: &CallerContext) -> BTreeMap<String, String> {
    let mut params = BTreeMap::from([
        ("alias".to_owned(), caller.alias.as_str().to_owned()),
        ("masked".to_owned(), caller.masked.clone()),
        (
            "session".to_owned(),
            uuid::Uuid::new_v4().simple().to_string(),
        ),
        ("tenant".to_owned(), DEFAULT_TENANT.to_owned()),
    ]);
    if let Some(label) = &caller.label {
        params.insert("label".to_owned(), label.as_str().to_owned());
    }
    params
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::Request;
    use ports::telephony::{AudioRef, InboundParams, LegId, Result as TelephonyResult};
    use tower::ServiceExt;

    use super::*;
    use crate::test_log::{capture_logs, captured_text};

    const TOKEN: &str = "test-auth-token-0123456789";
    const ACCOUNT_SID: &str = "AC00000000000000000000000000000001";
    const CALL_SID: &str = "CA1234567890abcdef1234567890abcdef";
    const PUBLIC_URL: &str = "https://gateway.test";
    const VALID_SIG: &str = "P9FaGMtn/CjXcH+isXacTTZRhQ8=";
    const UNKNOWN_ACCOUNT_SIG: &str = "U2P3dM+hrHI6+k0lMuMGyaG6sCc=";
    const MISSING_CALL_SID_SIG: &str = "mtBiaucowJXlgg0axhysPScSCpE=";
    const BAD_CALL_SID_SIG: &str = "7OE64TbT5HIU/kQEVswngwb5/AY=";
    const EMPTY_CALL_SID_SIG: &str = "9zeEjCr083yvQRmAVdXPD7HaY24=";
    // Valid signature for http://gateway.test/telephony/voice/inbound with
    // the base params; used to reach the invalid_public_url hard-failure path.
    const HTTP_PUBLIC_URL_SIG: &str = "N/KjSOQA1GQ5MgqWRNlpRSF2kcU=";
    const FALLBACK_TWIML: &str = "<Response><Dial timeout=\"20\"><Client>owner-app</Client></Dial><Record transcribe=\"false\" action=\"/telephony/voicemail\"/></Response>";

    struct FailingTelephony;

    #[async_trait]
    impl Telephony for FailingTelephony {
        async fn inbound_twiml(&self, _p: &InboundParams) -> TelephonyResult<TwiML> {
            Err(ports::telephony::Error::Timeout)
        }

        async fn dial_app_identity(&self, _id: &AppIdentity) -> TelephonyResult<LegId> {
            Err(ports::telephony::Error::Unsupported)
        }

        async fn hangup(&self, _call: &CallSid) -> TelephonyResult<()> {
            Ok(())
        }

        async fn play_to_owner_leg(&self, _leg: LegId, _audio: AudioRef) -> TelephonyResult<()> {
            Ok(())
        }
    }

    fn state_with(public_url: &str) -> Option<InboundState> {
        state_with_owner(public_url, None)
    }

    fn state_with_owner(public_url: &str, owner_number: Option<&str>) -> Option<InboundState> {
        let config = twilio::Config::new(ACCOUNT_SID, TOKEN).ok()?;
        Some(InboundState {
            telephony: Arc::new(twilio::Client::new(config)),
            auth_token: TOKEN.to_owned(),
            account_sid: ACCOUNT_SID.to_owned(),
            public_url: public_url.to_owned(),
            owner_number: owner_number.map(str::to_owned),
            owner_app_identity: AppIdentity::new("owner-app"),
            pii: None,
            labels: Arc::new(crate::identity::MemoryLabels::new()),
            config: Arc::new(crate::config::Store::new(
                crate::config::Config::code_defaults(),
            )),
            flow: Arc::new(policy::ToggleStore::new(policy::ToggleState::On)),
            pool: None,
        })
    }

    fn base_params() -> Vec<(&'static str, &'static str)> {
        vec![
            ("AccountSid", ACCOUNT_SID),
            ("CallSid", CALL_SID),
            ("CallStatus", "ringing"),
            ("From", "+919876543210"),
            ("To", "+911234567890"),
        ]
    }

    async fn post(
        params: &[(&str, &str)],
        signature: Option<&str>,
    ) -> Result<(StatusCode, HeaderMap, String), String> {
        let state = state_with(PUBLIC_URL).ok_or("state setup failed")?;
        post_with(state, params, signature).await
    }

    async fn post_with(
        state: InboundState,
        params: &[(&str, &str)],
        signature: Option<&str>,
    ) -> Result<(StatusCode, HeaderMap, String), String> {
        let body = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(params)
            .finish();
        let mut builder = Request::builder()
            .method("POST")
            .uri("/telephony/voice/inbound")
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
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), 256 * 1024)
            .await
            .map_err(|e| e.to_string())?;
        Ok((
            status,
            headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        ))
    }

    #[tokio::test]
    async fn valid_signed_request_returns_stream_twiml() {
        let result = post(&base_params(), Some(VALID_SIG)).await;
        assert!(result.is_ok());
        if let Ok((status, headers, body)) = result {
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                headers
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok()),
                Some("text/xml; charset=utf-8")
            );
            let prefix = format!(
                "<Response><Say language=\"hi-IN\">{}</Say><Connect><Stream url=\"wss://gateway.test/gateway/media/{CALL_SID}\">",
                crate::config::DEFAULT_GREETING
            );
            assert!(body.starts_with(&prefix), "unexpected prefix: {body}");
            assert!(
                body.contains("<Parameter name=\"alias\" value=\"CALLER-0\"/>"),
                "missing alias: {body}"
            );
            assert!(
                body.contains("<Parameter name=\"masked\" value=\"91xxxxxx3210\"/>"),
                "missing masked: {body}"
            );
            let session_prefix = "<Parameter name=\"session\" value=\"";
            let suffix =
                "\"/><Parameter name=\"tenant\" value=\"personal\"/></Stream></Connect></Response>";
            assert!(body.ends_with(suffix), "unexpected suffix: {body}");
            let start = body.find(session_prefix).map(|i| i + session_prefix.len());
            assert!(start.is_some(), "missing session: {body}");
            if let Some(start) = start {
                let session = &body[start..body.len() - suffix.len()];
                assert_eq!(session.len(), 32);
                assert!(session.chars().all(|ch| ch.is_ascii_hexdigit()));
            }
            assert!(!body.contains("9876543210"), "raw number leaked: {body}");
        }
    }

    #[tokio::test]
    async fn tampered_param_returns_403_and_logs_security_event() {
        capture_logs();
        let mut params = base_params();
        params[3].1 = "+910000000000";
        let result = post(&params, Some(VALID_SIG)).await;

        assert!(matches!(result, Ok((StatusCode::FORBIDDEN, _, _))));
        let logs = captured_text();
        assert!(logs.contains("\"event\":\"security\""), "logs: {logs}");
        assert!(
            logs.contains("\"kind\":\"inbound_webhook_rejected\""),
            "logs: {logs}"
        );
        assert!(
            logs.contains("\"reason\":\"invalid_signature\""),
            "logs: {logs}"
        );
    }

    #[tokio::test]
    async fn missing_signature_returns_403_and_logs_security_event() {
        capture_logs();
        let result = post(&base_params(), None).await;

        assert!(matches!(result, Ok((StatusCode::FORBIDDEN, _, _))));
        let logs = captured_text();
        assert!(
            logs.contains("\"reason\":\"missing_signature\""),
            "logs: {logs}"
        );
    }

    #[tokio::test]
    async fn unknown_account_returns_403() {
        let mut params = base_params();
        params[0].1 = "AC00000000000000000000000000000002";
        let result = post(&params, Some(UNKNOWN_ACCOUNT_SIG)).await;
        assert!(matches!(result, Ok((StatusCode::FORBIDDEN, _, _))));
    }

    #[tokio::test]
    async fn missing_call_sid_returns_400() {
        let params: Vec<_> = base_params()
            .into_iter()
            .filter(|(k, _)| *k != "CallSid")
            .collect();
        let result = post(&params, Some(MISSING_CALL_SID_SIG)).await;
        assert!(matches!(result, Ok((StatusCode::BAD_REQUEST, _, _))));
    }

    #[tokio::test]
    async fn bad_call_sid_returns_400() {
        let mut params = base_params();
        params[1].1 = "CA/../../evil";
        let result = post(&params, Some(BAD_CALL_SID_SIG)).await;
        assert!(matches!(result, Ok((StatusCode::BAD_REQUEST, _, _))));
    }

    #[tokio::test]
    async fn empty_call_sid_returns_400() {
        let mut params = base_params();
        params[1].1 = "";
        let result = post(&params, Some(EMPTY_CALL_SID_SIG)).await;
        assert!(matches!(result, Ok((StatusCode::BAD_REQUEST, _, _))));
    }

    #[tokio::test]
    async fn oversized_body_is_rejected() {
        let padding = "a".repeat(70_000);
        let params = [("AccountSid", ACCOUNT_SID), ("pad", padding.as_str())];
        let result = post(&params, Some(VALID_SIG)).await;
        assert!(matches!(result, Ok((StatusCode::PAYLOAD_TOO_LARGE, _, _))));
    }

    #[test]
    fn stream_url_requires_https_and_derives_wss() {
        let call_sid = CallSid::new("CA123");
        assert_eq!(
            stream_url("https://gateway.test", &call_sid).as_deref(),
            Some("wss://gateway.test/gateway/media/CA123")
        );
        assert_eq!(
            stream_url("https://gateway.test/", &call_sid).as_deref(),
            Some("wss://gateway.test/gateway/media/CA123")
        );
        assert!(stream_url("http://gateway.test", &call_sid).is_none());
        assert!(stream_url("https://", &call_sid).is_none());
    }

    #[test]
    fn signed_url_appends_path_and_query() {
        let uri: Uri = "/telephony/voice/inbound?x=1"
            .parse()
            .unwrap_or_else(|_| Uri::default());
        assert_eq!(
            signed_url("https://gateway.test/", &uri),
            "https://gateway.test/telephony/voice/inbound?x=1"
        );
    }

    async fn post_as_owner(
        owner: Option<&str>,
    ) -> Option<Result<(StatusCode, HeaderMap, String), String>> {
        let state = state_with_owner(PUBLIC_URL, owner)?;
        Some(post_with(state, &base_params(), Some(VALID_SIG)).await)
    }

    #[tokio::test]
    async fn owner_caller_skips_screening_and_dials_app_identity() {
        capture_logs();
        let result = post_as_owner(Some("+919876543210")).await;
        assert!(matches!(result, Some(Ok((StatusCode::OK, _, _)))));
        if let Some(Ok((_, headers, body))) = result {
            assert_eq!(
                headers
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok()),
                Some("text/xml; charset=utf-8")
            );
            assert_eq!(
                body,
                "<Response><Dial><Client>owner-app</Client></Dial></Response>"
            );
            assert!(!body.contains("<Stream"));
            assert!(!body.contains("<Number>"));
            // No session/stream parameter is created on the guard path.
            assert!(!body.contains("session"));
        }
        let logs = captured_text();
        assert!(logs.contains("\"event\":\"loop_guard\""), "logs: {logs}");
        assert!(!logs.contains("+919876543210"), "raw number leaked: {logs}");
    }

    #[tokio::test]
    async fn owner_match_ignores_number_formatting() {
        let result = post_as_owner(Some("91 98765 43210")).await;
        assert!(matches!(
            &result,
            Some(Ok((StatusCode::OK, _, body))) if body.contains("<Client>owner-app</Client>")
        ));
    }

    #[tokio::test]
    async fn non_owner_caller_is_screened_through_stream() {
        let result = post_as_owner(Some("+910000000001")).await;
        assert!(matches!(
            &result,
            Some(Ok((StatusCode::OK, _, body))) if body.contains("<Connect><Stream")
        ));
    }

    #[tokio::test]
    async fn unset_owner_number_never_triggers_guard() {
        let result = post_as_owner(None).await;
        assert!(matches!(
            &result,
            Some(Ok((StatusCode::OK, _, body))) if body.contains("<Connect><Stream")
        ));
    }

    #[test]
    fn owner_caller_comparison_handles_unset_and_empty_values() {
        assert!(is_owner_caller(
            Some("+919876543210"),
            Some("+919876543210")
        ));
        assert!(is_owner_caller(Some("+919876543210"), Some("919876543210")));
        assert!(!is_owner_caller(
            Some("+919876543210"),
            Some("+910000000000")
        ));
        assert!(!is_owner_caller(Some("+919876543210"), None));
        assert!(!is_owner_caller(None, Some("+919876543210")));
        assert!(!is_owner_caller(Some("+919876543210"), Some("")));
        assert!(!is_owner_caller(Some("+919876543210"), Some(" + ")));
    }

    #[tokio::test]
    async fn inbound_webhook_tokenizes_caller_and_emits_alias_label_masked() {
        capture_logs();
        let vault = Arc::new(pii_guard::MemoryVault::new());
        let labels = Arc::new(crate::identity::MemoryLabels::new());
        let tenant = crate::identity::tenant_for(DEFAULT_TENANT);
        labels.insert(
            tenant,
            &ports::pii_vault::CallerAlias::new("CALLER-1"),
            "Bhai",
        );
        let Some(mut state) = state_with(PUBLIC_URL) else {
            return;
        };
        state.pii = Some(vault);
        state.labels = labels;
        let result = post_with(state, &base_params(), Some(VALID_SIG)).await;
        assert!(result.is_ok(), "post failed: {result:?}");
        if let Ok((status, _, body)) = result {
            assert_eq!(status, StatusCode::OK);
            assert!(
                body.contains("<Parameter name=\"alias\" value=\"CALLER-1\"/>"),
                "missing alias: {body}"
            );
            assert!(
                body.contains("<Parameter name=\"label\" value=\"Bhai\"/>"),
                "missing label: {body}"
            );
            assert!(
                body.contains("<Parameter name=\"masked\" value=\"91xxxxxx3210\"/>"),
                "missing masked: {body}"
            );
            assert!(!body.contains("9876543210"), "raw number leaked: {body}");
            assert!(!body.contains("+919876543210"), "raw number leaked: {body}");
        }
        let logs = captured_text();
        assert!(!logs.contains("9876543210"), "raw number leaked: {logs}");
    }

    #[tokio::test]
    async fn owner_loop_guard_uses_alias_and_never_raw_number() {
        capture_logs();
        let Some(mut state) = state_with_owner(PUBLIC_URL, Some("+919876543210")) else {
            return;
        };
        state.pii = Some(Arc::new(pii_guard::MemoryVault::new()));
        state.labels = Arc::new(crate::identity::MemoryLabels::new());
        let result = post_with(state, &base_params(), Some(VALID_SIG)).await;
        assert!(matches!(
            &result,
            Ok((StatusCode::OK, _, body))
                if body == "<Response><Dial><Client>owner-app</Client></Dial></Response>"
        ));
        let logs = captured_text();
        assert!(logs.contains("\"event\":\"loop_guard\""), "logs: {logs}");
        assert!(logs.contains("CALLER-1"), "alias missing: {logs}");
        assert!(!logs.contains("9876543210"), "raw number leaked: {logs}");
    }

    #[test]
    fn call_sid_validation_rejects_paths_and_long_values() {
        assert!(is_valid_call_sid("CA1234567890abcdef1234567890abcdef"));
        assert!(!is_valid_call_sid(""));
        assert!(!is_valid_call_sid("CA/../../evil"));
        assert!(!is_valid_call_sid("CA 123"));
        assert!(!is_valid_call_sid(&"A".repeat(65)));
    }
    #[tokio::test]
    async fn greeting_uses_tenant_config_and_logs_consent_event() {
        capture_logs();
        let Some(mut state) = state_with(PUBLIC_URL) else {
            return;
        };
        state.config = Arc::new(crate::config::Store::new(
            crate::config::Config::code_defaults(),
        ));
        state.config.reload(&[crate::config::Overlay {
            greeting: Some("Custom <AI> & greeting".to_owned()),
            ..crate::config::Overlay::default()
        }]);
        state.pii = Some(Arc::new(pii_guard::MemoryVault::new()));
        let result = post_with(state, &base_params(), Some(VALID_SIG)).await;
        assert!(result.is_ok(), "post failed: {result:?}");
        if let Ok((status, _, body)) = result {
            assert_eq!(status, StatusCode::OK);
            assert!(
                body.contains(
                    "<Say language=\"hi-IN\">Custom &lt;AI&gt; &amp; greeting</Say><Connect><Stream"
                ),
                "config greeting missing: {body}"
            );
            assert!(!body.contains("<AI>"), "greeting not escaped: {body}");
        }
        let logs = captured_text();
        assert!(logs.contains("\"event\":\"consent\""), "logs: {logs}");
        assert!(logs.contains("CALLER-1"), "alias missing: {logs}");
        assert!(!logs.contains("9876543210"), "raw number leaked: {logs}");
    }

    #[tokio::test]
    async fn default_greeting_carries_consent_disclosure() {
        let result = post(&base_params(), Some(VALID_SIG)).await;
        assert!(matches!(
            &result,
            Ok((StatusCode::OK, _, body))
                if body.contains("<Say language=\"hi-IN\">Namaste, ye call ek AI assistant dwara record ki ja rahi hai.")
                    && body.contains("</Say><Connect><Stream")
        ));
    }

    #[tokio::test]
    async fn hard_failure_invalid_public_url_serves_fallback_twiml() {
        capture_logs();
        let Some(state) = state_with("http://gateway.test") else {
            return;
        };
        let result = post_with(state, &base_params(), Some(HTTP_PUBLIC_URL_SIG)).await;
        assert!(matches!(
            &result,
            Ok((StatusCode::OK, _, body)) if body == FALLBACK_TWIML
        ));
        let logs = captured_text();
        let line = logs
            .lines()
            .find(|line| line.contains("\"reason\":\"invalid_public_url\""))
            .unwrap_or("");
        assert!(
            line.contains("\"event\":\"fallback_twiml_served\""),
            "line: {line}"
        );
        assert!(line.contains("\"hard_failure\":true"), "line: {line}");
        assert!(!logs.contains("9876543210"), "raw number leaked: {logs}");
    }

    #[tokio::test]
    async fn hard_failure_inbound_telephony_error_serves_fallback_twiml() {
        capture_logs();
        let Some(mut state) = state_with(PUBLIC_URL) else {
            return;
        };
        state.telephony = Arc::new(FailingTelephony);
        let result = post_with(state, &base_params(), Some(VALID_SIG)).await;
        assert!(matches!(
            &result,
            Ok((StatusCode::OK, _, body)) if body == FALLBACK_TWIML
        ));
        let logs = captured_text();
        let line = logs
            .lines()
            .find(|line| line.contains("\"reason\":\"telephony_error\""))
            .unwrap_or("");
        assert!(
            line.contains("\"event\":\"fallback_twiml_served\""),
            "line: {line}"
        );
        assert!(!logs.contains("9876543210"), "raw number leaked: {logs}");
    }

    #[tokio::test]
    async fn hard_failure_loop_guard_telephony_error_serves_fallback_twiml() {
        capture_logs();
        let Some(mut state) = state_with_owner(PUBLIC_URL, Some("+919876543210")) else {
            return;
        };
        state.telephony = Arc::new(FailingTelephony);
        let result = post_with(state, &base_params(), Some(VALID_SIG)).await;
        assert!(matches!(
            &result,
            Ok((StatusCode::OK, _, body)) if body == FALLBACK_TWIML
        ));
        let logs = captured_text();
        let line = logs
            .lines()
            .find(|line| line.contains("\"reason\":\"loop_guard_telephony_error\""))
            .unwrap_or("");
        assert!(
            line.contains("\"event\":\"fallback_twiml_served\""),
            "line: {line}"
        );
        assert!(!logs.contains("9876543210"), "raw number leaked: {logs}");
    }

    #[tokio::test]
    async fn direct_toggle_flip_switches_inbound_branch_under_one_second() {
        capture_logs();
        let flow = Arc::new(policy::ToggleStore::new(policy::ToggleState::On));
        let Some(mut state) = state_with_owner(PUBLIC_URL, None) else {
            return;
        };
        state.flow = flow.clone();

        let before = captured_text().len();
        let first = post_with(state.clone(), &base_params(), Some(VALID_SIG)).await;
        assert!(matches!(first, Ok((StatusCode::OK, _, _))));
        let logs = captured_text();
        let first_logs = &logs[before..];
        assert!(
            first_logs.contains("\"event\":\"call_flow_branch\""),
            "logs: {first_logs}"
        );
        assert!(
            first_logs.contains("\"branch\":\"ai_first\""),
            "logs: {first_logs}"
        );

        let started = tokio::time::Instant::now();
        flow.set(policy::ToggleState::Off);
        let before_off = captured_text().len();
        let second = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            post_with(state, &base_params(), Some(VALID_SIG)),
        )
        .await;
        assert!(matches!(second, Ok(Ok((StatusCode::OK, _, _)))));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        let logs = captured_text();
        let off_logs = &logs[before_off..];
        assert!(
            off_logs.contains("\"branch\":\"forwarded_on_missed_or_busy\""),
            "logs: {off_logs}"
        );
        assert!(off_logs.contains("\"direct\":\"off\""), "logs: {off_logs}");
    }
}
