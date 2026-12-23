//! Postgres-backed tokenization vault over `pii_map` (T-033; ADR-015).
//!
//! Every query is scoped by `tenant_id`. Real numbers are stored only as
//! AES-256-GCM blobs in `enc_real`; the alias column holds `CALLER-n` tokens.

use async_trait::async_trait;
use ports::pii_vault::{CallerAlias, Error, Label, PiiVault, TenantId};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};

use crate::crypto::MasterKey;
use crate::scrub::Scrubber;
use crate::RawNumber;

/// Tenant-scoped PII vault stored in `pii_map` with encrypted real numbers.
pub struct Vault {
    pool: PgPool,
    master: MasterKey,
    scrubber: Scrubber,
}

impl Vault {
    /// Creates a vault over the given pool and master key.
    pub fn new(pool: PgPool, master: MasterKey) -> Self {
        Self {
            pool,
            master,
            scrubber: Scrubber::new(),
        }
    }

    /// Creates a vault whose scrubber also masks the owner's own number.
    pub fn with_owner(pool: PgPool, master: MasterKey, owner: Option<&str>) -> Self {
        Self {
            pool,
            master,
            scrubber: Scrubber::new().with_owner(owner),
        }
    }
}

fn storage(err: sqlx::Error) -> Error {
    Error::Storage(Box::new(err))
}

#[async_trait]
impl PiiVault for Vault {
    async fn tokenize(
        &self,
        tenant: TenantId,
        raw: &str,
        _label: Option<Label>,
    ) -> Result<CallerAlias, Error> {
        let raw = RawNumber::parse(raw)?;
        // ponytail: linear decrypt scan for idempotency; add a keyed hash column
        // when pii_map grows past a few hundred rows per tenant.
        let rows: Vec<PgRow> = sqlx::query(
            "SELECT alias, enc_real FROM pii_map WHERE tenant_id = $1 AND kind = 'number'",
        )
        .bind(tenant.as_uuid())
        .fetch_all(&self.pool)
        .await
        .map_err(storage)?;
        let mut next: u64 = 1;
        for row in &rows {
            let alias: String = row.try_get("alias").map_err(storage)?;
            let enc: Vec<u8> = row.try_get("enc_real").map_err(storage)?;
            if let Ok(plain) = self.master.decrypt(&enc) {
                if plain.as_str() == raw.as_str() {
                    return Ok(CallerAlias::new(alias));
                }
            }
            if let Some(n) = alias
                .strip_prefix("CALLER-")
                .and_then(|suffix| suffix.parse::<u64>().ok())
            {
                next = next.max(n + 1);
            }
        }
        let candidate = format!("CALLER-{next}");
        let blob = self.master.encrypt(raw.as_str())?;
        sqlx::query(
            "INSERT INTO pii_map (tenant_id, alias, enc_real, kind) VALUES ($1, $2, $3, 'number')",
        )
        .bind(tenant.as_uuid())
        .bind(&candidate)
        .bind(&blob)
        .execute(&self.pool)
        .await
        .map_err(storage)?;
        Ok(CallerAlias::new(candidate))
    }

    async fn resolve(&self, tenant: TenantId, alias: &CallerAlias) -> Result<String, Error> {
        let row: Option<PgRow> = sqlx::query(
            "SELECT enc_real FROM pii_map \
             WHERE tenant_id = $1 AND alias = $2 AND kind = 'number'",
        )
        .bind(tenant.as_uuid())
        .bind(alias.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(storage)?;
        let row = row.ok_or(Error::UnknownAlias)?;
        let enc: Vec<u8> = row.try_get("enc_real").map_err(storage)?;
        let plain = self.master.decrypt(&enc)?;
        Ok(plain.to_string())
    }

    async fn scrub_text(&self, _tenant: TenantId, text: &str) -> Result<String, Error> {
        Ok(self.scrubber.scrub(text))
    }
}
