//! `/modes` REST handlers (T-063): list every tenant mode config
//! (enabled + disabled) and partial-update one mode. Writes persist to the
//! `modes` table and reload the shared [`policy::ModeRegistry`] so the next
//! call reads the new prompt without a restart.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use policy::{LanguageMix, ModeConfig, ModeError, ModePolicy};
use ports::pii_vault::TenantId;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::postgres::PgRow;
use sqlx::Row;

use crate::AppState;

const LIST_SQL: &str = r#"SELECT name, persona_name, system_prompt, voice, rate, language_mix,
       policy::text AS policy, context_card, enabled,
       to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS updated_at
FROM modes WHERE tenant_id = $1 ORDER BY name"#;

const UPDATE_SQL: &str = r#"UPDATE modes
SET persona_name = $3, system_prompt = $4, voice = $5, rate = $6,
    language_mix = $7, policy = $8::jsonb, context_card = $9, enabled = $10,
    updated_at = now()
WHERE tenant_id = $1 AND name = $2
RETURNING name, persona_name, system_prompt, voice, rate, language_mix,
          policy::text AS policy, context_card, enabled,
          to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS updated_at"#;

/// One mode config as returned by `GET /modes` and `PUT /modes/{name}`.
#[derive(Debug, Clone, Serialize)]
pub struct View {
    /// Config-row slug (`normal`, `interview`, …).
    pub name: String,
    /// Display name the assistant uses for this mode.
    pub persona_name: String,
    /// System prompt for the brain.
    pub system_prompt: String,
    /// TTS voice identifier.
    pub voice: String,
    /// Speech rate multiplier (0.5–2.0).
    pub rate: f64,
    /// Language mix (`hinglish` / `hindi` / `english`).
    pub language_mix: String,
    /// Policy schema (detail sharing, transfer, message/callback switches).
    pub policy: ModePolicy,
    /// Context card injected into the prompt.
    pub context_card: String,
    /// Whether the mode is active in the registry snapshot.
    pub enabled: bool,
    /// Prompt version key (`policy::prompt_version`, T-058).
    pub prompt_version: String,
    /// Last update time (RFC 3339, UTC).
    pub updated_at: String,
}

/// Response body for `GET /modes`.
#[derive(Debug, Serialize)]
pub struct List {
    /// All tenant modes, enabled and disabled, sorted by name.
    pub modes: Vec<View>,
}

/// Request body for `PUT /modes/{name}` — partial update of mode fields.
#[derive(Debug, Deserialize)]
pub struct Update {
    /// Optional new persona display name.
    pub persona_name: Option<String>,
    /// Optional new system prompt.
    pub system_prompt: Option<String>,
    /// Optional new TTS voice identifier.
    pub voice: Option<String>,
    /// Optional new speech rate (0.5–2.0).
    pub rate: Option<f64>,
    /// Optional new language mix (`hinglish` / `hindi` / `english`).
    pub language_mix: Option<String>,
    /// Optional replacement policy object (strict schema).
    pub policy: Option<Value>,
    /// Optional new context card.
    pub context_card: Option<String>,
    /// Optional enabled flag (toggles registry participation).
    pub enabled: Option<bool>,
}

struct StoredMode {
    config: ModeConfig,
    enabled: bool,
    updated_at: String,
}

impl StoredMode {
    fn view(self) -> View {
        let config = self.config;
        View {
            prompt_version: config.prompt_version(),
            name: config.name,
            persona_name: config.persona_name,
            system_prompt: config.system_prompt,
            voice: config.voice,
            rate: config.rate,
            language_mix: config.language_mix.as_str().to_owned(),
            policy: config.policy,
            context_card: config.context_card,
            enabled: self.enabled,
            updated_at: self.updated_at,
        }
    }
}

fn stored_from_row(row: &PgRow) -> Result<StoredMode, ModeError> {
    let name: String = row.try_get("name")?;
    let persona_name: String = row.try_get("persona_name")?;
    let system_prompt: String = row.try_get("system_prompt")?;
    let voice: String = row.try_get("voice")?;
    let rate: f64 = row.try_get("rate")?;
    let language_raw: String = row.try_get("language_mix")?;
    let policy_text: String = row.try_get("policy")?;
    let context_card: String = row.try_get("context_card")?;
    let language_mix = LanguageMix::parse(&language_raw)?;
    let policy_value: Value =
        serde_json::from_str(&policy_text).map_err(|_| ModeError::InvalidPolicy)?;
    let policy = ModePolicy::from_json(&policy_value)?;
    let config = ModeConfig {
        name,
        persona_name,
        system_prompt,
        voice,
        rate,
        language_mix,
        policy,
        context_card,
    };
    config.validate()?;
    Ok(StoredMode {
        config,
        enabled: row.try_get("enabled")?,
        updated_at: row.try_get("updated_at")?,
    })
}

async fn fetch_stored(
    pool: &sqlx::PgPool,
    tenant: uuid::Uuid,
    name: &str,
) -> Result<Option<StoredMode>, ModeError> {
    let row = sqlx::query(
        r#"SELECT name, persona_name, system_prompt, voice, rate, language_mix,
                  policy::text AS policy, context_card, enabled,
                  to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS updated_at
           FROM modes WHERE tenant_id = $1 AND name = $2"#,
    )
    .bind(tenant)
    .bind(name)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(stored_from_row).transpose()
}

fn fail(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn internal(err: impl std::fmt::Display) -> Response {
    tracing::error!(error = %err, "admin api internal error");
    fail(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
}

/// `GET /modes` — every tenant mode config, enabled and disabled.
pub(crate) async fn list(State(state): State<Arc<AppState>>) -> Response {
    let rows = match sqlx::query(LIST_SQL)
        .bind(state.tenant_id())
        .fetch_all(state.pool())
        .await
    {
        Ok(rows) => rows,
        Err(err) => return internal(err),
    };
    let mut modes = Vec::with_capacity(rows.len());
    for row in &rows {
        match stored_from_row(row) {
            Ok(stored) => modes.push(stored.view()),
            Err(err) => return internal(err),
        }
    }
    Json(List { modes }).into_response()
}

/// `PUT /modes/{name}` — partial update; validates the merged config, writes
/// the row and reloads the mode registry (hot-reload write-through).
pub(crate) async fn update(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(body): Json<Update>,
) -> Response {
    match apply_update(&state, &name, body).await {
        Ok(view) => {
            tracing::info!(
                event = "mode_updated",
                mode = %view.name,
                enabled = view.enabled,
                prompt_version = %view.prompt_version,
                "mode updated"
            );
            Json(view).into_response()
        }
        Err(response) => response,
    }
}

async fn apply_update(state: &AppState, name: &str, body: Update) -> Result<View, Response> {
    let tenant = state.tenant_id();
    let stored = match fetch_stored(state.pool(), tenant, name).await {
        Ok(Some(stored)) => stored,
        Ok(None) => return Err(fail(StatusCode::NOT_FOUND, "mode not found")),
        Err(err) => return Err(internal(err)),
    };
    if body.persona_name.is_none()
        && body.system_prompt.is_none()
        && body.voice.is_none()
        && body.rate.is_none()
        && body.language_mix.is_none()
        && body.policy.is_none()
        && body.context_card.is_none()
        && body.enabled.is_none()
    {
        return Err(fail(StatusCode::BAD_REQUEST, "no fields to update"));
    }
    let language_mix = match body.language_mix {
        Some(raw) => Some(
            LanguageMix::parse(raw.trim())
                .map_err(|err| fail(StatusCode::BAD_REQUEST, err.to_string()))?,
        ),
        None => None,
    };
    let policy = match body.policy {
        Some(value) => Some(
            ModePolicy::from_json(&value)
                .map_err(|err| fail(StatusCode::BAD_REQUEST, err.to_string()))?,
        ),
        None => None,
    };
    let config = stored.config;
    let next = ModeConfig {
        name: config.name,
        persona_name: body.persona_name.unwrap_or(config.persona_name),
        system_prompt: body.system_prompt.unwrap_or(config.system_prompt),
        voice: body.voice.unwrap_or(config.voice),
        rate: body.rate.unwrap_or(config.rate),
        language_mix: language_mix.unwrap_or(config.language_mix),
        policy: policy.unwrap_or(config.policy),
        context_card: body.context_card.unwrap_or(config.context_card),
    };
    next.validate()
        .map_err(|err| fail(StatusCode::BAD_REQUEST, err.to_string()))?;
    let enabled = body.enabled.unwrap_or(stored.enabled);
    let policy_json = json!({
        "detail_sharing": next.policy.detail_sharing,
        "transfer": next.policy.transfer,
        "take_message": next.policy.take_message,
        "schedule_callback": next.policy.schedule_callback,
        "caller_memory_depth": next.policy.caller_memory_depth,
    })
    .to_string();
    let row = sqlx::query(UPDATE_SQL)
        .bind(tenant)
        .bind(name)
        .bind(&next.persona_name)
        .bind(&next.system_prompt)
        .bind(&next.voice)
        .bind(next.rate)
        .bind(next.language_mix.as_str())
        .bind(&policy_json)
        .bind(&next.context_card)
        .bind(enabled)
        .fetch_one(state.pool())
        .await
        .map_err(internal)?;
    let updated = stored_from_row(&row).map_err(internal)?;
    let configs = policy::load_configs(state.pool(), TenantId::new(tenant))
        .await
        .map_err(internal)?;
    state.mode_registry().reload(configs).map_err(|err| {
        tracing::error!(error = %err, event = "mode_registry_reload_failed", "mode registry reload failed");
        fail(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    })?;
    Ok(updated.view())
}
