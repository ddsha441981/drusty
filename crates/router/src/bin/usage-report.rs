//! usage-report — nightly-friendly daily usage table (T-021).
//!
//! Reads `usage_log` for a tenant (default: personal tenant) and prints the
//! aggregated by-day / task / provider table. Usage:
//! `DATABASE_URL=... cargo run --bin usage-report -- [--tenant <uuid>]`

use std::io::Write as _;

use router::metering::{format_report, report};
use sqlx::PgPool;
use uuid::Uuid;

const PERSONAL_TENANT: &str = "00000000-0000-0000-0000-000000000001";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut tenant = Uuid::parse_str(PERSONAL_TENANT)?;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--tenant" {
            let Some(value) = args.next() else {
                return Err("--tenant requires a UUID".into());
            };
            tenant = Uuid::parse_str(&value)?;
        }
    }
    let database_url = std::env::var("DATABASE_URL")?;
    let pool = PgPool::connect(&database_url).await?;
    let rows = report(&pool, tenant).await?;
    let mut stdout = std::io::stdout().lock();
    write!(stdout, "{}", format_report(&rows))?;
    Ok(())
}
