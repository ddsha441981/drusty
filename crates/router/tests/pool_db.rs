//! DB integration test for tenant-scoped route candidate loading (T-018).
//! Skips when `DATABASE_URL` is unset (local `just check` runs without DB).

use ports::Task;
use router::pool::load_routes;
use sqlx::PgPool;
use uuid::Uuid;

async fn insert_provider(
    pool: &PgPool,
    id: Uuid,
    tenant_id: Uuid,
    name: &str,
    priority: i32,
    weight: i32,
    enabled: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO providers (id, tenant_id, name, base_url, kind, priority, weight, enabled) \
         VALUES ($1, $2, $3, $4, 'openai-compatible', $5, $6, $7)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(name)
    .bind(format!("http://{name}.test/v1"))
    .bind(priority)
    .bind(weight)
    .bind(enabled)
    .execute(pool)
    .await?;
    Ok(())
}

async fn insert_route(
    pool: &PgPool,
    tenant_id: Uuid,
    task: &str,
    level: i32,
    provider_id: Uuid,
    model: &str,
    params: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO routes (tenant_id, task, level, provider_id, model, params) \
         VALUES ($1, $2, $3, $4, $5, $6::jsonb)",
    )
    .bind(tenant_id)
    .bind(task)
    .bind(level)
    .bind(provider_id)
    .bind(model)
    .bind(params)
    .execute(pool)
    .await?;
    Ok(())
}

#[tokio::test]
async fn pool_db_loads_tenant_scoped_task_routes_in_failover_order(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    let other_tenant = Uuid::new_v4();

    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind("pool-test")
        .execute(&pool)
        .await?;

    let primary = Uuid::new_v4();
    let backup = Uuid::new_v4();
    let disabled = Uuid::new_v4();
    insert_provider(&pool, primary, tenant, "pool-primary", 20, 5, true).await?;
    insert_provider(&pool, backup, tenant, "pool-backup", 10, 1, true).await?;
    insert_provider(&pool, disabled, tenant, "pool-disabled", 1, 1, false).await?;

    insert_route(
        &pool,
        tenant,
        "brain",
        1,
        primary,
        "primary-model",
        r#"{"temperature":0.3}"#,
    )
    .await?;
    insert_route(&pool, tenant, "brain", 2, backup, "backup-model", "{}").await?;
    insert_route(&pool, tenant, "brain", 3, disabled, "disabled-model", "{}").await?;
    insert_route(&pool, tenant, "summary", 1, backup, "summary-model", "{}").await?;

    let brain = load_routes(&pool, tenant, Task::Brain).await;
    let summary = load_routes(&pool, tenant, Task::Summary).await;
    let other = load_routes(&pool, other_tenant, Task::Brain).await;

    sqlx::query("DELETE FROM routes WHERE tenant_id = $1")
        .bind(tenant)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM providers WHERE tenant_id = $1")
        .bind(tenant)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(&pool)
        .await?;

    let brain = brain?;
    assert_eq!(brain.len(), 2, "disabled provider must be excluded");
    assert_eq!(brain[0].provider_id, backup);
    assert_eq!(brain[0].provider_name, "pool-backup");
    assert_eq!(brain[0].base_url, "http://pool-backup.test/v1");
    assert_eq!(brain[0].model, "backup-model");
    assert_eq!(brain[0].temperature, None);
    assert_eq!(brain[1].provider_id, primary);
    assert_eq!(brain[1].model, "primary-model");
    assert_eq!(brain[1].priority, 20);
    assert_eq!(brain[1].weight, 5);
    assert_eq!(brain[1].level, 1);
    assert!(
        brain[1].temperature.is_some(),
        "primary temperature missing"
    );
    if let Some(temperature) = brain[1].temperature {
        assert!((temperature - 0.3).abs() < 1e-6);
    }

    let summary = summary?;
    assert_eq!(summary.len(), 1);
    assert_eq!(summary[0].model, "summary-model");
    assert_eq!(summary[0].provider_id, backup);

    let other = other?;
    assert!(other.is_empty(), "other tenant must see no candidates");
    Ok(())
}
