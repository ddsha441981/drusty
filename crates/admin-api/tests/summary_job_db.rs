//! E2E test for the async post-call summary job (T-055): a `call_ended`
//! outbox event drives the summary job on the Summary task route (raw-TCP
//! mock OpenAI-compatible provider), stores `{summary, action_items}` on the
//! calls row, mirrors the summary into `caller_history`, meters the
//! completion into `usage_log` (task `summary`) and retries provider errors.
//! The job logs `summary_stored` with `latency_ms`. Skips without
//! `DATABASE_URL`.

use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use admin_api::summary_job::{self, JobError, Outcome, MAX_ATTEMPTS};
use admin_api::{AppState, Config};
use fcm::FakeFcm;
use jiff::Timestamp;
use memory::{persist_session_end, CallEnd, TranscriptEntry, TranscriptRole as MemoryRole};
use pii_guard::{MemoryVault, PiiVault};
use policy::{run_outbox_consumer, CallContext, CallEvent, CallEventKind, EventBus, Outbox};
use ports::pii_vault::TenantId;
use router::vault::{KeyStore, MasterKey, SecretKey};
use sqlx::{PgPool, Row};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

const MASTER_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ADMIN_PASSWORD: &str = "test-admin-pass-987";
const API_SECRET: &str = "summary-mock-secret-1234";

static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();

#[derive(Clone)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut inner) = self.0.lock() {
            inner.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture_logs() -> &'static Arc<Mutex<Vec<u8>>> {
    LOGS.get_or_init(|| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let writer = Capture(buf.clone());
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
        buf
    })
}

fn captured_text() -> String {
    let Some(buf) = LOGS.get() else {
        return String::new();
    };
    match buf.lock() {
        Ok(inner) => String::from_utf8_lossy(&inner).into_owned(),
        Err(_) => String::new(),
    }
}

#[derive(Clone)]
enum Reply {
    Status(u16),
    Sse(String),
}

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

/// Raw-TCP OpenAI-compatible mock serving the scripted replies in order and
/// recording every request head/body it receives.
async fn spawn_chat_mock(
    replies: Vec<Reply>,
) -> Result<(String, Arc<Mutex<Vec<String>>>), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen.clone();
    tokio::spawn(async move {
        for reply in replies {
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
            let response = match reply {
                Reply::Status(status) => format!(
                    "HTTP/1.1 {status} Error\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                ),
                Reply::Sse(text) => {
                    let payload = serde_json::json!({
                        "choices": [{"delta": {"content": text}}]
                    });
                    let body = format!("data: {payload}\n\ndata: [DONE]\n\n");
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                }
            };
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

async fn seed_tenant_with_provider(
    pool: &PgPool,
    base_url: &str,
) -> Result<(Uuid, Uuid), Box<dyn std::error::Error>> {
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind("summary-job-test")
        .execute(pool)
        .await?;
    let provider = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO providers (id, tenant_id, name, base_url, kind, priority, weight, enabled) \
         VALUES ($1, $2, 'summary-mock', $3, 'openai-compatible', 10, 1, true)",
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
    keys.create(tenant, provider, "primary", &SecretKey::new(API_SECRET))
        .await?;
    Ok((tenant, provider))
}

async fn seed_call(
    pool: &PgPool,
    tenant_uuid: Uuid,
    tag: &str,
) -> Result<(Uuid, String, Uuid), Box<dyn std::error::Error>> {
    let tenant = TenantId::new(tenant_uuid);
    let vault = MemoryVault::new();
    let _ = vault.tokenize(tenant, "9876543210", None).await?;
    let call_sid = format!("CA-T055-{tag}-{}", Uuid::new_v4());
    let started = "2026-12-23T10:00:00Z".parse::<Timestamp>()?;
    let ended = "2026-12-23T10:05:00Z".parse::<Timestamp>()?;
    let end = CallEnd {
        call_sid: call_sid.clone(),
        alias: "CALLER-1".to_owned(),
        mode: "interview".to_owned(),
        flow: "direct".to_owned(),
        started_at: started,
        ended_at: Some(ended),
        consent_note: "AI recording disclosed in greeting".to_owned(),
        urgency_max: 2,
        transcripts: vec![
            TranscriptEntry {
                role: MemoryRole::Caller,
                text: "HR se baat karni hai, DevOps role ke liye. Mera number 9876543210 hai."
                    .to_owned(),
            },
            TranscriptEntry {
                role: MemoryRole::Assistant,
                text: "Ji, interview ke baare me details bhej dijiye; callback confirm karenge."
                    .to_owned(),
            },
        ],
    };
    let record = persist_session_end(pool, &vault, tenant, &end).await?;
    Ok((record.id, call_sid, tenant_uuid))
}

fn event_for(call_sid: &str) -> CallEvent {
    let context = CallContext::new(call_sid, "CALLER-1", None, "98xxxx3210");
    let Ok(context) = context else {
        return CallEvent {
            context: CallContext {
                call_sid: call_sid.to_owned(),
                alias: "CALLER-1".to_owned(),
                label: None,
                masked: "98xxxx3210".to_owned(),
            },
            kind: CallEventKind::CallEnded,
        };
    };
    CallEvent {
        context,
        kind: CallEventKind::CallEnded,
    }
}

async fn wait_for_summary(pool: &PgPool, call_id: Uuid, within: Duration) -> Option<String> {
    let started = Instant::now();
    loop {
        let row: Option<Option<String>> =
            sqlx::query_scalar("SELECT summary FROM calls WHERE id = $1")
                .bind(call_id)
                .fetch_optional(pool)
                .await
                .ok()
                .flatten();
        if let Some(Some(summary)) = row {
            if started.elapsed() <= within {
                return Some(summary);
            }
            return None;
        }
        if started.elapsed() > within {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn summary_job_e2e_outbox_event_stores_summary_history_and_usage(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let logs = capture_logs();
    let pool = PgPool::connect(&database_url).await?;

    // Happy path reply (JSON wrapped in a code fence to exercise parsing) plus
    // a scripted 500 for the retry call.
    let happy = "```json\n{\"summary\": \"HR called about the DevOps role.\\nDetails to be shared by caller.\\nCallback to confirm slot.\", \"action_items\": [\"Call back HR\", \"Share slot\"]}\n```";
    let (mock_url, seen) = spawn_chat_mock(vec![
        Reply::Sse(happy.to_owned()),
        Reply::Status(500),
        Reply::Sse(
            "{\"summary\": \"Second call summarized after retry.\", \"action_items\": []}"
                .to_owned(),
        ),
        Reply::Status(500),
        Reply::Status(500),
        Reply::Status(500),
    ])
    .await?;
    let (tenant, provider) = seed_tenant_with_provider(&pool, &mock_url).await?;

    let master = MasterKey::from_base64(MASTER_B64)?;
    let config = Config::new(ADMIN_PASSWORD, tenant);
    let fake = Arc::new(FakeFcm::new());
    let state = Arc::new(
        AppState::new(pool.clone(), master, config)
            .await?
            .with_notify(fake.clone()),
    );
    let tenant_id = TenantId::new(tenant);

    // --- Path 1: outbox event → consumer loop → bus → summary job (async e2e).
    let (call_id, call_sid, _) = seed_call(&pool, tenant, "A").await?;
    let bus = EventBus::new(16);
    let consumer = tokio::spawn(run_outbox_consumer(
        Outbox::new(pool.clone()),
        bus.clone(),
        Duration::from_millis(25),
    ));
    let job = tokio::spawn(summary_job::run(state.clone(), bus.subscribe()));
    let outbox = Outbox::new(pool.clone());
    let appended_at = Instant::now();
    outbox.append(tenant_id, &event_for(&call_sid)).await?;
    let summary = wait_for_summary(&pool, call_id, Duration::from_secs(3)).await;
    assert!(
        summary.is_some(),
        "summary not stored after call_ended event"
    );
    let stored = summary.unwrap_or_default();
    assert_eq!(
        stored,
        "HR called about the DevOps role.\nDetails to be shared by caller.\nCallback to confirm slot."
    );
    let elapsed = appended_at.elapsed();
    assert!(
        elapsed < Duration::from_secs(3),
        "summary latency too high: {elapsed:?}"
    );

    // Action items, caller_history mirror and metered usage row.
    let action_text: String =
        sqlx::query_scalar("SELECT action_items::text FROM calls WHERE id = $1")
            .bind(call_id)
            .fetch_one(&pool)
            .await?;
    let action_items: Vec<String> = serde_json::from_str(&action_text)?;
    assert_eq!(
        action_items,
        vec!["Call back HR".to_owned(), "Share slot".to_owned()]
    );
    // T-057: per-call digest push fired once after the summary was stored.
    let pushes = fake.sent();
    assert_eq!(pushes.len(), 1, "one per-call digest per stored summary");
    let digest = &pushes[0];
    assert_eq!(digest.tenant_id, tenant_id);
    assert_eq!(digest.call_sid, call_sid);
    assert_eq!(digest.title, "Call digest — CALLER-1");
    assert_eq!(digest.body, "HR called about the DevOps role.");
    assert_eq!(
        digest.data.get("event").map(String::as_str),
        Some("call_digest")
    );
    assert_eq!(
        digest.data.get("alias").map(String::as_str),
        Some("CALLER-1")
    );
    assert_eq!(
        digest.data.get("mode").map(String::as_str),
        Some("interview")
    );
    assert_eq!(
        digest.data.get("summary").map(String::as_str),
        Some(stored.as_str())
    );
    assert_eq!(
        digest.data.get("action_items").map(String::as_str),
        Some("[\"Call back HR\",\"Share slot\"]")
    );
    assert_eq!(
        digest.data.get("action_count").map(String::as_str),
        Some("2")
    );
    let history: Vec<String> = sqlx::query_scalar(
        "SELECT summary FROM caller_history WHERE tenant_id = $1 AND alias = 'CALLER-1'",
    )
    .bind(tenant)
    .fetch_all(&pool)
    .await?;
    assert_eq!(history, vec![stored.clone()]);
    let usage = sqlx::query(
        "SELECT task, model, in_tok, out_tok, provider_id, call_id FROM usage_log \
         WHERE tenant_id = $1 AND task = 'summary'",
    )
    .bind(tenant)
    .fetch_all(&pool)
    .await?;
    assert_eq!(usage.len(), 1);
    if let Some(row) = usage.first() {
        assert_eq!(row.try_get::<String, _>("model")?, "qwen/qwen3.7-flash");
        assert_eq!(row.try_get::<Uuid, _>("provider_id")?, provider);
        assert_eq!(row.try_get::<Option<Uuid>, _>("call_id")?, Some(call_id));
        assert!(row.try_get::<i32, _>("in_tok")? > 0);
        assert!(row.try_get::<i32, _>("out_tok")? > 0);
    }

    // The provider request carried the scrubbed transcript and the vault key.
    let prompt = {
        let guard = seen.lock().map_err(|_| "mock request log poisoned")?;
        guard.first().cloned().unwrap_or_default()
    };
    assert!(prompt.starts_with("POST /v1/chat/completions HTTP/1.1"));
    assert!(prompt.to_ascii_lowercase().contains(&format!(
        "authorization: bearer {}",
        API_SECRET.to_ascii_lowercase()
    )));
    assert!(prompt.contains("HR se baat karni hai"));
    assert!(!prompt.contains("9876543210"), "raw number leaked to LLM");
    assert!(prompt.contains("98xxxx3210"));

    // Job logs latency_ms on the summary_stored event.
    let text = captured_text();
    assert!(
        text.contains("\"event\":\"summary_stored\"") && text.contains("\"latency_ms\""),
        "missing summary_stored log: {text}"
    );
    if let Ok(mut inner) = logs.lock() {
        inner.clear();
    }

    consumer.abort();
    job.abort();

    // --- Path 2: retry on provider error (500 once, then success).
    let (retry_call_id, retry_sid, _) = seed_call(&pool, tenant, "B").await?;
    let outcome = summary_job::process_call(&state, &retry_sid).await?;
    assert_eq!(
        outcome,
        Outcome::Stored {
            attempts: 2,
            action_items: 0,
        }
    );
    let retry_summary: Option<String> =
        sqlx::query_scalar("SELECT summary FROM calls WHERE id = $1")
            .bind(retry_call_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        retry_summary.as_deref(),
        Some("Second call summarized after retry.")
    );
    // The failed first attempt must not be metered; only the success is.
    let retry_usage: i64 =
        sqlx::query_scalar("SELECT count(*) FROM usage_log WHERE tenant_id = $1 AND call_id = $2")
            .bind(tenant)
            .bind(retry_call_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(retry_usage, 1);
    let retry_pushes = fake.sent();
    assert_eq!(
        retry_pushes.len(),
        2,
        "failed attempts must not push a digest"
    );
    let retry_digest = &retry_pushes[1];
    assert_eq!(retry_digest.call_sid, retry_sid);
    assert_eq!(retry_digest.body, "Second call summarized after retry.");
    assert_eq!(
        retry_digest.data.get("action_items").map(String::as_str),
        Some("[]")
    );
    assert_eq!(
        retry_digest.data.get("action_count").map(String::as_str),
        Some("0")
    );

    // --- Idempotent repeat: existing summary is untouched, no new history row.
    let repeat = summary_job::process_call(&state, &retry_sid).await?;
    assert_eq!(repeat, Outcome::AlreadySummarized);
    let history_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM caller_history WHERE tenant_id = $1 AND alias = 'CALLER-1'",
    )
    .bind(tenant)
    .fetch_one(&pool)
    .await?;
    assert_eq!(history_count, 2, "one row per summarized call");
    assert_eq!(fake.sent().len(), 2, "idempotent repeat must not re-push");

    // --- Path 3: retries exhausted → typed Provider error, nothing stored.
    let (fail_call_id, fail_sid, _) = seed_call(&pool, tenant, "C").await?;
    let result = summary_job::process_call(&state, &fail_sid).await;
    assert!(
        matches!(result, Err(JobError::Provider(_))),
        "expected provider error, got {result:?}"
    );
    let fail_summary: Option<String> =
        sqlx::query_scalar("SELECT summary FROM calls WHERE id = $1")
            .bind(fail_call_id)
            .fetch_one(&pool)
            .await?;
    assert!(fail_summary.is_none());
    let requests = seen.lock().map_err(|_| "mock request log poisoned")?.len();
    let max_attempts = usize::try_from(MAX_ATTEMPTS).unwrap_or(3);
    assert_eq!(requests, 1 + 2 + max_attempts);
    assert_eq!(
        fake.sent().len(),
        2,
        "failed summary must not push a digest"
    );

    // T-062: per-key health counters track successes and failed attempts.
    let store = KeyStore::new(pool.clone(), MasterKey::from_base64(MASTER_B64)?);
    let health = store.health(tenant).await?;
    assert_eq!(health.len(), 1);
    if let Some(entry) = health.first() {
        assert_eq!(entry.key.masked, "****1234");
        assert_eq!(entry.requests, 2);
        assert_eq!(entry.errors, 1 + i64::from(MAX_ATTEMPTS));
        assert!(entry.cooldown_until.is_none());
    }

    cleanup(&pool, tenant).await?;
    Ok(())
}
