//! `/budgets` REST handlers (T-065): read tenant spend caps, alert threshold
//! and auto-degrade rule alongside current spend, and replace the config.
//! Writes persist to `budget_config` and reload the shared
//! [`router::budget::BudgetStore`] so T-077 enforcement picks up rule changes
//! without a restart.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use ports::pii_vault::TenantId;
use router::budget::{
    self, BreachAction, Caps, Config as BudgetConfig, Error as BudgetError, CAP_TASKS,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::AppState;

const SPEND_SQL: &str = "SELECT u.task AS task, \
    COALESCE(SUM(u.cost_est) FILTER (WHERE u.ts >= date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'), 0)::float8 AS daily_spent, \
    COALESCE(SUM(u.cost_est) FILTER (WHERE u.ts >= date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'), 0)::float8 AS monthly_spent \
    FROM usage_log u WHERE u.tenant_id = $1 GROUP BY u.task ORDER BY u.task";

/// Daily/monthly USD cap pair (`null` = uncapped).
#[derive(Debug, Clone, Copy, Serialize)]
pub struct CapsView {
    /// Daily cap in USD, or `null`.
    pub daily_usd: Option<f64>,
    /// Monthly cap in USD, or `null`.
    pub monthly_usd: Option<f64>,
}

impl From<Caps> for CapsView {
    fn from(caps: Caps) -> Self {
        Self {
            daily_usd: caps.daily_usd,
            monthly_usd: caps.monthly_usd,
        }
    }
}

/// Budget configuration as returned by the API.
#[derive(Debug, Clone, Serialize)]
pub struct ConfigView {
    /// Alert threshold fraction (0–1 exclusive).
    pub alert_threshold: f64,
    /// Auto-degrade rule (`degrade_ladder` / `message_only` / `alert_only`).
    pub breach_action: String,
    /// Tenant-wide caps.
    pub tenant_caps: CapsView,
    /// Per-task caps keyed by task slug.
    pub task_caps: BTreeMap<String, CapsView>,
}

impl ConfigView {
    fn from_config(config: &BudgetConfig) -> Self {
        let task_caps = config
            .task_caps
            .iter()
            .map(|(task, caps)| (task.clone(), CapsView::from(*caps)))
            .collect();
        Self {
            alert_threshold: config.alert_threshold,
            breach_action: config.breach_action.as_str().to_owned(),
            tenant_caps: CapsView::from(config.tenant_caps),
            task_caps,
        }
    }
}

/// Spend for one task in the current UTC day and month.
#[derive(Debug, Clone, Serialize)]
pub struct TaskSpend {
    /// Metered task slug.
    pub task: String,
    /// Spend since UTC midnight.
    pub daily_spent_usd: f64,
    /// Spend since the first of the UTC month.
    pub monthly_spent_usd: f64,
}

/// Total + per-task spend snapshot for the current UTC day and month.
#[derive(Debug, Clone, Serialize)]
pub struct SpendView {
    /// Current UTC day (`YYYY-MM-DD`).
    pub day: String,
    /// Current UTC month (`YYYY-MM`).
    pub month: String,
    /// Total spend since UTC midnight.
    pub daily_spent_usd: f64,
    /// Total spend since the first of the UTC month.
    pub monthly_spent_usd: f64,
    /// Per-task breakdown ordered by task.
    pub tasks: Vec<TaskSpend>,
}

/// Response body for `GET /budgets` and `PUT /budgets`.
#[derive(Debug, Clone, Serialize)]
pub struct BudgetView {
    /// Current hot-reloaded config snapshot.
    pub config: ConfigView,
    /// Current spend for the UTC day/month.
    pub spend: SpendView,
    /// Task slugs that accept per-task caps.
    pub tasks: Vec<&'static str>,
}

/// Request cap pair for `PUT /budgets`.
#[derive(Debug, Default, Deserialize)]
pub struct CapsInput {
    /// Daily cap in USD; omit or `null` for uncapped.
    #[serde(default)]
    pub daily_usd: Option<f64>,
    /// Monthly cap in USD; omit or `null` for uncapped.
    #[serde(default)]
    pub monthly_usd: Option<f64>,
}

impl CapsInput {
    fn into_caps(self) -> Caps {
        Caps {
            daily_usd: self.daily_usd,
            monthly_usd: self.monthly_usd,
        }
    }
}

/// Request body for `PUT /budgets` — full replacement of the config.
#[derive(Debug, Deserialize)]
pub struct Update {
    /// Alert threshold fraction (`0 < t < 1`).
    pub alert_threshold: f64,
    /// Auto-degrade rule name.
    pub breach_action: String,
    /// Tenant-wide caps.
    #[serde(default)]
    pub tenant_caps: CapsInput,
    /// Per-task caps keyed by task slug.
    #[serde(default)]
    pub task_caps: BTreeMap<String, CapsInput>,
}

fn fail(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn internal(err: impl std::fmt::Display) -> Response {
    tracing::error!(error = %err, "admin api internal error");
    fail(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
}

async fn spend_view(pool: &PgPool, tenant: Uuid) -> Result<SpendView, sqlx::Error> {
    let labels = sqlx::query(
        "SELECT to_char(date_trunc('day', now() AT TIME ZONE 'UTC'), 'YYYY-MM-DD') AS day, \
                to_char(date_trunc('month', now() AT TIME ZONE 'UTC'), 'YYYY-MM') AS month",
    )
    .fetch_one(pool)
    .await?;
    let day: String = labels.try_get("day")?;
    let month: String = labels.try_get("month")?;
    let rows = sqlx::query(SPEND_SQL).bind(tenant).fetch_all(pool).await?;
    let mut tasks = Vec::with_capacity(rows.len());
    let mut daily_total = 0.0_f64;
    let mut monthly_total = 0.0_f64;
    for row in rows {
        let task: String = row.try_get("task")?;
        let daily: f64 = row.try_get("daily_spent")?;
        let monthly: f64 = row.try_get("monthly_spent")?;
        daily_total += daily;
        monthly_total += monthly;
        tasks.push(TaskSpend {
            task,
            daily_spent_usd: daily,
            monthly_spent_usd: monthly,
        });
    }
    Ok(SpendView {
        day,
        month,
        daily_spent_usd: daily_total,
        monthly_spent_usd: monthly_total,
        tasks,
    })
}

async fn respond(state: &AppState) -> Response {
    let config = state.current_budget();
    let spend = match spend_view(state.pool(), state.tenant_id()).await {
        Ok(spend) => spend,
        Err(err) => return internal(err),
    };
    Json(BudgetView {
        config: ConfigView::from_config(&config),
        spend,
        tasks: CAP_TASKS.to_vec(),
    })
    .into_response()
}

/// `GET /budgets` — current hot config + spend snapshot.
pub(crate) async fn get(State(state): State<Arc<AppState>>) -> Response {
    respond(&state).await
}

/// `PUT /budgets` — validate, persist and hot-reload the full budget config.
pub(crate) async fn update(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<Update>, JsonRejection>,
) -> Response {
    let Ok(Json(update)) = payload else {
        return fail(StatusCode::BAD_REQUEST, "invalid request body");
    };
    let Some(breach_action) = BreachAction::parse(&update.breach_action) else {
        return fail(
            StatusCode::BAD_REQUEST,
            BudgetError::InvalidAction.to_string(),
        );
    };
    let task_caps = update
        .task_caps
        .into_iter()
        .map(|(task, input)| (task, input.into_caps()))
        .collect();
    let config = BudgetConfig {
        alert_threshold: update.alert_threshold,
        breach_action,
        tenant_caps: update.tenant_caps.into_caps(),
        task_caps,
    };
    if let Err(err) = config.validate() {
        return fail(StatusCode::BAD_REQUEST, err.to_string());
    }
    let tenant = TenantId::new(state.tenant_id());
    if let Err(err) = budget::save(state.pool(), tenant, &config).await {
        return internal(err);
    }
    if let Err(err) = state.budget_store().reload(config) {
        return internal(err);
    }
    tracing::info!(event = "budget_config_updated", "budget config updated");
    respond(&state).await
}
