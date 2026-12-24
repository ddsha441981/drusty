//! Short-lived voice-room token endpoint (T-088, ADR-023).
//!
//! `POST /calls/{call_id}/voice-token` sits behind the admin auth middleware
//! (bearer or panel session cookie). It mints a room-scoped LiveKit join token
//! for the owner (`identity = owner`, room `call-<call_sid>`) with the
//! configured short TTL. The token is returned once in the JSON body and is
//! never logged.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use ports::pii_vault::TenantId;
use ports::voice_room::{ParticipantIdentity, RoomName, TokenRequest};
use serde::Serialize;
use uuid::Uuid;

use crate::{AppState, Error};

/// Minimum accepted voice-room token lifetime in seconds.
pub const MIN_TOKEN_TTL_SECS: u64 = 60;
/// Maximum accepted voice-room token lifetime in seconds.
pub const MAX_TOKEN_TTL_SECS: u64 = 120;

/// Response body for `POST /calls/{call_id}/voice-token`.
///
/// Intentionally not `Debug`: the `token` field must never be logged.
#[derive(Serialize)]
pub struct TokenResponse {
    /// Room the token is scoped to (`call-<call_sid>`).
    pub room: String,
    /// Short-lived room-scoped join token.
    pub token: String,
    /// LiveKit signaling URL (`wss://...`).
    pub url: String,
    /// Token lifetime in seconds.
    pub expires_in: u64,
}

/// Parses `LIVEKIT_TOKEN_TTL_SECS`, enforcing the 60–120 s window.
pub(crate) fn parse_token_ttl(raw: &str) -> Result<Duration, Error> {
    let secs: u64 = raw
        .parse()
        .map_err(|_| Error::Config("LIVEKIT_TOKEN_TTL_SECS is not a number"))?;
    if !(MIN_TOKEN_TTL_SECS..=MAX_TOKEN_TTL_SECS).contains(&secs) {
        return Err(Error::Config(
            "LIVEKIT_TOKEN_TTL_SECS must be between 60 and 120",
        ));
    }
    Ok(Duration::from_secs(secs))
}

fn error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

/// `POST /calls/{call_id}/voice-token` — mints a short-lived, room-scoped
/// LiveKit join token for the owner of an existing active call.
pub async fn mint(State(state): State<Arc<AppState>>, Path(call_id): Path<Uuid>) -> Response {
    let Some(provider) = state.voice_room() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "voice room not configured");
    };
    let Some(url) = state.voice_room_url() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "voice room not configured");
    };
    let tenant = TenantId::new(state.tenant_id());
    let call = match memory::call_by_id(state.pool(), tenant, call_id).await {
        Ok(Some(call)) => call,
        Ok(None) => return error(StatusCode::NOT_FOUND, "call not found"),
        Err(err) => {
            tracing::error!(error = %err, call_id = %call_id, "voice token call lookup failed");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
    };
    if call.ended_at.is_some() {
        return error(StatusCode::CONFLICT, "call not active");
    }

    let room = RoomName::new(format!("call-{}", call.call_sid));
    let ttl = state.voice_token_ttl();
    let request = TokenRequest {
        room: room.clone(),
        identity: ParticipantIdentity::new("owner"),
        ttl,
    };
    match provider.mint_token(&request).await {
        Ok(token) => {
            tracing::info!(
                call_id = %call_id,
                room = %room.as_str(),
                expires_in = ttl.as_secs(),
                "voice room token minted"
            );
            (
                StatusCode::OK,
                Json(TokenResponse {
                    room: room.as_str().to_owned(),
                    token: token.as_str().to_owned(),
                    url: url.to_owned(),
                    expires_in: ttl.as_secs(),
                }),
            )
                .into_response()
        }
        Err(err) => {
            tracing::warn!(call_id = %call_id, error = %err, "voice room token mint failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_token_ttl_bounds() {
        assert!(matches!(parse_token_ttl("60"), Ok(d) if d.as_secs() == 60));
        assert!(matches!(parse_token_ttl("90"), Ok(d) if d.as_secs() == 90));
        assert!(matches!(parse_token_ttl("120"), Ok(d) if d.as_secs() == 120));
    }

    #[test]
    fn parse_token_ttl_rejects_out_of_window() {
        assert!(matches!(parse_token_ttl("59"), Err(Error::Config(_))));
        assert!(matches!(parse_token_ttl("121"), Err(Error::Config(_))));
        assert!(matches!(parse_token_ttl("0"), Err(Error::Config(_))));
        assert!(matches!(parse_token_ttl("abc"), Err(Error::Config(_))));
    }
}
