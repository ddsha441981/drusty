//! Owner call-action endpoints (T-048): `POST /calls/{id}/accept`,
//! `take-message` and `decline`.
//!
//! Each endpoint is authenticated, resolves the call's `call_sid` from the
//! tenant-scoped `calls` row, and forwards the action over the live session
//! control channel. Invalid states map to 409; an optional `Idempotency-Key`
//! header replays the first response for the same call + key.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use policy::{event_name, state_name, CallAction, ControlError};
use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

use crate::AppState;

const IDEMPOTENCY_KEY_HEADER: &str = "idempotency-key";
const MAX_IDEMPOTENCY_KEY_CHARS: usize = 128;

/// `POST /calls/{id}/accept`.
pub(crate) async fn accept(
    State(state): State<Arc<AppState>>,
    Path(call_id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    handle(state, call_id, headers, CallAction::Accept).await
}

/// `POST /calls/{id}/take-message`.
pub(crate) async fn take_message(
    State(state): State<Arc<AppState>>,
    Path(call_id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    handle(state, call_id, headers, CallAction::TakeMessage).await
}

/// `POST /calls/{id}/decline`.
pub(crate) async fn decline(
    State(state): State<Arc<AppState>>,
    Path(call_id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    handle(state, call_id, headers, CallAction::Decline).await
}

fn idempotency_key(headers: &HeaderMap) -> Result<Option<String>, &'static str> {
    let Some(value) = headers.get(IDEMPOTENCY_KEY_HEADER) else {
        return Ok(None);
    };
    let Ok(text) = value.to_str() else {
        return Err("invalid idempotency key");
    };
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_IDEMPOTENCY_KEY_CHARS
        || trimmed.chars().any(|c| !c.is_ascii_graphic())
    {
        return Err("invalid idempotency key");
    }
    Ok(Some(trimmed.to_owned()))
}

fn respond(status: u16, body: Value) -> Response {
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (code, Json(body)).into_response()
}

fn error(status: StatusCode, message: &'static str) -> (u16, Value) {
    (status.as_u16(), json!({ "error": message }))
}

async fn call_sid_for(state: &AppState, call_id: Uuid) -> Result<Option<String>, sqlx::Error> {
    let row =
        sqlx::query("SELECT call_sid FROM calls WHERE id = $1::uuid AND tenant_id = $2::uuid")
            .bind(call_id.to_string())
            .bind(state.tenant_id().to_string())
            .fetch_optional(state.pool())
            .await?;
    match row {
        Some(row) => Ok(Some(row.try_get("call_sid")?)),
        None => Ok(None),
    }
}

async fn execute(state: &AppState, call_id: Uuid, action: CallAction) -> (u16, Value) {
    let call_sid = match call_sid_for(state, call_id).await {
        Ok(Some(call_sid)) => call_sid,
        Ok(None) => return error(StatusCode::NOT_FOUND, "call not found"),
        Err(err) => {
            tracing::error!(%err, %call_id, "call lookup failed");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
    };
    match state.controls().dispatch(&call_sid, action).await {
        Ok(result) => {
            tracing::info!(
                call_sid = %call_sid,
                action = action.as_str(),
                status = result.status.as_str(),
                state = state_name(result.state),
                event = "call_action",
                "call action handled"
            );
            let events: Vec<&'static str> = result.events.iter().map(event_name).collect();
            let next_state = state_name(result.state);
            if result.state.is_terminal() {
                let _ = state.live().call_ended(call_id);
            } else {
                let _ = state.live().state_changed(call_id, next_state);
            }
            (
                StatusCode::OK.as_u16(),
                json!({
                    "action": result.action.as_str(),
                    "status": result.status.as_str(),
                    "state": next_state,
                    "events": events,
                }),
            )
        }
        Err(ControlError::InvalidState {
            state: current,
            action: rejected,
        }) => (
            StatusCode::CONFLICT.as_u16(),
            json!({
                "error": "invalid state",
                "state": state_name(current),
                "action": rejected.as_str(),
            }),
        ),
        Err(ControlError::NotRegistered | ControlError::Closed) => {
            error(StatusCode::CONFLICT, "call not live")
        }
        Err(ControlError::Timeout) => error(StatusCode::GATEWAY_TIMEOUT, "action timeout"),
    }
}

async fn handle(
    state: Arc<AppState>,
    call_id: Uuid,
    headers: HeaderMap,
    action: CallAction,
) -> Response {
    let key = match idempotency_key(&headers) {
        Ok(key) => key,
        Err(message) => {
            let (status, body) = error(StatusCode::BAD_REQUEST, message);
            return respond(status, body);
        }
    };
    if let Some(existing) = &key {
        if let Some((status, body)) = state.cached_action(call_id, existing) {
            return respond(status, body);
        }
    }
    let (status, body) = execute(&state, call_id, action).await;
    if let Some(existing) = key {
        state.cache_action(call_id, existing, status, body.clone());
    }
    respond(status, body)
}
