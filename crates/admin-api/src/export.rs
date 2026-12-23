//! Owner export endpoint (T-037): `GET /calls/{call_id}/export`.
//!
//! Deliberately outside the global auth middleware: without a valid app
//! bearer session the response contains masked transcripts only (never a
//! 401-with-data). With a valid bearer session and an attached vault, aliases
//! are resolved for the owner. Error bodies never contain raw data.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use ports::pii_vault::TenantId;
use uuid::Uuid;

use crate::{auth, AppState};

pub(crate) async fn export_call(
    State(state): State<Arc<AppState>>,
    Path(call_id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    let authenticated = auth::headers_authorized(&headers, state.config.admin_password());
    let tenant = TenantId::new(state.tenant_id());
    match memory::export_call(
        state.pool(),
        tenant,
        call_id,
        authenticated,
        state.pii_vault(),
    )
    .await
    {
        Ok(export) => (StatusCode::OK, Json(export)).into_response(),
        Err(memory::Error::CallNotFound) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "call not found" })),
        )
            .into_response(),
        Err(err) => {
            tracing::error!(error = %err, "call export failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "internal error" })),
            )
                .into_response()
        }
    }
}
