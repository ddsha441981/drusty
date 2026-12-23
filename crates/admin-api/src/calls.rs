//! `/calls` REST handlers (T-064): filtered + paginated call list with the
//! owner's feedback rating, one-call detail with scrubbed transcript,
//! summary/action items/reason and feedback, and full-text transcript search.
//! Every transcript field returned here is `text_masked` (G8-aligned).

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use memory::CallRecord;
use ports::pii_vault::TenantId;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::AppState;

const DEFAULT_LIMIT: i64 = 20;
const MAX_LIMIT: i64 = 100;
const DEFAULT_SEARCH_LIMIT: usize = 20;

/// One call list row: the stored call plus the owner's feedback rating.
#[derive(Debug, Serialize)]
pub struct CallListItem {
    /// Stored call record (alias-only, masked fields).
    #[serde(flatten)]
    pub call: CallRecord,
    /// Owner thumbs rating (`up` / `down`), `None` when unrated.
    pub feedback: Option<String>,
}

/// Response body for `GET /calls`.
#[derive(Debug, Serialize)]
pub struct CallList {
    /// Matching calls, newest first.
    pub calls: Vec<CallListItem>,
    /// Total matching rows before pagination.
    pub total: i64,
    /// Applied page size.
    pub limit: i64,
    /// Applied offset.
    pub offset: i64,
}

/// Stored feedback summary for one call.
#[derive(Debug, Serialize)]
pub struct CallFeedback {
    /// `up` or `down`.
    pub rating: String,
    /// Prompt version key the rating was filed under (T-058).
    pub prompt_version: String,
    /// Last rating update time (Postgres text).
    pub updated_at: String,
}

/// Response body for `GET /calls/{call_id}`.
#[derive(Debug, Serialize)]
pub struct CallDetail {
    /// Stored call record.
    #[serde(flatten)]
    pub call: CallRecord,
    /// Owner feedback, when rated.
    pub feedback: Option<CallFeedback>,
    /// Scrubbed transcript lines in chronological order.
    pub transcript: Vec<memory::Transcript>,
}

/// Query parameters for `GET /calls`.
#[derive(Debug, Deserialize)]
pub struct ListQuery {
    /// Optional exact mode slug filter.
    pub mode: Option<String>,
    /// Optional feedback filter: `up`, `down` or `none` (unrated).
    pub feedback: Option<String>,
    /// Optional inclusive start date (`YYYY-MM-DD`, UTC day).
    pub from: Option<String>,
    /// Optional inclusive end date (`YYYY-MM-DD`, UTC day).
    pub to: Option<String>,
    /// Page size (default 20, capped at 100).
    pub limit: Option<i64>,
    /// Row offset (default 0).
    pub offset: Option<i64>,
}

/// Response body for `GET /calls/search`.
#[derive(Debug, Serialize)]
pub struct SearchResults {
    /// The trimmed search phrase.
    pub query: String,
    /// Matching scrubbed transcript lines, newest first.
    pub hits: Vec<memory::TranscriptHit>,
}

/// Query parameters for `GET /calls/search`.
#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    /// Search phrase (max 128 chars, no raw phone-number runs).
    pub q: Option<String>,
    /// Optional hit limit (default 20, capped at 200).
    pub limit: Option<usize>,
}

fn fail(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn internal(err: impl std::fmt::Display) -> Response {
    tracing::error!(error = %err, "admin api internal error");
    fail(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
}

fn call_from_row(row: &PgRow) -> Result<CallRecord, sqlx::Error> {
    let action_text: String = row.try_get("action_items")?;
    let action_items: Vec<String> =
        serde_json::from_str(&action_text).map_err(|err| sqlx::Error::Decode(Box::new(err)))?;
    Ok(CallRecord {
        id: row.try_get("id")?,
        call_sid: row.try_get("call_sid")?,
        alias: row.try_get("alias")?,
        mode: row.try_get("mode")?,
        flow: row.try_get("flow")?,
        started_at: row.try_get("started_at")?,
        ended_at: row.try_get("ended_at")?,
        consent_note: row.try_get("consent_note")?,
        urgency_max: row.try_get("urgency_max")?,
        summary: row.try_get("summary")?,
        action_items,
        reason: row.try_get("reason")?,
    })
}

fn validate_mode_filter(raw: Option<&str>) -> Result<Option<String>, Response> {
    let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let valid = value.len() <= 32
        && value
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase())
        && value
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-');
    if !valid {
        return Err(fail(StatusCode::BAD_REQUEST, "invalid mode filter"));
    }
    Ok(Some(value.to_owned()))
}

fn validate_feedback_filter(raw: Option<&str>) -> Result<Option<String>, Response> {
    let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    match value {
        "up" | "down" | "none" => Ok(Some(value.to_owned())),
        _ => Err(fail(
            StatusCode::BAD_REQUEST,
            "feedback must be up, down or none",
        )),
    }
}

fn validate_date(raw: Option<&str>, field: &'static str) -> Result<Option<String>, Response> {
    let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let bytes = value.as_bytes();
    let shaped = bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit());
    if !shaped || value.parse::<jiff::civil::Date>().is_err() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            format!("{field} must be a valid YYYY-MM-DD date"),
        ));
    }
    Ok(Some(value.to_owned()))
}

/// `GET /calls` — filtered, paginated call list with feedback ratings.
pub(crate) async fn list(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListQuery>,
) -> Response {
    let mode = match validate_mode_filter(query.mode.as_deref()) {
        Ok(mode) => mode,
        Err(response) => return response,
    };
    let feedback = match validate_feedback_filter(query.feedback.as_deref()) {
        Ok(feedback) => feedback,
        Err(response) => return response,
    };
    let from = match validate_date(query.from.as_deref(), "from") {
        Ok(from) => from,
        Err(response) => return response,
    };
    let to = match validate_date(query.to.as_deref(), "to") {
        Ok(to) => to,
        Err(response) => return response,
    };
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let offset = query.offset.unwrap_or(0).max(0);
    let tenant = state.tenant_id();
    let total: i64 = match sqlx::query_scalar(
        "SELECT COUNT(*) FROM calls c \
         LEFT JOIN call_feedback f ON f.tenant_id = c.tenant_id AND f.call_id = c.id \
         WHERE c.tenant_id = $1 \
           AND ($2::text IS NULL OR c.mode = $2) \
           AND ($3::text IS NULL OR ($3 = 'none' AND f.rating IS NULL) OR f.rating = $3) \
           AND ($4::date IS NULL OR c.started_at >= $4::date) \
           AND ($5::date IS NULL OR c.started_at < ($5::date + INTERVAL '1 day'))",
    )
    .bind(tenant)
    .bind(mode.as_deref())
    .bind(feedback.as_deref())
    .bind(from.as_deref())
    .bind(to.as_deref())
    .fetch_one(state.pool())
    .await
    {
        Ok(total) => total,
        Err(err) => return internal(err),
    };
    let rows = match sqlx::query(
        "SELECT c.id, c.call_sid, c.alias, c.mode, c.flow, \
                c.started_at::text AS started_at, c.ended_at::text AS ended_at, \
                c.consent_note, c.urgency_max, c.summary, \
                c.action_items::text AS action_items, c.reason, f.rating AS feedback \
         FROM calls c \
         LEFT JOIN call_feedback f ON f.tenant_id = c.tenant_id AND f.call_id = c.id \
         WHERE c.tenant_id = $1 \
           AND ($2::text IS NULL OR c.mode = $2) \
           AND ($3::text IS NULL OR ($3 = 'none' AND f.rating IS NULL) OR f.rating = $3) \
           AND ($4::date IS NULL OR c.started_at >= $4::date) \
           AND ($5::date IS NULL OR c.started_at < ($5::date + INTERVAL '1 day')) \
         ORDER BY c.started_at DESC, c.id DESC \
         LIMIT $6 OFFSET $7",
    )
    .bind(tenant)
    .bind(mode.as_deref())
    .bind(feedback.as_deref())
    .bind(from.as_deref())
    .bind(to.as_deref())
    .bind(limit)
    .bind(offset)
    .fetch_all(state.pool())
    .await
    {
        Ok(rows) => rows,
        Err(err) => return internal(err),
    };
    let mut calls = Vec::with_capacity(rows.len());
    for row in &rows {
        let call = match call_from_row(row) {
            Ok(call) => call,
            Err(err) => return internal(err),
        };
        let rating: Option<String> = match row.try_get("feedback") {
            Ok(rating) => rating,
            Err(err) => return internal(err),
        };
        calls.push(CallListItem {
            call,
            feedback: rating,
        });
    }
    Json(CallList {
        calls,
        total,
        limit,
        offset,
    })
    .into_response()
}

/// `GET /calls/search?q=...` — full-text search over scrubbed transcripts.
pub(crate) async fn search(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> Response {
    let phrase = query.q.as_deref().map(str::trim).unwrap_or_default();
    if phrase.is_empty() {
        return fail(StatusCode::BAD_REQUEST, "query is required");
    }
    let limit = query
        .limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, memory::MAX_QUERY_LIMIT);
    let tenant = TenantId::new(state.tenant_id());
    match memory::search_transcripts(state.pool(), tenant, phrase, limit).await {
        Ok(hits) => Json(SearchResults {
            query: phrase.to_owned(),
            hits,
        })
        .into_response(),
        Err(memory::Error::InvalidSearchQuery) => fail(
            StatusCode::BAD_REQUEST,
            "query must be at most 128 characters",
        ),
        Err(memory::Error::RawNumberRejected) => fail(
            StatusCode::BAD_REQUEST,
            "query must not contain a phone number",
        ),
        Err(err) => internal(err),
    }
}

/// `GET /calls/{call_id}` — call detail with masked transcript and feedback.
pub(crate) async fn detail(
    State(state): State<Arc<AppState>>,
    Path(call_id): Path<Uuid>,
) -> Response {
    let tenant = TenantId::new(state.tenant_id());
    let call = match memory::call_by_id(state.pool(), tenant, call_id).await {
        Ok(Some(call)) => call,
        Ok(None) => return fail(StatusCode::NOT_FOUND, "call not found"),
        Err(err) => return internal(err),
    };
    let transcript = match memory::call_transcripts(state.pool(), tenant, call_id).await {
        Ok(transcript) => transcript,
        Err(err) => return internal(err),
    };
    let feedback = match feedback_for(state.pool(), state.tenant_id(), call_id).await {
        Ok(feedback) => feedback,
        Err(err) => return internal(err),
    };
    Json(CallDetail {
        call,
        feedback,
        transcript,
    })
    .into_response()
}

async fn feedback_for(
    pool: &PgPool,
    tenant: Uuid,
    call_id: Uuid,
) -> Result<Option<CallFeedback>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT rating, prompt_version, updated_at::text AS updated_at \
         FROM call_feedback WHERE tenant_id = $1 AND call_id = $2",
    )
    .bind(tenant)
    .bind(call_id)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(CallFeedback {
        rating: row.try_get("rating")?,
        prompt_version: row.try_get("prompt_version")?,
        updated_at: row.try_get("updated_at")?,
    }))
}
