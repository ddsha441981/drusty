//! E2E test for the T-077 budget enforcement hook on the post-call summary
//! path: with the summary task over its daily cap, `degrade_ladder` makes the
//! summary job skip the paid (level 1) route and use the free (level 2) one;
//! a persistent breach then puts the task in message-only mode and skips the
//! long generation entirely. Skips without `DATABASE_URL`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use admin_api::summary_job::{self, Outcome};
use admin_api::{AppState, Config};
use memory::{persist_session_end, CallEnd, TranscriptEntry, TranscriptRole as MemoryRole};
use pii_guard::{MemoryVault, PiiVault};
use ports::pii_vault::TenantId;
use router::budget::Config as BudgetConfig;
use router::budget::{self, BreachAction, Caps};
use router::vault::MasterKey;
use sqlx::PgPool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

const MASTER_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ADMIN_PASSWORD: &str = "test-admin-pass-987";

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn request_complete(buffer: &[u8]) -> bool {
    let Some(header_end) = find_subslice(buffer, b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).to_ascii_lowercase();
    let content_length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    buffer.len() >= header_end + 4 + content_length
}

/// Single-reply raw-TCP OpenAI-compatible mock; records every request.
async fn spawn_chat_mock(
    summary: &str,
) -> Result<(String, Arc<Mutex<Vec<String>>>), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen.clone();
    let payload = serde_json::json!({
        "choices": [{"delta": {"content": summary}}]
    });
    let body = format!("data: {payload}\n\ndata: [DONE]\n\n");
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 4096];
            while let Ok(read) = socket.read(&mut chunk).await {
                if read == 0 {
                    break;
                }
                buffer.extend_from_slice(&chunk[..read]);
                if request_complete(&buffer) {
                    break;
                }
            }
            if let Ok(mut guard) = seen_clone.lock() {
                guard.push(String::from_utf8_lossy(&buffer).into_owned());
            }
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    Ok((format!("http://{addr}/v1"), seen))
}

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    for statement in [
        "DELETE FROM caller_history WHERE tenant_id = $1",
        "DELETE FROM usage_log WHERE tenant_id = $1",
        "DELETE FROM calls WHERE tenant_id = $1",
        "DELETE FROM routes WHERE tenant_id = $1",
        "DELETE FROM budget_config WHERE tenant_id = $1",
        "DELETE FROM providers WHERE tenant_id = $1",
        "DELETE FROM tenants WHERE id = $1",
    ] {
        sqlx::query(statement).bind(tenant).execute(pool).await?;
    }
    Ok(())
}

async fn seed_call(
    pool: &PgPool,
    tenant_uuid: Uuid,
    tag: &str,
) -> Result<(Uuid, String), Box<dyn std::error::Error>> {
    let tenant = TenantId::new(tenant_uuid);
    let vault = MemoryVault::new();
    let _ = vault.tokenize(tenant, "9876543210", None).await?;
    let call_sid = format!("CA-T077-{tag}-{}", Uuid::new_v4());
    let start = jiff::Timestamp::from_second(1_798_113_600)?;
    let end = jiff::Timestamp::from_second(1_798_113_900)?;
    let session = CallEnd {
        call_sid: call_sid.clone(),
        alias: "CALLER-1".to_owned(),
        mode: "interview".to_owned(),
        flow: "direct".to_owned(),
        started_at: start,
        ended_at: Some(end),
        consent_note: "AI recording disclosed in greeting".to_owned(),
        urgency_max: 0,
        transcripts: vec![
            TranscriptEntry {
                role: MemoryRole::Caller,
                text: "Callback ke liye message chhodna hai.".to_owned(),
            },
            TranscriptEntry {
                role: MemoryRole::Assistant,
                text: "Ji, main note kar leta hoon.".to_owned(),
            },
        ],
    };
    let record = persist_session_end(pool, &vault, tenant, &session).await?;
    Ok((record.id, call_sid))
}

#[tokio::test]
async fn budget_hook_degrades_paid_tier_and_skips_summary_in_message_only(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    let paid_provider = Uuid::new_v4();
    let free_provider = Uuid::new_v4();

    let (paid_url, seen_paid) = spawn_chat_mock(
        "{\"summary\": \"PAID PATH USED - should be skipped.\", \"action_items\": []}",
    )
    .await?;
    let (free_url, seen_free) = spawn_chat_mock(
        "{\"summary\": \"Free tier summary after budget degrade.\", \"action_items\": []}",
    )
    .await?;

    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind("budget-enforce-test")
        .execute(&pool)
        .await?;
    for (provider, name, base_url, level, model) in [
        (
            paid_provider,
            "budget-paid",
            paid_url.as_str(),
            1,
            "google/gemini-4-neon",
        ),
        (
            free_provider,
            "budget-free",
            free_url.as_str(),
            2,
            "qwen/qwen3.7-flash",
        ),
    ] {
        sqlx::query(
            "INSERT INTO providers (id, tenant_id, name, base_url, kind, priority, weight, enabled) \
             VALUES ($1, $2, $3, $4, 'openai-compatible', 10, 1, true)",
        )
        .bind(provider)
        .bind(tenant)
        .bind(name)
        .bind(base_url)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO routes (tenant_id, task, level, provider_id, model, params) \
             VALUES ($1, 'summary', $2, $3, $4, '{\"temperature\": 0.2}'::jsonb)",
        )
        .bind(tenant)
        .bind(level)
        .bind(provider)
        .bind(model)
        .execute(&pool)
        .await?;
    }

    // T-065 config: summary daily cap $1.00, degrade ladder on breach.
    let mut task_caps = BTreeMap::new();
    task_caps.insert(
        "summary".to_owned(),
        Caps {
            daily_usd: Some(1.0),
            monthly_usd: None,
        },
    );
    let budget_config = BudgetConfig {
        alert_threshold: 0.8,
        breach_action: BreachAction::DegradeLadder,
        tenant_caps: Caps::default(),
        task_caps,
    };
    budget::save(&pool, TenantId::new(tenant), &budget_config).await?;

    // Simulated exhaustion: a metered summary row already over the cap today.
    sqlx::query(
        "INSERT INTO usage_log (tenant_id, task, model, in_tok, out_tok, cost_est, latency_ms) \
         VALUES ($1, 'summary', 'google/gemini-4-neon', 100, 50, $2::numeric, 10)",
    )
    .bind(tenant)
    .bind("1.050000")
    .execute(&pool)
    .await?;

    let master = MasterKey::from_base64(MASTER_B64)?;
    let state =
        Arc::new(AppState::new(pool.clone(), master, Config::new(ADMIN_PASSWORD, tenant)).await?);

    // First call: breach → ladder degrade → paid tier skipped, free tier used.
    let (call_one, sid_one) = seed_call(&pool, tenant, "A").await?;
    let outcome = summary_job::process_call(&state, &sid_one).await?;
    assert_eq!(
        outcome,
        Outcome::Stored {
            attempts: 1,
            action_items: 0,
        }
    );
    let stored: Option<String> = sqlx::query_scalar("SELECT summary FROM calls WHERE id = $1")
        .bind(call_one)
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        stored.as_deref(),
        Some("Free tier summary after budget degrade.")
    );
    assert!(
        seen_paid
            .lock()
            .map_err(|_| "paid mock log poisoned")?
            .is_empty(),
        "paid tier must be skipped while degraded"
    );
    {
        let free_requests = seen_free.lock().map_err(|_| "free mock log poisoned")?;
        assert_eq!(free_requests.len(), 1);
        assert!(free_requests[0].contains("qwen/qwen3.7-flash"));
    }

    // Metered completion rows: seeded exhaustion row + the free-tier one.
    let usage_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM usage_log WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_one(&pool)
        .await?;
    assert_eq!(usage_rows, 2);

    // Second call: the breach persisted → message-only mode skips the
    // long summary generation entirely (no provider hit, no summary).
    let (call_two, sid_two) = seed_call(&pool, tenant, "B").await?;
    let skipped = summary_job::process_call(&state, &sid_two).await?;
    assert_eq!(skipped, Outcome::MessageOnlySkipped);
    let second_summary: Option<Option<String>> =
        sqlx::query_scalar("SELECT summary FROM calls WHERE id = $1")
            .bind(call_two)
            .fetch_optional(&pool)
            .await?;
    assert_eq!(second_summary, Some(None));
    assert!(seen_paid
        .lock()
        .map_err(|_| "paid mock log poisoned")?
        .is_empty());
    assert_eq!(
        seen_free.lock().map_err(|_| "free mock poisoned")?.len(),
        1,
        "message-only mode must not call any provider"
    );
    assert_eq!(
        state.budget_tracker().current().level.as_str(),
        "message_only"
    );

    cleanup(&pool, tenant).await?;
    Ok(())
}
