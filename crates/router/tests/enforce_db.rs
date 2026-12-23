//! DB integration test for budget enforcement + auto-degrade (T-077):
//! simulated spend exhaustion drives the T-065 config through alert →
//! ladder degrade → persistent-breach message-only, the degradation ladder
//! skips the paid tier under the enforced flags, and a fake clock rolling
//! past UTC midnight recovers the normal state. Skips without
//! `DATABASE_URL`.

use std::collections::BTreeMap;
use std::time::{Duration, UNIX_EPOCH};

use ports::pii_vault::TenantId;
use ports::Task;
use router::budget::{self, BreachAction, Caps, Config};
use router::degrade::{BudgetFlags, LadderConfig};
use router::enforce::{AlertKind, Level, Tracker, Window};
use router::pool::{load_routes, AllowAll, HealthFilter, RouteEntry};
use sqlx::PgPool;
use uuid::Uuid;

/// 2026-12-24T12:00:00Z — fixed fake clock inside one UTC day/month.
const NOON_DEC_24: u64 = 1_798_113_600;
const ONE_DAY_SECS: u64 = 86_400;

struct RejectProvider(Uuid);

impl HealthFilter for RejectProvider {
    fn allows(&self, provider_id: Uuid) -> bool {
        provider_id != self.0
    }
}

async fn seed_usage(
    pool: &PgPool,
    tenant: Uuid,
    task: &str,
    cost_usd: f64,
    ts_epoch: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO usage_log (tenant_id, ts, task, model, in_tok, out_tok, cost_est, latency_ms) \
         VALUES ($1, to_timestamp($2::double precision), $3, 'google/gemini-4-neon', 100, 50, $4::numeric, 10)",
    )
    .bind(tenant)
    .bind(ts_epoch)
    .bind(task)
    .bind(format!("{cost_usd:.6}"))
    .execute(pool)
    .await?;
    Ok(())
}

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    for statement in [
        "DELETE FROM usage_log WHERE tenant_id = $1",
        "DELETE FROM budget_config WHERE tenant_id = $1",
        "DELETE FROM routes WHERE tenant_id = $1",
        "DELETE FROM providers WHERE tenant_id = $1",
        "DELETE FROM tenants WHERE id = $1",
    ] {
        sqlx::query(statement).bind(tenant).execute(pool).await?;
    }
    Ok(())
}

#[tokio::test]
async fn enforce_db_exhaustion_degrades_ladder_escalates_and_recovers_next_day(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    let paid_provider = Uuid::new_v4();
    let free_provider = Uuid::new_v4();
    let tenant_id = TenantId::new(tenant);

    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind("enforce-test")
        .execute(&pool)
        .await?;
    for (provider, name, model) in [
        (paid_provider, "enforce-paid", "google/gemini-4-neon"),
        (free_provider, "enforce-free", "qwen2.5:14b"),
    ] {
        sqlx::query(
            "INSERT INTO providers (id, tenant_id, name, base_url, kind, priority, weight, enabled) \
             VALUES ($1, $2, $3, 'http://enforce.test/v1', 'openai-compatible', 10, 1, true)",
        )
        .bind(provider)
        .bind(tenant)
        .bind(name)
        .execute(&pool)
        .await?;
        let level = if provider == paid_provider { 1 } else { 2 };
        sqlx::query(
            "INSERT INTO routes (tenant_id, task, level, provider_id, model, params) \
             VALUES ($1, 'brain', $2, $3, $4, '{}'::jsonb)",
        )
        .bind(tenant)
        .bind(level)
        .bind(provider)
        .bind(model)
        .execute(&pool)
        .await?;
    }

    // T-065 config: brain daily cap $1.00, alert at 80%, degrade ladder.
    let mut task_caps = BTreeMap::new();
    task_caps.insert(
        "brain".to_owned(),
        Caps {
            daily_usd: Some(1.0),
            monthly_usd: None,
        },
    );
    let config = Config {
        alert_threshold: 0.8,
        breach_action: BreachAction::DegradeLadder,
        tenant_caps: Caps::default(),
        task_caps,
    };
    budget::save(&pool, tenant_id, &config).await?;
    let store = budget::Store::from_db(&pool, tenant_id).await?;
    let loaded = store.current();

    let tracker = Tracker::new(pool.clone());
    let now = UNIX_EPOCH + Duration::from_secs(NOON_DEC_24);
    let earlier = i64::try_from(NOON_DEC_24)? - 3_600;

    // 85% of the cap → alert at the threshold, still allowed to pay.
    seed_usage(&pool, tenant, "brain", 0.85, earlier).await?;
    let alerted = tracker.check(tenant_id, &loaded, now).await?;
    assert_eq!(alerted.level, Level::Alert);
    assert_eq!(alerted.alerts.len(), 1);
    assert_eq!(alerted.alerts[0].kind, AlertKind::Threshold);
    assert_eq!(alerted.alerts[0].scope, "brain");
    assert_eq!(alerted.alerts[0].window, Window::Day);
    assert_eq!(alerted.alerts[0].period, "2026-12-24");
    assert!(alerted.budget_flags("brain").allow_paid);

    // Push spend to 115% → breach, ladder degrade flips allow_paid off.
    seed_usage(&pool, tenant, "brain", 0.30, earlier).await?;
    let degraded = tracker.check(tenant_id, &loaded, now).await?;
    assert_eq!(degraded.level, Level::Degraded);
    assert_eq!(degraded.alerts.len(), 1);
    assert_eq!(degraded.alerts[0].kind, AlertKind::Breach);
    let flags = degraded.budget_flags("brain");
    assert!(!flags.allow_paid);

    // Chaos: the ladder skips the paid tier and selects the free tier; when
    // the free tier is unhealthy it refuses to fall back to paid.
    let entries: Vec<RouteEntry> = load_routes(&pool, tenant, Task::Brain).await?;
    let ladder = LadderConfig::default();
    let paid_pick = ladder
        .select(Task::Brain, &entries, &AllowAll, BudgetFlags::default())
        .map(|entry| entry.model.clone());
    assert_eq!(paid_pick.as_deref(), Some("google/gemini-4-neon"));
    let degraded_pick = ladder
        .select(Task::Brain, &entries, &AllowAll, flags)
        .map(|entry| entry.model.clone());
    assert_eq!(degraded_pick.as_deref(), Some("qwen2.5:14b"));
    let free_unhealthy = RejectProvider(free_provider);
    assert!(ladder
        .select(Task::Brain, &entries, &free_unhealthy, flags)
        .is_none());

    // Persistent breach (still over cap on the next assessment) escalates
    // the brain task to message-only mode.
    let escalated = tracker.check(tenant_id, &loaded, now).await?;
    assert_eq!(escalated.level, Level::MessageOnly);
    let brain = escalated.flags_for("brain");
    assert!(brain.message_only);
    assert!(!brain.allow_paid);
    assert!(escalated.alerts.is_empty());
    assert_eq!(tracker.current().level, Level::MessageOnly);

    // Fake clock rolls past UTC midnight: yesterday's row no longer counts,
    // the daily cap clears and enforcement returns to normal.
    let next_day = now + Duration::from_secs(ONE_DAY_SECS);
    let recovered = tracker.check(tenant_id, &loaded, next_day).await?;
    assert_eq!(recovered.level, Level::Normal);
    assert!(recovered.tenant.allow_paid);
    assert!(!recovered.tenant.message_only);
    assert!(recovered.alerts.is_empty());
    let recovered_brain = recovered.flags_for("brain");
    assert!(recovered_brain.allow_paid);
    assert!(!recovered_brain.message_only);
    assert_eq!(tracker.current().level, Level::Normal);

    // Timeline: threshold alert + breach alert logged for the tenant.
    let events = tracker.events(tenant_id);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind, AlertKind::Threshold);
    assert_eq!(events[1].kind, AlertKind::Breach);

    cleanup(&pool, tenant).await?;
    Ok(())
}
