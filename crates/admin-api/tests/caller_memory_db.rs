//! Two-call fixture for caller memory (T-046): call 1's stored summary lands
//! in `caller_history`; call 2 loads the mode config (depth from
//! `policy.caller_memory_depth`, default 2), reads the alias's recent
//! summaries and renders the mode prompt with the caller-history block so
//! the brain can reference the first call. Depth 0 renders the plain prompt.
//! Skips without `DATABASE_URL`.

use admin_api::Config;
use memory::{
    persist_session_end, recent_caller_history, save_summary, CallEnd, CallSummary,
    TranscriptEntry, TranscriptRole as MemoryRole,
};
use pii_guard::{MemoryVault, PiiVault};
use policy::{
    load_configs, render_mode_prompt, render_mode_prompt_with_history, AvailabilityConfig,
};
use ports::pii_vault::TenantId;
use sqlx::PgPool;
use uuid::Uuid;

const PROMPT: &str = "You are drusty, the owner's AI call secretary.";
const CONTEXT_CARD: &str = "Owner availability: {{availability}}.";

async fn seed_tenant(pool: &PgPool, name: &str) -> Result<Uuid, sqlx::Error> {
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind(name)
        .execute(pool)
        .await?;
    Ok(tenant)
}

async fn insert_mode(pool: &PgPool, tenant: Uuid, depth: Option<u8>) -> Result<(), sqlx::Error> {
    let policy_json = match depth {
        Some(depth) => format!(
            "{{\"detail_sharing\":\"availability_only\",\"transfer\":\"owner_approval\",\
             \"take_message\":true,\"schedule_callback\":true,\"caller_memory_depth\":{depth}}}"
        ),
        None => "{\"detail_sharing\":\"availability_only\",\"transfer\":\"owner_approval\",\
                 \"take_message\":true,\"schedule_callback\":true}"
            .to_owned(),
    };
    sqlx::query(
        "INSERT INTO modes (tenant_id, name, system_prompt, voice, rate, language_mix, policy, \
         context_card) VALUES ($1, 'normal', $2, 'hinglish-neutral', 1.0, 'hinglish', \
         $3::jsonb, $4)",
    )
    .bind(tenant)
    .bind(PROMPT)
    .bind(&policy_json)
    .bind(CONTEXT_CARD)
    .execute(pool)
    .await?;
    Ok(())
}

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    for table in ["caller_history", "transcripts", "calls", "modes"] {
        let sql = format!("DELETE FROM {table} WHERE tenant_id = $1");
        sqlx::query(&sql).bind(tenant).execute(pool).await?;
    }
    sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
async fn second_call_prompt_references_first_call_summary() -> Result<(), Box<dyn std::error::Error>>
{
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = seed_tenant(&pool, "caller-memory-fixture").await?;
    insert_mode(&pool, tenant, None).await?;
    let tenant_id = TenantId::new(tenant);
    let vault = MemoryVault::new();
    let _ = vault.tokenize(tenant_id, "9876543210", None).await?;

    // Config sanity: Config::new is the admin-api entry point; nothing here
    // depends on its fields, but keep the same tenant wiring as other tests.
    let _config = Config::new("fixture-admin-pass", tenant);

    // Call 1: parcel delivery conversation; summary stored → caller_history.
    let started = "2026-12-20T10:00:00Z".parse()?;
    let ended = "2026-12-20T10:03:00Z".parse()?;
    let first = persist_session_end(
        &pool,
        &vault,
        tenant_id,
        &CallEnd {
            call_sid: format!("CA-T046-A-{}", Uuid::new_v4()),
            alias: "CALLER-1".to_owned(),
            mode: "normal".to_owned(),
            flow: "direct".to_owned(),
            started_at: started,
            ended_at: Some(ended),
            consent_note: "AI recording disclosed in greeting".to_owned(),
            urgency_max: 1,
            transcripts: vec![
                TranscriptEntry {
                    role: MemoryRole::Caller,
                    text: "Parcel delivery ke baare me baat hui thi, kab aayega?".to_owned(),
                },
                TranscriptEntry {
                    role: MemoryRole::Assistant,
                    text: "Ji, courier kal pickup ke liye aayega.".to_owned(),
                },
            ],
        },
    )
    .await?;
    let summary = CallSummary {
        summary: "Caller asked about parcel delivery; pickup confirmed for tomorrow evening."
            .to_owned(),
        action_items: vec!["Keep parcel ready for pickup".to_owned()],
    };
    assert!(save_summary(&pool, tenant_id, first.id, &summary).await?);

    // Call 2: load the mode config (default depth 2 from the policy JSON),
    // fetch the alias's recent summaries and render the prompt.
    let configs = load_configs(&pool, tenant_id).await?;
    let Some(mode) = configs.into_iter().find(|cfg| cfg.name == "normal") else {
        return Err("seeded normal mode not loaded".into());
    };
    assert_eq!(mode.policy.caller_memory_depth, 2);
    let depth = usize::from(mode.policy.caller_memory_depth);
    let history = recent_caller_history(&pool, tenant_id, "CALLER-1", depth).await?;
    assert_eq!(history, vec![summary.summary.clone()]);
    let prompt = render_mode_prompt_with_history(&mode, &AvailabilityConfig::Busy, &history)?;
    assert!(prompt.contains("Recent caller history"));
    assert!(prompt.contains(&summary.summary));
    assert!(prompt.contains("pickup confirmed for tomorrow evening"));
    // Still carries the mode prompt + availability hard rule around it.
    assert!(prompt.contains(PROMPT));
    assert!(prompt.contains("busy right now"));
    assert!(!prompt.contains("{{availability}}"));

    // Depth 0 disables caller memory cleanly: no history fetched/injected.
    let mut silent = mode.clone();
    silent.policy.caller_memory_depth = 0;
    let silent_depth = usize::from(silent.policy.caller_memory_depth);
    let silent_history = recent_caller_history(&pool, tenant_id, "CALLER-1", silent_depth).await?;
    assert!(silent_history.is_empty());
    let silent_prompt =
        render_mode_prompt_with_history(&silent, &AvailabilityConfig::Busy, &silent_history)?;
    assert_eq!(
        silent_prompt,
        render_mode_prompt(&silent, &AvailabilityConfig::Busy)?
    );
    assert!(!silent_prompt.contains("Recent caller history"));

    cleanup(&pool, tenant).await?;
    Ok(())
}
