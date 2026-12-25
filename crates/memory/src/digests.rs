//! Daily aggregation queries backing the consolidated digest push (T-057).
//!
//! [`daily_stats`] sums the tenant's calls whose `started_at` falls inside a
//! caller-supplied instant window (the tenant-local day window computed by
//! `policy::local_day_window`): counts by mode, counts by captured reason
//! category (T-056) and the notable/urgent calls (scrubbed summary + action
//! items only).

use std::collections::BTreeMap;

use jiff::Timestamp;
use ports::pii_vault::TenantId;
use serde::Serialize;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};

use crate::Error;

/// Minimum `urgency_max` for a call to be featured as notable.
pub const NOTABLE_URGENCY: i32 = 2;
/// Maximum notable calls included in one daily digest.
pub const MAX_NOTABLE_CALLS: usize = 10;

/// One urgent call featured in the daily digest (scrubbed fields only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NotableCall {
    /// Caller alias token (`CALLER-n`).
    pub alias: String,
    /// Mode config slug.
    pub mode: String,
    /// Highest urgency value stored on the call (2 medium, 3 high).
    pub urgency_max: i32,
    /// Post-call summary, when the summary job already ran.
    pub summary: Option<String>,
    /// Action items stored with the summary.
    pub action_items: Vec<String>,
}

/// Aggregated call counts for one tenant-local day window.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct DailyStats {
    /// Total calls started in the window.
    pub total_calls: u64,
    /// Call counts by mode config slug.
    pub by_mode: BTreeMap<String, u64>,
    /// Call counts by captured reason (calls without a reason excluded).
    pub by_reason: BTreeMap<String, u64>,
    /// Urgent calls (`urgency_max >= NOTABLE_URGENCY`), oldest first.
    pub notable: Vec<NotableCall>,
}

fn count_from_row(row: &PgRow, column: &'static str) -> Result<u64, Error> {
    let raw: i64 = row.try_get(column)?;
    u64::try_from(raw).map_err(|_| Error::InvalidStoredField(column))
}

/// Aggregates the tenant's calls started inside `[start, end)`.
pub async fn daily_stats(
    pool: &PgPool,
    tenant: TenantId,
    start: Timestamp,
    end: Timestamp,
) -> Result<DailyStats, Error> {
    let start_text = start.to_string();
    let end_text = end.to_string();

    let mode_rows = sqlx::query(
        "SELECT mode, COUNT(*) AS n FROM calls \
         WHERE tenant_id = $1 AND started_at >= $2::timestamptz \
           AND started_at < $3::timestamptz \
         GROUP BY mode ORDER BY mode ASC",
    )
    .bind(tenant.as_uuid())
    .bind(&start_text)
    .bind(&end_text)
    .fetch_all(pool)
    .await?;
    let mut by_mode = BTreeMap::new();
    for row in &mode_rows {
        by_mode.insert(row.try_get("mode")?, count_from_row(row, "n")?);
    }
    let total_calls = by_mode.values().copied().sum();

    let reason_rows = sqlx::query(
        "SELECT reason, COUNT(*) AS n FROM calls \
         WHERE tenant_id = $1 AND started_at >= $2::timestamptz \
           AND started_at < $3::timestamptz \
           AND reason IS NOT NULL AND btrim(reason) <> '' \
         GROUP BY reason ORDER BY reason ASC",
    )
    .bind(tenant.as_uuid())
    .bind(&start_text)
    .bind(&end_text)
    .fetch_all(pool)
    .await?;
    let mut by_reason = BTreeMap::new();
    for row in &reason_rows {
        by_reason.insert(row.try_get("reason")?, count_from_row(row, "n")?);
    }

    let limit = i64::try_from(MAX_NOTABLE_CALLS).unwrap_or(i64::MAX);
    let notable_rows = sqlx::query(
        "SELECT alias, mode, urgency_max, summary, action_items::text AS action_items \
         FROM calls WHERE tenant_id = $1 AND started_at >= $2::timestamptz \
           AND started_at < $3::timestamptz AND urgency_max >= $4 \
         ORDER BY started_at ASC, id ASC LIMIT $5",
    )
    .bind(tenant.as_uuid())
    .bind(&start_text)
    .bind(&end_text)
    .bind(NOTABLE_URGENCY)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let mut notable = Vec::with_capacity(notable_rows.len());
    for row in &notable_rows {
        let action_text: String = row.try_get("action_items")?;
        let action_items: Vec<String> = serde_json::from_str(&action_text)
            .map_err(|_| Error::InvalidStoredField("action_items"))?;
        notable.push(NotableCall {
            alias: row.try_get("alias")?,
            mode: row.try_get("mode")?,
            urgency_max: row.try_get("urgency_max")?,
            summary: row.try_get("summary")?,
            action_items,
        });
    }

    Ok(DailyStats {
        total_calls,
        by_mode,
        by_reason,
        notable,
    })
}
