//! DB e2e test for predictive drain in the summary completion path (T-078):
//! two rpm-capped keys on one provider; once the first key crosses 80% the
//! completion path rotates to the backup automatically, both keys draining
//! makes the job fail over with `RateLimited` without sending a provider
//! request, and `reset_due` after the daily reset re-enables both keys.
//! Skips without `DATABASE_URL`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use admin_api::summary_job::{self, JobError, Outcome};
use admin_api::{AppState, Config};
use jiff::Timestamp;
use memory::{persist_session_end, CallEnd, TranscriptEntry, TranscriptRole as MemoryRole};
use pii_guard::{MemoryVault, PiiVault};
use ports::pii_vault::TenantId;
use router::drain::{Config as DrainConfig, KeyRule, Level};
use router::vault::{KeyStore, MasterKey, SecretKey};
use sqlx::{PgPool, Row};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

const MASTER_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ADMIN_PASSWORD: &str = "test-admin-pass-678";
const PRIMARY_KEY: &str = "primary-key-1111";
const BACKUP_KEY: &str = "backup-key-2222";
const MAX_SUMMARY_CALLS: usize = 10;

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

/// Raw-TCP OpenAI-compatible mock serving `replies.len()` scripted SSE
/// completions in order and recording every request head/body it receives.
async fn spawn_chat_mock(
    replies: usize,
) -> Result<(String, Arc<Mutex<Vec<String>>>), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen.clone();
    tokio::spawn(async move {
        for _ in 0..replies {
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
            let text = "{\"summary\": \"Drain test summary.\", \"action_items\": []}";
            let payload = serde_json::json!({"choices": [{"delta": {"content": text}}]});
            let body = format!("data: {payload}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    Ok((format!("http://{addr}/v1"), seen))
}

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    for statement in [
        "DELETE FROM caller_history WHERE tenant_id = $1",
        "DELETE FROM events_outbox WHERE tenant_id = $1",
        "DELETE FROM usage_log WHERE tenant_id = $1",
        "DELETE FROM calls WHERE tenant_id = $1",
        "DELETE FROM routes WHERE tenant_id = $1",
        "DELETE FROM keys WHERE tenant_id = $1",
        "DELETE FROM providers WHERE tenant_id = $1",
        "DELETE FROM tenants WHERE id = $1",
    ] {
        sqlx::query(statement).bind(tenant).execute(pool).await?;
    }
    Ok(())
}

struct Seeded {
    tenant: Uuid,
    primary: Uuid,
    backup: Uuid,
}

async fn seed_tenant_with_two_keys(
    pool: &PgPool,
    base_url: &str,
) -> Result<Seeded, Box<dyn std::error::Error>> {
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind("drain-test")
        .execute(pool)
        .await?;
    let provider = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO providers (id, tenant_id, name, base_url, kind, priority, weight, enabled) \
         VALUES ($1, $2, 'drain-mock', $3, 'openai-compatible', 10, 1, true)",
    )
    .bind(provider)
    .bind(tenant)
    .bind(base_url)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO routes (tenant_id, task, level, provider_id, model, params) \
         VALUES ($1, 'summary', 1, $2, 'qwen/qwen3.7-flash', '{\"temperature\": 0.2}'::jsonb)",
    )
    .bind(tenant)
    .bind(provider)
    .execute(pool)
    .await?;
    let master = MasterKey::from_base64(MASTER_B64)?;
    let keys = KeyStore::new(pool.clone(), master);
    let primary = keys
        .create(tenant, provider, "a-primary", &SecretKey::new(PRIMARY_KEY))
        .await?;
    let backup = keys
        .create(tenant, provider, "b-backup", &SecretKey::new(BACKUP_KEY))
        .await?;
    Ok(Seeded {
        tenant,
        primary: primary.id,
        backup: backup.id,
    })
}

async fn seed_call(
    pool: &PgPool,
    tenant: Uuid,
    tag: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let tenant_id = TenantId::new(tenant);
    let vault = MemoryVault::new();
    let _ = vault.tokenize(tenant_id, "9876543210", None).await?;
    let call_sid = format!("CA-T078-{tag}-{}", Uuid::new_v4());
    let started = "2026-12-23T10:00:00Z".parse::<Timestamp>()?;
    let ended = "2026-12-23T10:05:00Z".parse::<Timestamp>()?;
    let end = CallEnd {
        call_sid: call_sid.clone(),
        alias: "CALLER-2".to_owned(),
        mode: "interview".to_owned(),
        flow: "direct".to_owned(),
        started_at: started,
        ended_at: Some(ended),
        consent_note: "AI recording disclosed in greeting".to_owned(),
        urgency_max: 1,
        transcripts: vec![
            TranscriptEntry {
                role: MemoryRole::Caller,
                text: "HR se baat karni hai, DevOps role ke liye.".to_owned(),
            },
            TranscriptEntry {
                role: MemoryRole::Assistant,
                text: "Ji, details bhej dijiye; callback confirm karenge.".to_owned(),
            },
        ],
    };
    let _ = persist_session_end(pool, &vault, tenant_id, &end).await?;
    Ok(call_sid)
}

fn auth_of(request: &str) -> String {
    let lower = request.to_ascii_lowercase();
    lower
        .lines()
        .find_map(|line| line.strip_prefix("authorization: bearer "))
        .map(|value| value.trim().to_owned())
        .unwrap_or_default()
}

#[tokio::test]
async fn drain_rotates_keys_then_reset_reenables() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;

    // 8 drained-key successes + 1 success after the quota reset.
    let (mock_url, seen) = spawn_chat_mock(9).await?;
    let seeded = seed_tenant_with_two_keys(&pool, &mock_url).await?;

    let master = MasterKey::from_base64(MASTER_B64)?;
    let cap_rule = KeyRule {
        rpm: 5,
        tpm: 0,
        hour: 0,
        tz: "UTC".to_owned(),
    };
    let mut rules = HashMap::new();
    rules.insert(seeded.primary, cap_rule.clone());
    rules.insert(seeded.backup, cap_rule);
    let drain_config = DrainConfig {
        default: KeyRule::default(),
        keys: rules,
    };
    let config = Config::new(ADMIN_PASSWORD, seeded.tenant).with_drain_config(drain_config);
    let state = Arc::new(AppState::new(pool.clone(), master, config).await?);

    let mut call_sids = Vec::new();
    for index in 0..MAX_SUMMARY_CALLS {
        call_sids.push(seed_call(&pool, seeded.tenant, &index.to_string()).await?);
    }

    // Calls 1..=8: drain-aware selection alternates primary/backup, each key
    // reaches 4/5 calls (80%) and drains without ever hitting a 429.
    for (index, call_sid) in call_sids.iter().take(8).enumerate() {
        let outcome = summary_job::process_call(&state, call_sid).await;
        match outcome {
            Ok(Outcome::Stored { attempts, .. }) => {
                assert_eq!(attempts, 1, "call {} stored first try", index + 1);
            }
            Ok(other) => {
                return Err(format!("call {} unexpected outcome {other:?}", index + 1).into())
            }
            Err(err) => return Err(format!("call {} failed: {err}", index + 1).into()),
        }
    }
    let now = SystemTime::now();
    let primary_status = state.drain_tracker().status(seeded.primary, now);
    let backup_status = state.drain_tracker().status(seeded.backup, now);
    assert_eq!(
        primary_status.map(|s| (s.calls, s.level)),
        Some((4, Level::Draining))
    );
    assert_eq!(
        backup_status.map(|s| (s.calls, s.level)),
        Some((4, Level::Draining))
    );
    {
        let guard = seen.lock().map_err(|_| "mock request log poisoned")?;
        assert_eq!(
            guard.len(),
            8,
            "eight provider requests for eight summaries"
        );
        let expected = [PRIMARY_KEY, BACKUP_KEY];
        for (index, request) in guard.iter().enumerate() {
            assert_eq!(
                auth_of(request),
                expected[index % 2],
                "request {} used the wrong key",
                index + 1
            );
        }
    }

    // Call 9: every key draining -> job fails over with RateLimited and the
    // provider is never called (no doomed request, no 429).
    let drained = summary_job::process_call(&state, &call_sids[8]).await;
    assert!(
        matches!(
            drained,
            Err(JobError::Provider(ports::BrainError::RateLimited))
        ),
        "all-draining route must fail over as RateLimited, got {drained:?}"
    );
    {
        let guard = seen.lock().map_err(|_| "mock request log poisoned")?;
        assert_eq!(guard.len(), 8, "no provider request while all keys drain");
    }

    // Quota reset sweep past 00:00 UTC re-enables both keys; call 10 is
    // served by the primary again.
    let rolled = state
        .drain_tracker()
        .reset_due(SystemTime::now() + Duration::from_secs(86_400));
    assert_eq!(rolled.len(), 2, "both keys rolled over");
    assert!(rolled.contains(&seeded.primary) && rolled.contains(&seeded.backup));
    let reset_status = state
        .drain_tracker()
        .status(seeded.primary, SystemTime::now());
    assert_eq!(
        reset_status.map(|s| (s.calls, s.level)),
        Some((0, Level::Healthy))
    );
    let after_reset = summary_job::process_call(&state, &call_sids[9]).await;
    assert!(
        matches!(after_reset, Ok(Outcome::Stored { attempts: 1, .. })),
        "post-reset summary must succeed, got {after_reset:?}"
    );
    {
        let guard = seen.lock().map_err(|_| "mock request log poisoned")?;
        assert_eq!(guard.len(), 9, "post-reset request reached the provider");
        assert_eq!(
            auth_of(guard.last().map(String::as_str).unwrap_or_default()),
            PRIMARY_KEY,
            "primary key re-enabled after reset"
        );
    }
    // Usage rows metered for every successful summary (8 + 1).
    let metered: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_log WHERE tenant_id = $1 AND task = 'summary'",
    )
    .bind(seeded.tenant)
    .fetch_one(&pool)
    .await?;
    assert_eq!(metered, 9);
    // Key health counters recorded DB-side for the successful calls too.
    let requests: i32 = sqlx::query("SELECT request_count FROM keys WHERE id = $1")
        .bind(seeded.primary)
        .fetch_one(&pool)
        .await?
        .try_get("request_count")?;
    assert!(requests > 0);

    cleanup(&pool, seeded.tenant).await?;
    Ok(())
}
