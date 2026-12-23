//! Call feedback endpoints (T-058): `POST /calls/{call_id}/feedback` stores
//! one thumbs rating per call and `GET /feedback/stats` returns per-mode
//! outcome stats keyed by prompt version plus a monthly rollup.
//!
//! The prompt version key is `policy::prompt_version` over the mode's
//! `system_prompt` + `context_card`, so editing a prompt moves subsequent
//! ratings to a fresh bucket. A call whose mode has no config row is filed
//! under the `prompt_version("", "")` sentinel.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use memory::Rating;
use ports::pii_vault::TenantId;
use serde::Deserialize;
use serde_json::json;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::AppState;

/// Request body for `POST /calls/{call_id}/feedback`.
#[derive(Debug, Deserialize)]
pub struct RateRequest {
    /// `up` or `down`.
    pub rating: String,
}

fn error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

async fn mode_prompt_version(
    pool: &PgPool,
    tenant: Uuid,
    mode: &str,
) -> Result<String, sqlx::Error> {
    let row = sqlx::query(
        "SELECT system_prompt, context_card FROM modes \
         WHERE tenant_id = $1 AND name = $2",
    )
    .bind(tenant)
    .bind(mode)
    .fetch_optional(pool)
    .await?;
    match row {
        Some(row) => {
            let system_prompt: String = row.try_get("system_prompt")?;
            let context_card: String = row.try_get("context_card")?;
            Ok(policy::prompt_version(&system_prompt, &context_card))
        }
        None => Ok(policy::prompt_version("", "")),
    }
}

/// `POST /calls/{call_id}/feedback` — upserts the owner's 👍/👎 rating.
pub(crate) async fn submit(
    State(state): State<Arc<AppState>>,
    Path(call_id): Path<Uuid>,
    Json(body): Json<RateRequest>,
) -> Response {
    let Some(rating) = Rating::parse(body.rating.trim()) else {
        return error(StatusCode::BAD_REQUEST, "invalid rating");
    };
    let tenant = TenantId::new(state.tenant_id());
    let call = match memory::call_by_id(state.pool(), tenant, call_id).await {
        Ok(Some(call)) => call,
        Ok(None) => return error(StatusCode::NOT_FOUND, "call not found"),
        Err(err) => {
            tracing::error!(%err, %call_id, "feedback call lookup failed");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
    };
    let prompt_version =
        match mode_prompt_version(state.pool(), state.tenant_id(), &call.mode).await {
            Ok(version) => version,
            Err(err) => {
                tracing::error!(%err, %call_id, "feedback mode lookup failed");
                return error(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
            }
        };
    match memory::save_rating(state.pool(), tenant, call_id, &prompt_version, rating).await {
        Ok(stored) => {
            tracing::info!(
                call_id = %stored.call_id,
                mode = stored.mode.as_str(),
                prompt_version = stored.prompt_version.as_str(),
                rating = stored.rating.as_str(),
                event = "feedback_saved",
                "call feedback saved"
            );
            (StatusCode::OK, Json(stored)).into_response()
        }
        Err(memory::Error::CallNotFound) => error(StatusCode::NOT_FOUND, "call not found"),
        Err(err) => {
            tracing::error!(%err, %call_id, "feedback save failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

/// `GET /feedback/stats` — per-mode outcome stats + monthly rollup.
pub(crate) async fn stats(State(state): State<Arc<AppState>>) -> Response {
    let tenant = TenantId::new(state.tenant_id());
    match memory::outcome_stats(state.pool(), tenant).await {
        Ok(stats) => Json(stats).into_response(),
        Err(err) => {
            tracing::error!(%err, "feedback stats query failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}
