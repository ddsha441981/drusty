//! DB integration tests for seeded task routes, ladder selection and route
//! hot-reload via watch (T-020). Skips when `DATABASE_URL` is unset.

use std::time::Duration;

use ports::Task;
use router::degrade::{BudgetFlags, LadderConfig};
use router::pool::{load_routes, AllowAll, RouteStore};
use sqlx::PgPool;
use uuid::Uuid;

const PERSONAL_TENANT: Uuid = Uuid::from_u128(1);

#[tokio::test]
async fn ladder_db_seed_routes_cover_every_task_with_working_ladders(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let config = LadderConfig::default();
    let tasks = [Task::Brain, Task::Classify, Task::Summary, Task::Embed];

    for task in tasks {
        let entries = load_routes(&pool, PERSONAL_TENANT, task).await?;
        assert!(
            !entries.is_empty(),
            "seed routes missing for task {}",
            task.as_str()
        );
        let selected = config.select(task, &entries, &AllowAll, BudgetFlags::default());
        assert!(
            selected.is_some(),
            "default ladder must select a seeded route for {}",
            task.as_str()
        );
    }

    let brain = load_routes(&pool, PERSONAL_TENANT, Task::Brain).await?;
    let paid = config
        .select(Task::Brain, &brain, &AllowAll, BudgetFlags::default())
        .map(|entry| entry.model.clone());
    assert_eq!(paid.as_deref(), Some("google/gemini-4-neon"));
    let free = config
        .select(
            Task::Brain,
            &brain,
            &AllowAll,
            BudgetFlags { allow_paid: false },
        )
        .map(|entry| entry.model.clone());
    assert_eq!(free.as_deref(), Some("qwen2.5:14b"));

    let embed = load_routes(&pool, PERSONAL_TENANT, Task::Embed).await?;
    let embed_selected = config
        .select(
            Task::Embed,
            &embed,
            &AllowAll,
            BudgetFlags { allow_paid: false },
        )
        .map(|entry| entry.model.clone());
    assert_eq!(embed_selected.as_deref(), Some("nomic-embed-text"));
    Ok(())
}

#[tokio::test]
async fn ladder_db_hot_reload_applies_route_edit_via_watch(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    let provider = Uuid::new_v4();
    let config = LadderConfig::default();

    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind("ladder-test")
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO providers (id, tenant_id, name, base_url, kind, priority, weight, enabled) \
         VALUES ($1, $2, 'ladder-provider', 'http://ladder.test/v1', 'openai-compatible', 10, 1, true)",
    )
    .bind(provider)
    .bind(tenant)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO routes (tenant_id, task, level, provider_id, model, params) \
         VALUES ($1, 'brain', 1, $2, 'model-a', '{\"temperature\": 0.1}'::jsonb)",
    )
    .bind(tenant)
    .bind(provider)
    .execute(&pool)
    .await?;

    let store = RouteStore::load(pool.clone(), tenant, Task::Brain).await?;
    let mut rx = store.subscribe();
    let initial_model = store.current().first().map(|e| e.model.clone());

    let update = sqlx::query(
        "UPDATE routes SET model = 'model-b', params = '{\"temperature\": 0.9}'::jsonb \
         WHERE tenant_id = $1 AND task = 'brain' AND level = 1",
    )
    .bind(tenant)
    .execute(&pool)
    .await?;
    let reloaded = store.reload().await?;
    let changed = tokio::time::timeout(Duration::from_secs(2), rx.changed()).await;
    let notified_model = rx.borrow().first().map(|e| e.model.clone());
    let snapshot = store.current();
    let selected_model = config
        .select(Task::Brain, &snapshot, &AllowAll, BudgetFlags::default())
        .map(|e| e.model.clone());
    let updated = reloaded.first().cloned();

    cleanup(&pool, tenant).await?;

    assert_eq!(initial_model.as_deref(), Some("model-a"));
    assert_eq!(update.rows_affected(), 1);
    assert_eq!(updated.as_ref().map(|e| e.model.as_str()), Some("model-b"));
    let Some(temperature) = updated.and_then(|e| e.temperature) else {
        return Ok(());
    };
    assert!((temperature - 0.9).abs() < 1e-6);
    assert!(matches!(changed, Ok(Ok(()))));
    assert_eq!(notified_model.as_deref(), Some("model-b"));
    assert_eq!(selected_model.as_deref(), Some("model-b"));
    Ok(())
}

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM routes WHERE tenant_id = $1")
        .bind(tenant)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM providers WHERE tenant_id = $1")
        .bind(tenant)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(pool)
        .await?;
    Ok(())
}
