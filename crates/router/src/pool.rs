//! Provider pool: tenant-scoped route candidates per task, ordered for
//! failover (T-018).
//!
//! Candidates come from the `routes` table joined with `providers`. Disabled
//! providers are excluded, and the remaining entries are sorted by:
//! 1. `priority` ascending (lower number = preferred),
//! 2. `weight` descending (heavier providers first on equal priority),
//! 3. `level` ascending (route chain tier),
//! 4. `provider_id` ascending (deterministic tie-break).

use std::sync::Arc;

use ports::Task;
use sqlx::{PgPool, Row};
use tokio::sync::watch;
use uuid::Uuid;

/// Typed pool errors.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Database failure while loading candidates.
    #[error("provider pool database error")]
    Db(#[from] sqlx::Error),
}

/// One route entry joined with its provider metadata (no key material).
#[derive(Debug, Clone, PartialEq)]
pub struct RouteEntry {
    /// Provider row id.
    pub provider_id: Uuid,
    /// Provider display name.
    pub provider_name: String,
    /// Provider OpenAI-compatible base URL.
    pub base_url: String,
    /// Model id from the route row.
    pub model: String,
    /// Optional sampling temperature from the route params.
    pub temperature: Option<f32>,
    /// Route chain tier (`routes.level`).
    pub level: i32,
    /// Provider preference (`providers.priority`, lower is preferred).
    pub priority: i32,
    /// Provider weight (`providers.weight`, higher is preferred on ties).
    pub weight: i32,
}

/// Sorts route entries into failover order (priority, weight, level, id).
pub fn order_entries(entries: &mut [RouteEntry]) {
    entries.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| b.weight.cmp(&a.weight))
            .then_with(|| a.level.cmp(&b.level))
            .then_with(|| a.provider_id.cmp(&b.provider_id))
    });
}

/// Health gate consulted during candidate selection; T-019 plugs the circuit
/// breaker in here.
pub trait HealthFilter: Send + Sync {
    /// Returns `true` when the provider may be tried.
    fn allows(&self, provider_id: Uuid) -> bool;
}

/// Default [`HealthFilter`] that treats every provider as healthy.
#[derive(Debug, Clone, Copy, Default)]
pub struct AllowAll;

impl HealthFilter for AllowAll {
    fn allows(&self, _provider_id: Uuid) -> bool {
        true
    }
}

/// Selects healthy candidates, preserving the pool's failover order.
pub fn select<'a>(entries: &'a [RouteEntry], health: &dyn HealthFilter) -> Vec<&'a RouteEntry> {
    entries
        .iter()
        .filter(|entry| health.allows(entry.provider_id))
        .collect()
}

/// Loads tenant-scoped route candidates for `task` in failover order.
pub async fn load_routes(
    pool: &PgPool,
    tenant_id: Uuid,
    task: Task,
) -> Result<Vec<RouteEntry>, Error> {
    let rows = sqlx::query(
        "SELECT r.provider_id, p.name, p.base_url, r.model, r.level, p.priority, p.weight, \
                (r.params ->> 'temperature') AS temperature_text \
         FROM routes r \
         JOIN providers p ON p.id = r.provider_id AND p.tenant_id = r.tenant_id \
         WHERE r.tenant_id = $1 AND r.task = $2 AND p.enabled = true",
    )
    .bind(tenant_id)
    .bind(task.as_str())
    .fetch_all(pool)
    .await?;

    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        let temperature_text: Option<String> = row.try_get("temperature_text")?;
        entries.push(RouteEntry {
            provider_id: row.try_get("provider_id")?,
            provider_name: row.try_get("name")?,
            base_url: row.try_get("base_url")?,
            model: row.try_get("model")?,
            temperature: temperature_text.and_then(|raw| raw.parse::<f32>().ok()),
            level: row.try_get("level")?,
            priority: row.try_get("priority")?,
            weight: row.try_get("weight")?,
        });
    }
    order_entries(&mut entries);
    Ok(entries)
}

/// Hot-reloadable route snapshot for one tenant + task (T-020).
///
/// `current()` hands out an `Arc` snapshot; `reload()` re-reads the `routes`
/// table and notifies `subscribe()` receivers, so route edits apply without
/// a restart (T-022 mutations call `reload`).
pub struct RouteStore {
    pool: PgPool,
    tenant_id: Uuid,
    task: Task,
    sender: watch::Sender<Arc<Vec<RouteEntry>>>,
}

impl RouteStore {
    /// Loads the initial route snapshot and opens a watch channel.
    pub async fn load(pool: PgPool, tenant_id: Uuid, task: Task) -> Result<Self, Error> {
        let entries = load_routes(&pool, tenant_id, task).await?;
        let (sender, _receiver) = watch::channel(Arc::new(entries));
        Ok(Self {
            pool,
            tenant_id,
            task,
            sender,
        })
    }

    /// Current ordered route snapshot.
    pub fn current(&self) -> Arc<Vec<RouteEntry>> {
        self.sender.borrow().clone()
    }

    /// Re-reads routes from the DB, notifies subscribers, returns the new
    /// snapshot.
    pub async fn reload(&self) -> Result<Arc<Vec<RouteEntry>>, Error> {
        let entries = Arc::new(load_routes(&self.pool, self.tenant_id, self.task).await?);
        let _ = self.sender.send_replace(entries.clone());
        Ok(entries)
    }

    /// Subscribes to route snapshot changes.
    pub fn subscribe(&self) -> watch::Receiver<Arc<Vec<RouteEntry>>> {
        self.sender.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn entry(provider_id: u128, priority: i32, weight: i32, level: i32) -> RouteEntry {
        RouteEntry {
            provider_id: Uuid::from_u128(provider_id),
            provider_name: format!("provider-{provider_id}"),
            base_url: "http://provider.test/v1".to_owned(),
            model: "test-model".to_owned(),
            temperature: None,
            level,
            priority,
            weight,
        }
    }

    #[test]
    fn order_entries_respects_priority_weight_level_and_id() {
        let mut entries = vec![
            entry(1, 20, 1, 1),
            entry(2, 10, 1, 2),
            entry(3, 10, 5, 3),
            entry(4, 10, 5, 1),
            entry(6, 10, 5, 1),
        ];
        order_entries(&mut entries);
        let ids: Vec<u128> = entries.iter().map(|e| e.provider_id.as_u128()).collect();
        assert_eq!(ids, vec![4, 6, 3, 2, 1]);
    }

    struct RejectFirst(AtomicBool);

    impl HealthFilter for RejectFirst {
        fn allows(&self, provider_id: Uuid) -> bool {
            if !self.0.load(Ordering::SeqCst) {
                self.0.store(true, Ordering::SeqCst);
                return false;
            }
            provider_id != Uuid::from_u128(1)
        }
    }

    #[test]
    fn select_filters_unhealthy_providers_and_keeps_order() {
        let mut entries = vec![entry(1, 10, 1, 1), entry(2, 20, 1, 2), entry(3, 30, 1, 3)];
        order_entries(&mut entries);
        let health = RejectFirst(AtomicBool::new(false));
        let selected = select(&entries, &health);
        let ids: Vec<u128> = selected.iter().map(|e| e.provider_id.as_u128()).collect();
        assert_eq!(ids, vec![2, 3]);
        let all = select(&entries, &AllowAll);
        assert_eq!(all.len(), 3);
    }
}
