//! `/providers` REST handlers (T-022): list (masked), add, rotate, disable
//! and test-ping. Responses only ever expose `MaskedKey` (`****last4`).

use std::sync::Arc;
use std::time::Instant;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use router::vault::{MaskedKey, SecretKey};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

use crate::AppState;

const MAX_NAME_LEN: usize = 100;
const MAX_URL_LEN: usize = 500;
const MAX_KIND_LEN: usize = 50;
const MAX_LABEL_LEN: usize = 100;
const MAX_SECRET_LEN: usize = 4096;
const DEFAULT_PRIORITY: i32 = 100;
const DEFAULT_WEIGHT: i32 = 1;
const DEFAULT_LABEL: &str = "primary";

/// One provider with its masked keys (never ciphertext or plaintext).
#[derive(Debug, Clone, Serialize)]
pub struct View {
    /// Provider row id.
    pub id: Uuid,
    /// Provider display name.
    pub name: String,
    /// OpenAI-compatible base URL.
    pub base_url: String,
    /// Provider kind (`openai-compatible`, …).
    pub kind: String,
    /// Pool priority (lower is preferred).
    pub priority: i32,
    /// Pool weight (higher wins ties).
    pub weight: i32,
    /// Whether the provider is eligible for routing.
    pub enabled: bool,
    /// Last ping status (`unknown` / `healthy` / `unhealthy`).
    pub status: String,
    /// Masked key views (`****last4` only).
    pub keys: Vec<MaskedKey>,
}

/// Response body for `GET /providers`.
#[derive(Debug, Serialize)]
pub struct List {
    /// All providers for the configured tenant.
    pub providers: Vec<View>,
}

/// Request body for `POST /providers`. Never logged or debug-printed.
#[derive(Deserialize)]
pub struct Add {
    /// Provider display name (unique per tenant).
    pub name: String,
    /// OpenAI-compatible base URL (`http://` or `https://`).
    pub base_url: String,
    /// Provider kind.
    pub kind: String,
    /// Optional pool priority (default 100, lower is preferred).
    pub priority: Option<i32>,
    /// Optional pool weight (default 1, higher wins ties).
    pub weight: Option<i32>,
    /// Optional label for the initial key (default `primary`).
    pub label: Option<String>,
    /// Optional initial provider secret (encrypted at rest).
    pub secret: Option<String>,
}

/// Request body for `PUT /providers/{id}` — partial metadata update.
#[derive(Deserialize)]
pub struct Update {
    /// Optional new display name (unique per tenant).
    pub name: Option<String>,
    /// Optional new OpenAI-compatible base URL.
    pub base_url: Option<String>,
    /// Optional new provider kind.
    pub kind: Option<String>,
    /// Optional new pool priority (0..=10000).
    pub priority: Option<i32>,
    /// Optional new pool weight (1..=1000).
    pub weight: Option<i32>,
    /// Optional enabled flag (re-enable a disabled provider).
    pub enabled: Option<bool>,
}

/// Response body for `GET /keys/health`.
#[derive(Debug, Serialize)]
pub struct KeyHealthList {
    /// Masked keys with request/error counters and cooldown state.
    pub keys: Vec<router::vault::KeyHealth>,
}

/// Request body for `POST /providers/{id}/rotate`. Never logged.
#[derive(Deserialize)]
pub struct Rotate {
    /// New provider secret (encrypted at rest).
    pub secret: String,
    /// Optional label for the new key (default `primary`).
    pub label: Option<String>,
}

/// Result of a provider `/models` test-ping.
#[derive(Debug, Serialize)]
pub struct Ping {
    /// Whether the `/models` request returned a 2xx status.
    pub ok: bool,
    /// Upstream HTTP status when a response was received.
    pub http_status: Option<u16>,
    /// Measured request latency in milliseconds.
    pub latency_ms: u64,
    /// Short human-readable outcome (never contains key material).
    pub detail: String,
}

struct ProviderRow {
    id: Uuid,
    name: String,
    base_url: String,
    kind: String,
    priority: i32,
    weight: i32,
    enabled: bool,
    status: String,
}

impl ProviderRow {
    fn from_db(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            base_url: row.try_get("base_url")?,
            kind: row.try_get("kind")?,
            priority: row.try_get("priority")?,
            weight: row.try_get("weight")?,
            enabled: row.try_get("enabled")?,
            status: row.try_get("status")?,
        })
    }
}

pub(crate) struct ApiError {
    status: StatusCode,
    message: &'static str,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, message: &'static str) -> Self {
        Self { status, message }
    }

    fn bad_request(message: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message,
        }
    }

    fn not_found() -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: "provider not found",
        }
    }

    fn conflict() -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: "provider name already exists",
        }
    }

    fn internal() -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "internal error",
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

pub(crate) fn internal<E: std::fmt::Display>(err: E) -> ApiError {
    tracing::error!(error = %err, "admin api internal error");
    ApiError::internal()
}

struct ValidAdd {
    name: String,
    base_url: String,
    kind: String,
    priority: i32,
    weight: i32,
    label: String,
    secret: Option<SecretKey>,
}

fn validate_add(body: Add) -> Result<ValidAdd, ApiError> {
    let name = body.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("name is required"));
    }
    if name.len() > MAX_NAME_LEN {
        return Err(ApiError::bad_request("name is too long"));
    }
    let base_url = body.base_url.trim();
    if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
        return Err(ApiError::bad_request(
            "base_url must start with http:// or https://",
        ));
    }
    if base_url.len() > MAX_URL_LEN {
        return Err(ApiError::bad_request("base_url is too long"));
    }
    let kind = body.kind.trim();
    if kind.is_empty() {
        return Err(ApiError::bad_request("kind is required"));
    }
    if kind.len() > MAX_KIND_LEN {
        return Err(ApiError::bad_request("kind is too long"));
    }
    let priority = body.priority.unwrap_or(DEFAULT_PRIORITY);
    if !(0..=10_000).contains(&priority) {
        return Err(ApiError::bad_request("priority out of range"));
    }
    let weight = body.weight.unwrap_or(DEFAULT_WEIGHT);
    if !(1..=1_000).contains(&weight) {
        return Err(ApiError::bad_request("weight out of range"));
    }
    let label = validate_label(body.label.as_deref())?;
    let secret = match body.secret.as_deref() {
        Some(raw) => Some(validate_secret(raw)?),
        None => None,
    };
    Ok(ValidAdd {
        name: name.to_owned(),
        base_url: base_url.to_owned(),
        kind: kind.to_owned(),
        priority,
        weight,
        label,
        secret,
    })
}

struct ValidUpdate {
    name: Option<String>,
    base_url: Option<String>,
    kind: Option<String>,
    priority: Option<i32>,
    weight: Option<i32>,
    enabled: Option<bool>,
}

fn validate_update(body: Update) -> Result<ValidUpdate, ApiError> {
    let valid = ValidUpdate {
        name: body.name.as_deref().map(validate_name).transpose()?,
        base_url: body
            .base_url
            .as_deref()
            .map(validate_base_url)
            .transpose()?,
        kind: body.kind.as_deref().map(validate_kind).transpose()?,
        priority: body.priority.map(validate_priority).transpose()?,
        weight: body.weight.map(validate_weight).transpose()?,
        enabled: body.enabled,
    };
    if valid.name.is_none()
        && valid.base_url.is_none()
        && valid.kind.is_none()
        && valid.priority.is_none()
        && valid.weight.is_none()
        && valid.enabled.is_none()
    {
        return Err(ApiError::bad_request("no fields to update"));
    }
    Ok(valid)
}

fn validate_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("name is required"));
    }
    if name.len() > MAX_NAME_LEN {
        return Err(ApiError::bad_request("name is too long"));
    }
    Ok(name.to_owned())
}

fn validate_base_url(raw: &str) -> Result<String, ApiError> {
    let base_url = raw.trim();
    if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
        return Err(ApiError::bad_request(
            "base_url must start with http:// or https://",
        ));
    }
    if base_url.len() > MAX_URL_LEN {
        return Err(ApiError::bad_request("base_url is too long"));
    }
    Ok(base_url.to_owned())
}

fn validate_kind(raw: &str) -> Result<String, ApiError> {
    let kind = raw.trim();
    if kind.is_empty() {
        return Err(ApiError::bad_request("kind is required"));
    }
    if kind.len() > MAX_KIND_LEN {
        return Err(ApiError::bad_request("kind is too long"));
    }
    Ok(kind.to_owned())
}

fn validate_priority(priority: i32) -> Result<i32, ApiError> {
    if !(0..=10_000).contains(&priority) {
        return Err(ApiError::bad_request("priority out of range"));
    }
    Ok(priority)
}

fn validate_weight(weight: i32) -> Result<i32, ApiError> {
    if !(1..=1_000).contains(&weight) {
        return Err(ApiError::bad_request("weight out of range"));
    }
    Ok(weight)
}

fn validate_rotate(body: Rotate) -> Result<(String, SecretKey), ApiError> {
    let label = validate_label(body.label.as_deref())?;
    let secret = validate_secret(&body.secret)?;
    Ok((label, secret))
}

fn validate_label(raw: Option<&str>) -> Result<String, ApiError> {
    let label = raw.map(str::trim).unwrap_or(DEFAULT_LABEL);
    if label.is_empty() {
        return Err(ApiError::bad_request("label is required"));
    }
    if label.len() > MAX_LABEL_LEN {
        return Err(ApiError::bad_request("label is too long"));
    }
    Ok(label.to_owned())
}

fn validate_secret(raw: &str) -> Result<SecretKey, ApiError> {
    let secret = raw.trim();
    if secret.is_empty() {
        return Err(ApiError::bad_request("secret is required"));
    }
    if secret.len() > MAX_SECRET_LEN {
        return Err(ApiError::bad_request("secret is too long"));
    }
    Ok(SecretKey::new(secret))
}

fn row_to_view(row: ProviderRow, keys: &[MaskedKey]) -> View {
    let provider_keys = keys
        .iter()
        .filter(|key| key.provider_id == row.id)
        .cloned()
        .collect();
    View {
        id: row.id,
        name: row.name,
        base_url: row.base_url,
        kind: row.kind,
        priority: row.priority,
        weight: row.weight,
        enabled: row.enabled,
        status: row.status,
        keys: provider_keys,
    }
}

async fn all_views(state: &AppState, rows: Vec<ProviderRow>) -> Result<Vec<View>, ApiError> {
    let keys = state.keys.list(state.tenant_id()).await.map_err(internal)?;
    Ok(rows
        .into_iter()
        .map(|row| row_to_view(row, &keys))
        .collect())
}

async fn one_view(state: &AppState, row: ProviderRow) -> Result<View, ApiError> {
    let keys = state.keys.list(state.tenant_id()).await.map_err(internal)?;
    Ok(row_to_view(row, &keys))
}

/// `GET /providers` — lists tenant providers with masked keys.
pub(crate) async fn list(State(state): State<Arc<AppState>>) -> Result<Json<List>, ApiError> {
    let rows = sqlx::query(
        "SELECT id, name, base_url, kind, priority, weight, enabled, status \
         FROM providers WHERE tenant_id = $1 ORDER BY priority ASC, name ASC",
    )
    .bind(state.tenant_id())
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?
    .iter()
    .map(ProviderRow::from_db)
    .collect::<Result<Vec<_>, _>>()
    .map_err(internal)?;
    let providers = all_views(&state, rows).await?;
    Ok(Json(List { providers }))
}

/// `POST /providers` — creates a provider and optional encrypted initial key.
pub(crate) async fn add(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Add>,
) -> Result<(StatusCode, Json<View>), ApiError> {
    let valid = validate_add(body)?;
    let tenant = state.tenant_id();
    let inserted = sqlx::query(
        "INSERT INTO providers (tenant_id, name, base_url, kind, priority, weight, enabled) \
         VALUES ($1, $2, $3, $4, $5, $6, true) \
         RETURNING id, name, base_url, kind, priority, weight, enabled, status",
    )
    .bind(tenant)
    .bind(&valid.name)
    .bind(&valid.base_url)
    .bind(&valid.kind)
    .bind(valid.priority)
    .bind(valid.weight)
    .fetch_one(&state.pool)
    .await;
    let row = match inserted {
        Ok(row) => ProviderRow::from_db(&row).map_err(internal)?,
        Err(err) if is_unique_violation(&err) => return Err(ApiError::conflict()),
        Err(err) => return Err(internal(err)),
    };
    if let Some(secret) = valid.secret.as_ref() {
        if let Err(err) = state
            .keys
            .create(tenant, row.id, &valid.label, secret)
            .await
        {
            if let Err(cleanup) =
                sqlx::query("DELETE FROM providers WHERE id = $1 AND tenant_id = $2")
                    .bind(row.id)
                    .bind(tenant)
                    .execute(&state.pool)
                    .await
            {
                tracing::error!(error = %cleanup, provider_id = %row.id, "provider rollback failed");
            }
            return Err(internal(err));
        }
    }
    state.reload_routes().await.map_err(internal)?;
    tracing::info!(provider_id = %row.id, "provider added");
    Ok((StatusCode::CREATED, Json(one_view(&state, row).await?)))
}

/// `POST /providers/{id}/rotate` — adds a new key and disables older keys.
pub(crate) async fn rotate(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(body): Json<Rotate>,
) -> Result<(StatusCode, Json<MaskedKey>), ApiError> {
    let tenant = state.tenant_id();
    ensure_provider(&state, tenant, id).await?;
    let (label, secret) = validate_rotate(body)?;
    let created = state
        .keys
        .create(tenant, id, &label, &secret)
        .await
        .map_err(internal)?;
    let keys = state.keys.list(tenant).await.map_err(internal)?;
    for key in keys {
        if key.provider_id == id && key.id != created.id && key.enabled {
            state
                .keys
                .set_enabled(tenant, key.id, false)
                .await
                .map_err(internal)?;
        }
    }
    state.reload_routes().await.map_err(internal)?;
    tracing::info!(provider_id = %id, key_id = %created.id, "provider key rotated");
    Ok((StatusCode::CREATED, Json(created)))
}

/// `POST /providers/{id}/disable` — excludes the provider from routing pools.
pub(crate) async fn disable(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<View>, ApiError> {
    let tenant = state.tenant_id();
    let updated = sqlx::query(
        "UPDATE providers SET enabled = false WHERE id = $1 AND tenant_id = $2 \
         RETURNING id, name, base_url, kind, priority, weight, enabled, status",
    )
    .bind(id)
    .bind(tenant)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(ApiError::not_found)?;
    let row = ProviderRow::from_db(&updated).map_err(internal)?;
    state.reload_routes().await.map_err(internal)?;
    tracing::info!(provider_id = %id, "provider disabled");
    Ok(Json(one_view(&state, row).await?))
}

/// `PUT /providers/{id}` — partial update of provider metadata (edit form).
pub(crate) async fn update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(body): Json<Update>,
) -> Result<Json<View>, ApiError> {
    let valid = validate_update(body)?;
    let tenant = state.tenant_id();
    let updated = sqlx::query(
        "UPDATE providers SET \
            name = COALESCE($3::text, name), \
            base_url = COALESCE($4::text, base_url), \
            kind = COALESCE($5::text, kind), \
            priority = COALESCE($6::int, priority), \
            weight = COALESCE($7::int, weight), \
            enabled = COALESCE($8::bool, enabled) \
         WHERE id = $1 AND tenant_id = $2 \
         RETURNING id, name, base_url, kind, priority, weight, enabled, status",
    )
    .bind(id)
    .bind(tenant)
    .bind(valid.name.as_deref())
    .bind(valid.base_url.as_deref())
    .bind(valid.kind.as_deref())
    .bind(valid.priority)
    .bind(valid.weight)
    .bind(valid.enabled)
    .fetch_optional(&state.pool)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            ApiError::conflict()
        } else {
            internal(err)
        }
    })?
    .ok_or_else(ApiError::not_found)?;
    let row = ProviderRow::from_db(&updated).map_err(internal)?;
    state.reload_routes().await.map_err(internal)?;
    tracing::info!(provider_id = %id, "provider updated");
    Ok(Json(one_view(&state, row).await?))
}

/// `GET /keys/health` — masked keys with requests/errors/cooldown-until.
pub(crate) async fn key_health(
    State(state): State<Arc<AppState>>,
) -> Result<Json<KeyHealthList>, ApiError> {
    let keys = state
        .keys
        .health(state.tenant_id())
        .await
        .map_err(internal)?;
    Ok(Json(KeyHealthList { keys }))
}

/// `POST /providers/{id}/ping` — probes `{base_url}/models` and records health.
pub(crate) async fn ping(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<Ping>, ApiError> {
    let tenant = state.tenant_id();
    let row = sqlx::query(
        "SELECT id, name, base_url, kind, priority, weight, enabled, status \
         FROM providers WHERE id = $1 AND tenant_id = $2",
    )
    .bind(id)
    .bind(tenant)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(ApiError::not_found)?;
    let row = ProviderRow::from_db(&row).map_err(internal)?;

    let keys = state.keys.list(tenant).await.map_err(internal)?;
    let active_key = keys
        .into_iter()
        .find(|key| key.provider_id == id && key.enabled);
    let secret = match active_key {
        Some(key) => Some(state.keys.reveal(tenant, key.id).await.map_err(internal)?),
        None => None,
    };

    let url = format!("{}/models", row.base_url.trim_end_matches('/'));
    let mut request = state.http.get(&url);
    if let Some(secret) = secret.as_ref() {
        request = request.bearer_auth(secret.expose());
    }
    let started = Instant::now();
    let outcome = request.send().await;
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let (ok, http_status, detail) = match outcome {
        Ok(response) => {
            let status = response.status();
            let ok = status.is_success();
            let detail = if ok {
                "models probe ok"
            } else {
                "provider returned error status"
            };
            (ok, Some(status.as_u16()), detail)
        }
        Err(err) => {
            tracing::warn!(error = %err, provider_id = %id, "provider ping failed");
            (false, None, "request failed")
        }
    };

    let health = if ok { "healthy" } else { "unhealthy" };
    sqlx::query("UPDATE providers SET status = $1 WHERE id = $2 AND tenant_id = $3")
        .bind(health)
        .bind(id)
        .bind(tenant)
        .execute(&state.pool)
        .await
        .map_err(internal)?;

    Ok(Json(Ping {
        ok,
        http_status,
        latency_ms,
        detail: detail.to_owned(),
    }))
}

async fn ensure_provider(state: &AppState, tenant: Uuid, id: Uuid) -> Result<(), ApiError> {
    let found: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM providers WHERE id = $1 AND tenant_id = $2")
            .bind(id)
            .bind(tenant)
            .fetch_optional(&state.pool)
            .await
            .map_err(internal)?;
    if found.is_none() {
        return Err(ApiError::not_found());
    }
    Ok(())
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .is_some_and(|db| db.is_unique_violation())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add_body(name: &str, base_url: &str, secret: Option<&str>) -> Add {
        Add {
            name: name.to_owned(),
            base_url: base_url.to_owned(),
            kind: "openai-compatible".to_owned(),
            priority: None,
            weight: None,
            label: None,
            secret: secret.map(str::to_owned),
        }
    }

    #[test]
    fn add_validation_rejects_bad_inputs_and_defaults_good_ones() {
        let ok = validate_add(add_body("openrouter", "https://openrouter.ai/api/v1", None));
        assert!(ok.is_ok());
        if let Ok(valid) = ok {
            assert_eq!(valid.priority, DEFAULT_PRIORITY);
            assert_eq!(valid.weight, DEFAULT_WEIGHT);
            assert_eq!(valid.label, DEFAULT_LABEL);
            assert!(valid.secret.is_none());
        }
        assert!(validate_add(add_body("", "https://x.test", None)).is_err());
        assert!(validate_add(add_body("x", "ftp://x.test", None)).is_err());
        assert!(validate_add(add_body("x", "https://x.test", Some("  "))).is_err());
        let too_long = "s".repeat(MAX_SECRET_LEN + 1);
        assert!(validate_add(add_body("x", "https://x.test", Some(&too_long))).is_err());
    }

    #[test]
    fn update_validation_rejects_empty_and_bad_fields() {
        let empty = Update {
            name: None,
            base_url: None,
            kind: None,
            priority: None,
            weight: None,
            enabled: None,
        };
        assert!(validate_update(empty).is_err());
        let ok = validate_update(Update {
            name: Some(" renamed ".to_owned()),
            base_url: None,
            kind: None,
            priority: Some(5),
            weight: None,
            enabled: Some(false),
        });
        assert!(
            matches!(&ok, Ok(v) if v.name.as_deref() == Some("renamed") && v.enabled == Some(false))
        );
        assert!(validate_update(Update {
            name: None,
            base_url: Some("ftp://bad".to_owned()),
            kind: None,
            priority: None,
            weight: None,
            enabled: None,
        })
        .is_err());
        assert!(validate_update(Update {
            name: None,
            base_url: None,
            kind: None,
            priority: Some(-1),
            weight: Some(0),
            enabled: None,
        })
        .is_err());
    }

    #[test]
    fn rotate_validation_requires_secret() {
        assert!(validate_rotate(Rotate {
            secret: "sk-new-secret".to_owned(),
            label: None,
        })
        .is_ok());
        assert!(validate_rotate(Rotate {
            secret: "   ".to_owned(),
            label: None,
        })
        .is_err());
    }
}
