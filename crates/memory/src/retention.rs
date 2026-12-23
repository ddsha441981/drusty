//! Retention and orphan cleanup (T-059; ADR-009; security-privacy §4).
//!
//! One tenant-scoped transaction deletes rows past the retention window and
//! prunes orphans, then records the run in `retention_runs` so the Health API
//! can surface last-run time + counts:
//!
//! - transcripts and their calls with `started_at < now - days`
//! - `caller_history` rows with `ts < now - days` plus rows with a blank alias
//! - delivered `events_outbox` rows
//!
//! Raw text is never logged; the report holds only counts and the run time.

use jiff::Timestamp;
use ports::pii_vault::TenantId;
use sqlx::{PgPool, Row};

use crate::Error;

/// Default retention window in days for calls, transcripts and caller history.
pub const DEFAULT_RETENTION_DAYS: u32 = 30;
/// Seconds per day for cutoff arithmetic.
const SECONDS_PER_DAY: i64 = 86_400;

/// Counts from one retention/cleanup run (plus its reference time).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupReport {
    /// Timestamp the run was computed for.
    pub run_at: Timestamp,
    /// Calls deleted as past retention.
    pub calls_deleted: i64,
    /// Transcript rows deleted (transcripts of expired calls).
    pub transcripts_deleted: i64,
    /// `caller_history` rows deleted (expired or blank-alias orphans).
    pub history_deleted: i64,
    /// Delivered `events_outbox` rows deleted.
    pub outbox_deleted: i64,
}

fn deleted(rows: u64) -> i64 {
    i64::try_from(rows).unwrap_or(i64::MAX)
}

/// Runs retention + orphan cleanup for one tenant at reference time `now`,
/// records the run in `retention_runs` and returns the counts. `days` of 0 is
/// rejected with [`Error::InvalidRetentionDays`].
pub async fn enforce(
    pool: &PgPool,
    tenant: TenantId,
    days: u32,
    now: Timestamp,
) -> Result<CleanupReport, Error> {
    if days == 0 {
        return Err(Error::InvalidRetentionDays);
    }
    let cutoff_secs = now
        .as_second()
        .saturating_sub(i64::from(days).saturating_mul(SECONDS_PER_DAY));
    let cutoff = Timestamp::from_second(cutoff_secs).unwrap_or(Timestamp::UNIX_EPOCH);
    let cutoff_text = cutoff.to_string();
    let now_text = now.to_string();
    let tenant_uuid = tenant.as_uuid();

    let mut tx = pool.begin().await?;
    let transcripts_deleted = deleted(
        sqlx::query(
            "DELETE FROM transcripts \
             WHERE tenant_id = $1 \
               AND call_id IN ( \
                   SELECT id FROM calls WHERE tenant_id = $1 AND started_at < $2::timestamptz \
               )",
        )
        .bind(tenant_uuid)
        .bind(&cutoff_text)
        .execute(&mut *tx)
        .await?
        .rows_affected(),
    );
    let calls_deleted = deleted(
        sqlx::query("DELETE FROM calls WHERE tenant_id = $1 AND started_at < $2::timestamptz")
            .bind(tenant_uuid)
            .bind(&cutoff_text)
            .execute(&mut *tx)
            .await?
            .rows_affected(),
    );
    let history_deleted = deleted(
        sqlx::query(
            "DELETE FROM caller_history \
             WHERE tenant_id = $1 AND (ts < $2::timestamptz OR btrim(alias) = '')",
        )
        .bind(tenant_uuid)
        .bind(&cutoff_text)
        .execute(&mut *tx)
        .await?
        .rows_affected(),
    );
    let outbox_deleted = deleted(
        sqlx::query("DELETE FROM events_outbox WHERE tenant_id = $1 AND delivered = true")
            .bind(tenant_uuid)
            .execute(&mut *tx)
            .await?
            .rows_affected(),
    );
    sqlx::query(
        "INSERT INTO retention_runs \
         (tenant_id, run_at, calls_deleted, transcripts_deleted, history_deleted, outbox_deleted) \
         VALUES ($1, $2::timestamptz, $3, $4, $5, $6)",
    )
    .bind(tenant_uuid)
    .bind(&now_text)
    .bind(calls_deleted)
    .bind(transcripts_deleted)
    .bind(history_deleted)
    .bind(outbox_deleted)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(CleanupReport {
        run_at: now,
        calls_deleted,
        transcripts_deleted,
        history_deleted,
        outbox_deleted,
    })
}

/// Latest recorded retention run for a tenant, if any (Health API).
pub async fn latest_run(pool: &PgPool, tenant: TenantId) -> Result<Option<CleanupReport>, Error> {
    let row = sqlx::query(
        "SELECT run_at::text AS run_at, calls_deleted, transcripts_deleted, \
                history_deleted, outbox_deleted \
         FROM retention_runs WHERE tenant_id = $1 \
         ORDER BY run_at DESC, id DESC LIMIT 1",
    )
    .bind(tenant.as_uuid())
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let run_at_text: String = row.try_get("run_at")?;
    let run_at = run_at_text
        .parse::<Timestamp>()
        .map_err(|_| Error::InvalidStoredField("run_at"))?;
    Ok(Some(CleanupReport {
        run_at,
        calls_deleted: i64::from(row.try_get::<i32, _>("calls_deleted")?),
        transcripts_deleted: i64::from(row.try_get::<i32, _>("transcripts_deleted")?),
        history_deleted: i64::from(row.try_get::<i32, _>("history_deleted")?),
        outbox_deleted: i64::from(row.try_get::<i32, _>("outbox_deleted")?),
    }))
}
