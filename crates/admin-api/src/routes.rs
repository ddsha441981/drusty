//! `/routes` REST handlers (T-062): lists per-task failover routes in
//! effective order and persists drag-drop priority reorders. A reorder writes
//! `routes.level` (1..n in the requested order) and assigns each involved
//! provider a `providers.priority` rank so the router's snapshot comparator
//! (priority asc, weight desc, level asc, id asc) reflects the dragged order;
//! `state.reload_routes()` then pushes the new snapshot to subscribers.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

use crate::providers::{internal, ApiError};
use crate::AppState;

/// One route row joined with provider metadata (no key material).
#[derive(Debug, Clone, Serialize)]
pub struct RouteRow {
    /// Route row id.
    pub id: Uuid,
    /// Task name (`brain`, `classify`, `summary`, `embed`).
    pub task: String,
    /// Route chain tier (`routes.level`).
    pub level: i32,
    /// Provider row id.
    pub provider_id: Uuid,
    /// Provider display name.
    pub provider_name: String,
    /// Model id used for this route.
    pub model: String,
    /// Provider priority (lower is preferred).
    pub priority: i32,
    /// Provider weight (higher wins ties).
    pub weight: i32,
    /// Whether the provider is enabled.
    pub provider_enabled: bool,
}

/// Response body for `GET /routes` and `PUT /routes/{task}/order`.
#[derive(Debug, Serialize)]
pub struct RouteList {
    /// Routes of every task in effective failover order.
    pub routes: Vec<RouteRow>,
}

/// Request body for `PUT /routes/{task}/order`.
#[derive(Deserialize)]
pub struct Reorder {
    /// Every route id of the task, in the desired failover order.
    pub route_ids: Vec<Uuid>,
}

fn bad_request(message: &'static str) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, message)
}

async fn load_rows(state: &AppState) -> Result<Vec<RouteRow>, ApiError> {
    let rows = sqlx::query(
        "SELECT r.id, r.task, r.level, r.provider_id, p.name AS provider_name, r.model, \
                p.priority, p.weight, p.enabled AS provider_enabled \
         FROM routes r \
         JOIN providers p ON p.id = r.provider_id AND p.tenant_id = r.tenant_id \
         WHERE r.tenant_id = $1 \
         ORDER BY r.task ASC, p.priority ASC, p.weight DESC, r.level ASC, \
                  r.provider_id ASC, r.id ASC",
    )
    .bind(state.tenant_id())
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;
    rows.iter().map(row_to_route).collect()
}

fn row_to_route(row: &sqlx::postgres::PgRow) -> Result<RouteRow, ApiError> {
    Ok(RouteRow {
        id: row.try_get("id").map_err(internal)?,
        task: row.try_get("task").map_err(internal)?,
        level: row.try_get("level").map_err(internal)?,
        provider_id: row.try_get("provider_id").map_err(internal)?,
        provider_name: row.try_get("provider_name").map_err(internal)?,
        model: row.try_get("model").map_err(internal)?,
        priority: row.try_get("priority").map_err(internal)?,
        weight: row.try_get("weight").map_err(internal)?,
        provider_enabled: row.try_get("provider_enabled").map_err(internal)?,
    })
}

/// `GET /routes` — every task's routes in effective failover order.
pub(crate) async fn list(State(state): State<Arc<AppState>>) -> Result<Json<RouteList>, ApiError> {
    Ok(Json(RouteList {
        routes: load_rows(&state).await?,
    }))
}

/// `PUT /routes/{task}/order` — persists a drag-drop failover order and
/// reloads the router snapshots so the change applies without a restart.
pub(crate) async fn reorder(
    State(state): State<Arc<AppState>>,
    Path(task_name): Path<String>,
    Json(body): Json<Reorder>,
) -> Result<Json<RouteList>, ApiError> {
    let task = ports::Task::from_name(&task_name).ok_or_else(|| bad_request("unknown task"))?;
    if body.route_ids.is_empty() {
        return Err(bad_request("route_ids is required"));
    }
    let unique: HashSet<Uuid> = body.route_ids.iter().copied().collect();
    if unique.len() != body.route_ids.len() {
        return Err(bad_request("route_ids contains duplicates"));
    }
    let tenant = state.tenant_id();
    let existing: HashMap<Uuid, Uuid> =
        sqlx::query("SELECT id, provider_id FROM routes WHERE tenant_id = $1 AND task = $2")
            .bind(tenant)
            .bind(task.as_str())
            .fetch_all(&state.pool)
            .await
            .map_err(internal)?
            .iter()
            .map(|row| -> Result<(Uuid, Uuid), ApiError> {
                Ok((
                    row.try_get("id").map_err(internal)?,
                    row.try_get("provider_id").map_err(internal)?,
                ))
            })
            .collect::<Result<HashMap<_, _>, _>>()?;
    if existing.len() != body.route_ids.len()
        || body.route_ids.iter().any(|id| !existing.contains_key(id))
    {
        return Err(bad_request("route_ids must match the task's routes"));
    }

    let mut tx = state.pool.begin().await.map_err(internal)?;
    // Park levels out of the 1..n range first to avoid transient unique
    // (tenant_id, task, level) collisions while rewriting.
    sqlx::query("UPDATE routes SET level = level + 100000 WHERE tenant_id = $1 AND task = $2")
        .bind(tenant)
        .bind(task.as_str())
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    let mut provider_rank: Vec<Uuid> = Vec::new();
    for (index, route_id) in body.route_ids.iter().enumerate() {
        let level = i32::try_from(index + 1).map_err(internal)?;
        sqlx::query("UPDATE routes SET level = $1 WHERE id = $2 AND tenant_id = $3 AND task = $4")
            .bind(level)
            .bind(route_id)
            .bind(tenant)
            .bind(task.as_str())
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
        if let Some(provider_id) = existing.get(route_id) {
            if !provider_rank.contains(provider_id) {
                provider_rank.push(*provider_id);
            }
        }
    }
    for (index, provider_id) in provider_rank.iter().enumerate() {
        let priority = i32::try_from(index + 1).map_err(internal)?;
        sqlx::query("UPDATE providers SET priority = $1 WHERE id = $2 AND tenant_id = $3")
            .bind(priority)
            .bind(provider_id)
            .bind(tenant)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;
    state.reload_routes().await.map_err(internal)?;
    tracing::info!(
        task = task.as_str(),
        routes = body.route_ids.len(),
        event = "routes_reordered",
        "route priority updated"
    );
    Ok(Json(RouteList {
        routes: load_rows(&state).await?,
    }))
}
