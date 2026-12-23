//! Per-call thumbs feedback and per-mode outcome stats (T-058; ADR-016).
//!
//! One rating row per `(tenant, call)` in `call_feedback`, keyed by the
//! call's `mode` and the mode config's prompt version (computed in `policy`)
//! so stats reset when a prompt changes. Re-rating a call upserts the row.

use serde::{Deserialize, Serialize};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use ports::pii_vault::TenantId;

use crate::Error;

/// Basis-point denominator (100% = 10 000 bps).
pub const MAX_UP_RATE_BPS: u32 = 10_000;

/// Owner thumbs rating for a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Rating {
    /// 👍 good call.
    Up,
    /// 👎 bad call.
    Down,
}

impl Rating {
    /// Wire and database value (`up` / `down`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
        }
    }

    /// Parses `up` / `down` (exact, case-sensitive).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            _ => None,
        }
    }
}

/// Stored feedback row returned from [`save_rating`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StoredRating {
    /// Rated call id.
    pub call_id: Uuid,
    /// Call's mode config slug.
    pub mode: String,
    /// Prompt version key the rating is filed under.
    pub prompt_version: String,
    /// Rating value.
    pub rating: Rating,
}

/// Outcome counts for one `(mode, prompt_version)` bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModeOutcome {
    /// Mode config slug.
    pub mode: String,
    /// Prompt version key.
    pub prompt_version: String,
    /// Thumbs-up count.
    pub up: u64,
    /// Thumbs-down count.
    pub down: u64,
    /// `up + down`.
    pub total: u64,
    /// Up share in basis points (10 000 = 100%; 0 when `total == 0`),
    /// rounded half-up.
    pub up_rate_bps: u32,
}

impl ModeOutcome {
    /// Builds an outcome bucket, computing `total` and `up_rate_bps`.
    pub fn new(mode: String, prompt_version: String, up: u64, down: u64) -> Self {
        let total = up.saturating_add(down);
        let up_rate_bps = up
            .saturating_mul(u64::from(MAX_UP_RATE_BPS))
            .saturating_add(total / 2)
            .checked_div(total)
            .map_or(0, |rounded| {
                u32::try_from(rounded).unwrap_or(MAX_UP_RATE_BPS)
            });
        Self {
            mode,
            prompt_version,
            up,
            down,
            total,
            up_rate_bps,
        }
    }
}

/// One month's feedback counts (rollup of all modes/versions).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MonthlyOutcome {
    /// Calendar month (`YYYY-MM`, UTC).
    pub month: String,
    /// Thumbs-up count.
    pub up: u64,
    /// Thumbs-down count.
    pub down: u64,
    /// `up + down`.
    pub total: u64,
}

impl MonthlyOutcome {
    /// Builds a monthly bucket, computing `total`.
    pub fn new(month: String, up: u64, down: u64) -> Self {
        Self {
            month,
            up,
            down,
            total: up.saturating_add(down),
        }
    }
}

/// Full feedback stats payload: per-mode/version buckets + monthly rollup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutcomeStats {
    /// Per `(mode, prompt_version)` outcome buckets, sorted by mode then
    /// version.
    pub modes: Vec<ModeOutcome>,
    /// Monthly rollup, sorted oldest first.
    pub monthly: Vec<MonthlyOutcome>,
}

/// Upserts the owner's rating for a call. The call must exist for the
/// tenant (otherwise [`Error::CallNotFound`]); the stored `mode` is taken
/// from the `calls` row, `prompt_version` from the caller (policy hash).
pub async fn save_rating(
    pool: &PgPool,
    tenant: TenantId,
    call_id: Uuid,
    prompt_version: &str,
    rating: Rating,
) -> Result<StoredRating, Error> {
    let row = sqlx::query(
        "INSERT INTO call_feedback (tenant_id, call_id, mode, prompt_version, rating) \
         SELECT c.tenant_id, c.id, c.mode, $3, $4 \
         FROM calls c WHERE c.id = $2 AND c.tenant_id = $1 \
         ON CONFLICT (tenant_id, call_id) DO UPDATE \
         SET rating = EXCLUDED.rating, mode = EXCLUDED.mode, \
             prompt_version = EXCLUDED.prompt_version, updated_at = now() \
         RETURNING call_id, mode, prompt_version, rating",
    )
    .bind(tenant.as_uuid())
    .bind(call_id)
    .bind(prompt_version)
    .bind(rating.as_str())
    .fetch_optional(pool)
    .await?;
    match row {
        Some(row) => stored_from_row(&row),
        None => Err(Error::CallNotFound),
    }
}

fn stored_from_row(row: &PgRow) -> Result<StoredRating, Error> {
    let rating_raw: String = row.try_get("rating")?;
    let rating = Rating::parse(&rating_raw).ok_or(Error::InvalidStoredField("rating"))?;
    Ok(StoredRating {
        call_id: row.try_get("call_id")?,
        mode: row.try_get("mode")?,
        prompt_version: row.try_get("prompt_version")?,
        rating,
    })
}

fn count_from_row(row: &PgRow, column: &'static str) -> Result<u64, Error> {
    let raw: i64 = row.try_get(column)?;
    u64::try_from(raw).map_err(|_| Error::InvalidStoredField(column))
}

/// Computes per-`(mode, prompt_version)` outcome buckets and the monthly
/// rollup for a tenant.
pub async fn outcome_stats(pool: &PgPool, tenant: TenantId) -> Result<OutcomeStats, Error> {
    let mode_rows = sqlx::query(
        "SELECT mode, prompt_version, \
                COUNT(*) FILTER (WHERE rating = 'up') AS up, \
                COUNT(*) FILTER (WHERE rating = 'down') AS down \
         FROM call_feedback WHERE tenant_id = $1 \
         GROUP BY mode, prompt_version ORDER BY mode ASC, prompt_version ASC",
    )
    .bind(tenant.as_uuid())
    .fetch_all(pool)
    .await?;
    let mut modes = Vec::with_capacity(mode_rows.len());
    for row in &mode_rows {
        modes.push(ModeOutcome::new(
            row.try_get("mode")?,
            row.try_get("prompt_version")?,
            count_from_row(row, "up")?,
            count_from_row(row, "down")?,
        ));
    }

    let month_rows = sqlx::query(
        "SELECT to_char(date_trunc('month', created_at AT TIME ZONE 'UTC'), 'YYYY-MM') AS month, \
                COUNT(*) FILTER (WHERE rating = 'up') AS up, \
                COUNT(*) FILTER (WHERE rating = 'down') AS down \
         FROM call_feedback WHERE tenant_id = $1 \
         GROUP BY 1 ORDER BY 1 ASC",
    )
    .bind(tenant.as_uuid())
    .fetch_all(pool)
    .await?;
    let mut monthly = Vec::with_capacity(month_rows.len());
    for row in &month_rows {
        monthly.push(MonthlyOutcome::new(
            row.try_get("month")?,
            count_from_row(row, "up")?,
            count_from_row(row, "down")?,
        ));
    }
    Ok(OutcomeStats { modes, monthly })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rating_wire_roundtrip() {
        assert_eq!(Rating::parse("up"), Some(Rating::Up));
        assert_eq!(Rating::parse("down"), Some(Rating::Down));
        assert_eq!(Rating::parse("UP"), None);
        assert_eq!(Rating::parse(""), None);
        assert_eq!(Rating::Up.as_str(), "up");
        assert_eq!(Rating::Down.as_str(), "down");
        assert_eq!(
            serde_json::to_string(&Rating::Up).unwrap_or_default(),
            "\"up\""
        );
        let parsed: Rating = serde_json::from_str("\"down\"").unwrap_or(Rating::Up);
        assert_eq!(parsed, Rating::Down);
    }

    #[test]
    fn outcome_stats_math_is_half_up_in_basis_points() {
        let empty = ModeOutcome::new("normal".to_owned(), "v1".to_owned(), 0, 0);
        assert_eq!(empty.total, 0);
        assert_eq!(empty.up_rate_bps, 0);

        let all_up = ModeOutcome::new("normal".to_owned(), "v1".to_owned(), 3, 0);
        assert_eq!(all_up.total, 3);
        assert_eq!(all_up.up_rate_bps, 10_000);

        let all_down = ModeOutcome::new("normal".to_owned(), "v1".to_owned(), 0, 4);
        assert_eq!(all_down.total, 4);
        assert_eq!(all_down.up_rate_bps, 0);

        let half = ModeOutcome::new("normal".to_owned(), "v1".to_owned(), 1, 1);
        assert_eq!(half.up_rate_bps, 5_000);

        let one_third = ModeOutcome::new("normal".to_owned(), "v1".to_owned(), 1, 2);
        assert_eq!(one_third.total, 3);
        assert_eq!(one_third.up_rate_bps, 3_333);

        let two_thirds = ModeOutcome::new("normal".to_owned(), "v1".to_owned(), 2, 1);
        assert_eq!(two_thirds.up_rate_bps, 6_667);

        // Rounding is half-up: 1/15 = 6.666…% → 667 bps; 1/16 = 625 bps;
        // 1/32 = 3.125% → 313 bps.
        assert_eq!(
            ModeOutcome::new("normal".to_owned(), "v1".to_owned(), 1, 14).up_rate_bps,
            667
        );
        assert_eq!(
            ModeOutcome::new("normal".to_owned(), "v1".to_owned(), 1, 15).up_rate_bps,
            625
        );
        assert_eq!(
            ModeOutcome::new("normal".to_owned(), "v1".to_owned(), 1, 31).up_rate_bps,
            313
        );

        let month = MonthlyOutcome::new("2026-12".to_owned(), 2, 3);
        assert_eq!(month.total, 5);
    }
}
