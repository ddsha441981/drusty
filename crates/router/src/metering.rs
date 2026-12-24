//! Usage metering (T-021): one `usage_log` row per completion with token
//! counts, latency, and cost estimated from per-model prices.
//!
//! Prices are USD per million tokens; defaults mirror the seeded OpenRouter
//! models (F-15, re-verified 2026-12-23). Local Ollama models cost zero.

use std::collections::HashMap;

use futures_util::StreamExt;
use ports::{Task, TokenStream};
use sqlx::{PgPool, Row};
use uuid::Uuid;

/// Model price in USD per million tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    /// USD per 1M input tokens.
    pub input_per_million: f64,
    /// USD per 1M output tokens.
    pub output_per_million: f64,
}

impl Price {
    /// Free price (local models).
    pub const ZERO: Self = Self {
        input_per_million: 0.0,
        output_per_million: 0.0,
    };

    /// Builds a price from USD per-million rates.
    pub fn new(input_per_million: f64, output_per_million: f64) -> Self {
        Self {
            input_per_million,
            output_per_million,
        }
    }
}

/// Per-model price table (USD per million tokens).
#[derive(Debug, Clone)]
pub struct PriceConfig {
    models: HashMap<String, Price>,
}

impl PriceConfig {
    /// Creates an empty price table (use `Default` for seeded prices).
    pub fn new() -> Self {
        Self {
            models: HashMap::new(),
        }
    }

    /// Adds or replaces a model's price.
    pub fn set(&mut self, model: impl Into<String>, price: Price) {
        self.models.insert(model.into(), price);
    }

    /// Returns the price for `model`; unknown models cost zero.
    pub fn price_for(&self, model: &str) -> Price {
        self.models.get(model).copied().unwrap_or(Price::ZERO)
    }

    /// Computes `cost_est` in USD for the given token counts.
    pub fn cost(&self, model: &str, input_tokens: u32, output_tokens: u32) -> f64 {
        let price = self.price_for(model);
        let input = f64::from(input_tokens) * price.input_per_million / 1_000_000.0;
        let output = f64::from(output_tokens) * price.output_per_million / 1_000_000.0;
        input + output
    }
}

impl Default for PriceConfig {
    fn default() -> Self {
        let mut models = HashMap::new();
        models.insert("google/gemini-4-neon".to_owned(), Price::new(3.0, 15.0));
        models.insert("qwen/qwen3.7-flash".to_owned(), Price::new(0.03, 0.13));
        Self { models }
    }
}

/// Typed metering errors.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Database failure while writing or aggregating usage.
    #[error("metering database error")]
    Db(#[from] sqlx::Error),
}

/// Input for one metered completion.
#[derive(Debug, Clone, PartialEq)]
pub struct Completion {
    /// Owning tenant.
    pub tenant_id: Uuid,
    /// Call row id, when tied to a call.
    pub call_id: Option<Uuid>,
    /// Provider row id, when known.
    pub provider_id: Option<Uuid>,
    /// Key row id, when known.
    pub key_id: Option<Uuid>,
    /// Logical task kind.
    pub task: Task,
    /// Model id used (price key).
    pub model: String,
    /// Prompt/input token count.
    pub input_tokens: u32,
    /// Completion/output token count.
    pub output_tokens: u32,
    /// Request latency in milliseconds.
    pub latency_ms: u32,
}

/// What was written for one completion.
#[derive(Debug, Clone, PartialEq)]
pub struct Recorded {
    /// Inserted `usage_log.id`.
    pub id: Uuid,
    /// Computed `cost_est` in USD.
    pub cost_est: f64,
}

/// Aggregated usage row for the daily table (by day / task / provider).
#[derive(Debug, Clone, PartialEq)]
pub struct ReportRow {
    /// UTC day (`YYYY-MM-DD`).
    pub day: String,
    /// Task name.
    pub task: String,
    /// Provider name, or `-` when unattributed.
    pub provider: String,
    /// Number of completions.
    pub completions: i64,
    /// Total input tokens.
    pub input_tokens: i64,
    /// Total output tokens.
    pub output_tokens: i64,
    /// Total estimated cost in USD.
    pub cost_est: f64,
}

/// Writes completions into `usage_log` with prices from [`PriceConfig`].
pub struct Meter {
    pool: PgPool,
    prices: PriceConfig,
}

impl Meter {
    /// Creates a meter over the given pool and price table.
    pub fn new(pool: PgPool, prices: PriceConfig) -> Self {
        Self { pool, prices }
    }

    /// Price table used for cost estimation.
    pub fn prices(&self) -> &PriceConfig {
        &self.prices
    }

    /// Metering hook: records one completion row and returns its id + cost.
    pub async fn record(&self, completion: &Completion) -> Result<Recorded, Error> {
        let cost_est = self.prices.cost(
            &completion.model,
            completion.input_tokens,
            completion.output_tokens,
        );
        let cost_text = format!("{cost_est:.6}");
        let in_tokens = i32::try_from(completion.input_tokens).unwrap_or(i32::MAX);
        let out_tokens = i32::try_from(completion.output_tokens).unwrap_or(i32::MAX);
        let latency_ms = i32::try_from(completion.latency_ms).unwrap_or(i32::MAX);
        let row = sqlx::query(
            "INSERT INTO usage_log \
             (tenant_id, call_id, provider_id, key_id, task, model, in_tok, out_tok, cost_est, latency_ms) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::numeric, $10) \
             RETURNING id",
        )
        .bind(completion.tenant_id)
        .bind(completion.call_id)
        .bind(completion.provider_id)
        .bind(completion.key_id)
        .bind(completion.task.as_str())
        .bind(&completion.model)
        .bind(in_tokens)
        .bind(out_tokens)
        .bind(cost_text)
        .bind(latency_ms)
        .fetch_one(&self.pool)
        .await?;
        let id: Uuid = row.try_get("id")?;
        Ok(Recorded { id, cost_est })
    }
}

/// Drains a token stream, returning concatenated text and the number of
/// streamed chunks (output token count for metering).
pub async fn drain_stream(mut stream: TokenStream) -> (String, u32) {
    let mut text = String::new();
    let mut tokens = 0u32;
    while let Some(item) = stream.next().await {
        if let Ok(chunk) = item {
            text.push_str(&chunk.text);
            tokens = tokens.saturating_add(1);
        }
    }
    (text, tokens)
}

/// Aggregation query: usage summed by UTC day, task and provider.
///
/// Non-token rows (`task = 'voice_room'`, T-090) store participant-minutes in
/// `in_tok`, leave `out_tok` at 0 and have no provider row (shown as `-`).
pub async fn report(pool: &PgPool, tenant_id: Uuid) -> Result<Vec<ReportRow>, Error> {
    let rows = sqlx::query(
        "SELECT to_char(date_trunc('day', u.ts AT TIME ZONE 'UTC'), 'YYYY-MM-DD') AS day, \
                u.task AS task, \
                COALESCE(p.name, '-') AS provider, \
                COUNT(*)::bigint AS completions, \
                COALESCE(SUM(u.in_tok), 0)::bigint AS input_tokens, \
                COALESCE(SUM(u.out_tok), 0)::bigint AS output_tokens, \
                COALESCE(SUM(u.cost_est), 0)::text AS cost_text \
         FROM usage_log u \
         LEFT JOIN providers p ON p.id = u.provider_id AND p.tenant_id = u.tenant_id \
         WHERE u.tenant_id = $1 \
         GROUP BY date_trunc('day', u.ts AT TIME ZONE 'UTC'), u.task, p.name \
         ORDER BY 1 DESC, 2 ASC, 3 ASC",
    )
    .bind(tenant_id)
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let cost_text: String = row.try_get("cost_text")?;
        out.push(ReportRow {
            day: row.try_get("day")?,
            task: row.try_get("task")?,
            provider: row.try_get("provider")?,
            completions: row.try_get("completions")?,
            input_tokens: row.try_get("input_tokens")?,
            output_tokens: row.try_get("output_tokens")?,
            cost_est: cost_text.parse::<f64>().unwrap_or(0.0),
        });
    }
    Ok(out)
}

/// Formats the daily usage report as a plain-text table for the CLI.
pub fn format_report(rows: &[ReportRow]) -> String {
    let mut out = String::new();
    let header = format!(
        "{:<10} {:<9} {:<16} {:>6} {:>10} {:>10} {:>12}\n",
        "DAY", "TASK", "PROVIDER", "CALLS", "IN_TOK", "OUT_TOK", "COST_USD"
    );
    out.push_str(&header);
    if rows.is_empty() {
        out.push_str("(no usage)\n");
        return out;
    }
    for row in rows {
        let line = format!(
            "{:<10} {:<9} {:<16} {:>6} {:>10} {:>10} {:>12.6}\n",
            row.day,
            row.task,
            row.provider,
            row.completions,
            row.input_tokens,
            row.output_tokens,
            row.cost_est
        );
        out.push_str(&line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks_stream(tokens: &[&str], error_after: Option<usize>) -> TokenStream {
        let items: Vec<Result<ports::TokenChunk, ports::BrainError>> = tokens
            .iter()
            .enumerate()
            .map(|(index, text)| {
                if Some(index) == error_after {
                    Err(ports::BrainError::StreamDropped)
                } else {
                    Ok(ports::TokenChunk {
                        text: (*text).to_owned(),
                    })
                }
            })
            .collect();
        Box::pin(futures_util::stream::iter(items))
    }

    #[test]
    fn metering_cost_math_matches_known_token_counts() {
        let prices = PriceConfig::default();
        let gemini = prices.cost("google/gemini-4-neon", 1000, 500);
        assert!((gemini - 0.0105).abs() < 1e-12, "gemini cost {gemini}");

        let qwen = prices.cost("qwen/qwen3.7-flash", 10_000, 2_000);
        assert!((qwen - 0.00056).abs() < 1e-12, "qwen cost {qwen}");

        let local = prices.cost("qwen2.5:14b", 10_000, 5_000);
        assert!(local.abs() < 1e-12);

        let mut custom = PriceConfig::new();
        custom.set("custom-model", Price::new(1.0, 2.0));
        let cost = custom.cost("custom-model", 500_000, 250_000);
        assert!((cost - 1.0).abs() < 1e-12, "custom cost {cost}");
    }

    #[tokio::test]
    async fn metering_drain_stream_counts_chunks_and_text() {
        let stream = chunks_stream(&["Hel", "lo", "!"], None);
        let (text, tokens) = drain_stream(stream).await;
        assert_eq!(text, "Hello!");
        assert_eq!(tokens, 3);

        let stream = chunks_stream(&["one", "drop", "never"], Some(1));
        let (text, tokens) = drain_stream(stream).await;
        assert_eq!(text, "onenever");
        assert_eq!(tokens, 2);
    }

    #[test]
    fn metering_format_report_prints_daily_table() {
        let rows = vec![ReportRow {
            day: "2026-12-23".to_owned(),
            task: "brain".to_owned(),
            provider: "openrouter".to_owned(),
            completions: 2,
            input_tokens: 1000,
            output_tokens: 500,
            cost_est: 0.0105,
        }];
        let table = format_report(&rows);
        assert!(table.starts_with("DAY"));
        assert!(table.contains("2026-12-23"));
        assert!(table.contains("brain"));
        assert!(table.contains("openrouter"));
        assert!(table.contains("0.010500"));
        assert!(format_report(&[]).contains("(no usage)"));
    }
}
