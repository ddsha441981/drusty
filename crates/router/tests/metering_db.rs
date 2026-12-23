//! DB integration test for usage metering: a mock completion runs through the
//! router, gets metered into `usage_log`, aggregates into the daily report,
//! and prints through the `usage-report` CLI (T-021). Skips without
//! `DATABASE_URL`.

use std::process::Command;
use std::time::Instant;

use async_trait::async_trait;
use ports::brain::{Brain, ChatMessage, Request as BrainRequest, Role, TokenChunk};
use ports::{BrainError, Task, TokenStream};
use router::metering::{drain_stream, format_report, report, Completion, Meter, PriceConfig};
use router::pool::RouteEntry;
use router::strategy::{Candidate, FallbackChain, Strategy};
use sqlx::{PgPool, Row};
use uuid::Uuid;

struct FakeBrain {
    tokens: &'static [&'static str],
}

#[async_trait]
impl Brain for FakeBrain {
    async fn stream(&self, _req: &BrainRequest<'_>) -> Result<TokenStream, BrainError> {
        let items: Vec<Result<TokenChunk, BrainError>> = self
            .tokens
            .iter()
            .map(|text| {
                Ok(TokenChunk {
                    text: (*text).to_owned(),
                })
            })
            .collect();
        Ok(Box::pin(futures_util::stream::iter(items)))
    }
}

#[tokio::test]
async fn metering_db_mock_completion_writes_usage_row_and_reports(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    let provider = Uuid::new_v4();

    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind("metering-test")
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO providers (id, tenant_id, name, base_url, kind, priority, weight, enabled) \
         VALUES ($1, $2, 'openrouter-test', 'http://meter.test/v1', 'openai-compatible', 10, 1, true)",
    )
    .bind(provider)
    .bind(tenant)
    .execute(&pool)
    .await?;

    let entry = RouteEntry {
        provider_id: provider,
        provider_name: "openrouter-test".to_owned(),
        base_url: "http://meter.test/v1".to_owned(),
        model: "google/gemini-4-neon".to_owned(),
        temperature: None,
        level: 1,
        priority: 10,
        weight: 1,
    };
    let brain = FakeBrain {
        tokens: &["Hel", "lo", " world"],
    };
    let candidates = [Candidate::new(entry, std::sync::Arc::new(brain))];
    let messages = [ChatMessage {
        role: Role::User,
        content: "hello",
    }];

    let started = Instant::now();
    let stream = FallbackChain.stream(&candidates, &messages).await?;
    let (text, output_tokens) = drain_stream(stream).await;
    let latency_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);

    let meter = Meter::new(pool.clone(), PriceConfig::default());
    let recorded = meter
        .record(&Completion {
            tenant_id: tenant,
            call_id: None,
            provider_id: Some(provider),
            key_id: None,
            task: Task::Brain,
            model: "google/gemini-4-neon".to_owned(),
            input_tokens: 100,
            output_tokens,
            latency_ms,
        })
        .await?;

    let row = sqlx::query(
        "SELECT task, model, in_tok, out_tok, cost_est::text AS cost_text, latency_ms, \
                provider_id, to_char(ts AT TIME ZONE 'UTC', 'YYYY-MM-DD') AS day \
         FROM usage_log WHERE id = $1 AND tenant_id = $2",
    )
    .bind(recorded.id)
    .bind(tenant)
    .fetch_optional(&pool)
    .await?;

    let report_rows = report(&pool, tenant).await?;
    let table = format_report(&report_rows);
    let cli_output = Command::new(env!("CARGO_BIN_EXE_usage-report"))
        .args(["--tenant", &tenant.to_string()])
        .env("DATABASE_URL", &database_url)
        .output();

    cleanup(&pool, tenant).await?;

    assert_eq!(text, "Hello world");
    assert_eq!(output_tokens, 3);
    assert!((recorded.cost_est - 0.000345).abs() < 1e-9);

    let Some(row) = row else {
        return Err("usage_log row missing".into());
    };
    assert_eq!(row.try_get::<String, _>("task")?, "brain");
    assert_eq!(row.try_get::<String, _>("model")?, "google/gemini-4-neon");
    assert_eq!(row.try_get::<i32, _>("in_tok")?, 100);
    assert_eq!(row.try_get::<i32, _>("out_tok")?, 3);
    let cost_text: String = row.try_get("cost_text")?;
    let cost: f64 = cost_text.parse()?;
    assert!((cost - 0.000345).abs() < 1e-9, "cost_est {cost_text}");
    assert_eq!(row.try_get::<i32, _>("latency_ms")?, {
        i32::try_from(latency_ms).unwrap_or(i32::MAX)
    });
    assert_eq!(
        row.try_get::<Option<Uuid>, _>("provider_id")?,
        Some(provider)
    );
    let day: String = row.try_get("day")?;

    assert_eq!(report_rows.len(), 1);
    if let Some(summary) = report_rows.first() {
        assert_eq!(summary.day, day);
        assert_eq!(summary.task, "brain");
        assert_eq!(summary.provider, "openrouter-test");
        assert_eq!(summary.completions, 1);
        assert_eq!(summary.input_tokens, 100);
        assert_eq!(summary.output_tokens, 3);
        assert!((summary.cost_est - 0.000345).abs() < 1e-9);
    }
    assert!(table.contains("brain"));
    assert!(table.contains("openrouter-test"));

    let cli_output = cli_output?;
    assert!(cli_output.status.success(), "cli failed: {cli_output:?}");
    let stdout = String::from_utf8_lossy(&cli_output.stdout);
    assert!(stdout.starts_with("DAY"), "cli stdout: {stdout}");
    assert!(stdout.contains("brain"), "cli stdout: {stdout}");
    assert!(stdout.contains("openrouter-test"), "cli stdout: {stdout}");
    assert!(stdout.contains("0.000345"), "cli stdout: {stdout}");
    Ok(())
}

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM usage_log WHERE tenant_id = $1")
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
