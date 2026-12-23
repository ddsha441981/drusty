//! Inbound caller tokenization at call start (T-034; ADR-015).
//!
//! The signed webhook sees the provider `From` number once; it tokenizes the
//! number through the [`PiiVault`] into a `CALLER-n` alias, computes the
//! masked display form, and resolves an optional label from `contact_labels`.
//! Everything downstream (Twilio stream parameters, [`SessionContext`],
//! session app, logs) sees only [`CallerContext`] — alias + label + masked —
//! never the raw number.
//!
//! [`SessionContext`]: crate::media::SessionContext

use async_trait::async_trait;
use ports::pii_vault::{CallerAlias, Error as VaultError, Label, PiiVault, TenantId};
use sqlx::{PgPool, Row};
use uuid::Uuid;

/// Alias reserved for callers that could not be tokenized (vault absent or
/// unavailable, missing/invalid `From`). Vault aliases start at `CALLER-1`.
pub const UNKNOWN_ALIAS: &str = "CALLER-0";

/// Masked placeholder when no usable number is present at all.
pub const UNKNOWN_MASK: &str = "****";

/// Brain-visible caller identity: alias token, optional label, masked number.
///
/// Deliberately has no raw-number field; `Debug` output is safe to log/dump.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerContext {
    /// Tokenization alias (`CALLER-n`), the only caller id the brain sees.
    pub alias: CallerAlias,
    /// Contact label from `contact_labels` ("Bhai", "HR", …), when known.
    pub label: Option<Label>,
    /// Masked number (`98xxxx3210`) — never the raw digits.
    pub masked: String,
}

impl CallerContext {
    fn unknown(masked: String) -> Self {
        Self {
            alias: CallerAlias::new(UNKNOWN_ALIAS),
            label: None,
            masked,
        }
    }
}

/// Masks a phone number for display: keeps first two and last four digits and
/// x-fills the middle (`9876543210` → `98xxxx3210`). Under 10 digits → `****`.
pub fn masked_number(raw: &str) -> String {
    let digits: String = raw.chars().filter(char::is_ascii_digit).collect();
    let len = digits.len();
    if len < 10 {
        return UNKNOWN_MASK.to_owned();
    }
    let mut out = String::with_capacity(len);
    out.extend(digits.chars().take(2));
    out.push_str(&"x".repeat(len - 6));
    out.extend(digits.chars().skip(len - 4));
    out
}

/// Maps the tenant stream parameter to a vault tenant id (v1 seeded tenant).
pub fn tenant_for(tenant: &str) -> TenantId {
    if tenant == "personal" {
        return TenantId::new(Uuid::from_u128(1));
    }
    TenantId::new(Uuid::parse_str(tenant).unwrap_or_else(|_| Uuid::from_u128(1)))
}

/// Tenant-scoped lookup of caller labels from `contact_labels`.
#[async_trait]
pub trait ContactLabels: Send + Sync {
    /// Returns the label for an alias within a tenant, if one exists.
    async fn label_for(
        &self,
        tenant: TenantId,
        alias: &CallerAlias,
    ) -> Result<Option<Label>, VaultError>;
}

/// Postgres-backed label lookup over `contact_labels` (T-034).
pub struct PgLabels {
    pool: PgPool,
}

impl PgLabels {
    /// Creates a label lookup over the given pool.
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl ContactLabels for PgLabels {
    async fn label_for(
        &self,
        tenant: TenantId,
        alias: &CallerAlias,
    ) -> Result<Option<Label>, VaultError> {
        let row =
            sqlx::query("SELECT label FROM contact_labels WHERE tenant_id = $1 AND alias = $2")
                .bind(tenant.as_uuid())
                .bind(alias.as_str())
                .fetch_optional(&self.pool)
                .await
                .map_err(|err| VaultError::Storage(Box::new(err)))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let label: String = row
            .try_get("label")
            .map_err(|err| VaultError::Storage(Box::new(err)))?;
        Ok(Some(Label::new(label)))
    }
}

/// In-memory label lookup for tests and vault-less local runs.
#[derive(Default)]
pub struct MemoryLabels {
    entries: std::sync::Mutex<std::collections::HashMap<(Uuid, String), String>>,
}

impl MemoryLabels {
    /// Creates an empty label lookup.
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds a label for a tenant + alias (test helper).
    pub fn insert(&self, tenant: TenantId, alias: &CallerAlias, label: &str) {
        let mut entries = match self.entries.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        entries.insert(
            (tenant.as_uuid(), alias.as_str().to_owned()),
            label.to_owned(),
        );
    }
}

#[async_trait]
impl ContactLabels for MemoryLabels {
    async fn label_for(
        &self,
        tenant: TenantId,
        alias: &CallerAlias,
    ) -> Result<Option<Label>, VaultError> {
        let entries = match self.entries.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        Ok(entries
            .get(&(tenant.as_uuid(), alias.as_str().to_owned()))
            .map(|label| Label::new(label.clone())))
    }
}

/// Resolves the inbound caller for call start: vault tokenize → label lookup
/// → masked form. Never logs or returns the raw number; any failure falls
/// back to [`UNKNOWN_ALIAS`] so the call still proceeds (fail-safe, ADR-010).
pub async fn resolve_caller(
    tenant: TenantId,
    from: Option<&str>,
    vault: Option<&dyn PiiVault>,
    labels: &dyn ContactLabels,
) -> CallerContext {
    let Some(raw) = from.map(str::trim).filter(|value| !value.is_empty()) else {
        return CallerContext::unknown(UNKNOWN_MASK.to_owned());
    };
    let masked = masked_number(raw);
    let Some(vault) = vault else {
        tracing::warn!(
            event = "pii_vault_missing",
            "caller tokenization skipped; using unknown alias"
        );
        return CallerContext::unknown(masked);
    };
    let alias = match vault.tokenize(tenant, raw, None).await {
        Ok(alias) => alias,
        Err(err) => {
            tracing::warn!(
                event = "pii_tokenize_failed",
                error = %err,
                "caller tokenization failed; using unknown alias"
            );
            return CallerContext::unknown(masked);
        }
    };
    let label = match labels.label_for(tenant, &alias).await {
        Ok(label) => label,
        Err(err) => {
            tracing::warn!(
                event = "contact_label_lookup_failed",
                error = %err,
                "contact label lookup failed"
            );
            None
        }
    };
    CallerContext {
        alias,
        label,
        masked,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pii_guard::MemoryVault;

    struct FailingVault;

    #[async_trait]
    impl PiiVault for FailingVault {
        async fn tokenize(
            &self,
            _tenant: TenantId,
            _raw: &str,
            _label: Option<Label>,
        ) -> Result<CallerAlias, VaultError> {
            Err(VaultError::Storage(Box::new(std::io::Error::other(
                "db down",
            ))))
        }

        async fn resolve(
            &self,
            _tenant: TenantId,
            _alias: &CallerAlias,
        ) -> Result<String, VaultError> {
            Err(VaultError::UnknownAlias)
        }

        async fn scrub_text(&self, _tenant: TenantId, text: &str) -> Result<String, VaultError> {
            Ok(text.to_owned())
        }
    }

    fn tenant() -> TenantId {
        TenantId::new(Uuid::from_u128(1))
    }

    #[test]
    fn masked_number_keeps_first_two_and_last_four() {
        assert_eq!(masked_number("9876543210"), "98xxxx3210");
        assert_eq!(masked_number("+91 98765 43210"), "91xxxxxx3210");
        assert_eq!(masked_number("12345"), "****");
        assert_eq!(masked_number("anonymous"), "****");
    }

    #[tokio::test]
    async fn resolve_caller_tokenizes_and_resolves_label() {
        let vault = MemoryVault::new();
        let labels = MemoryLabels::new();
        labels.insert(tenant(), &CallerAlias::new("CALLER-1"), "Bhai");

        let ctx = resolve_caller(tenant(), Some("+919876543210"), Some(&vault), &labels).await;
        assert_eq!(ctx.alias, CallerAlias::new("CALLER-1"));
        assert_eq!(ctx.label.as_ref().map(Label::as_str), Some("Bhai"));
        assert_eq!(ctx.masked, "91xxxxxx3210");

        // Same caller again → same alias; no label seeded for a new number.
        let again = resolve_caller(tenant(), Some("+919876543210"), Some(&vault), &labels).await;
        assert_eq!(again, ctx);
        let other = resolve_caller(tenant(), Some("9876543210"), Some(&vault), &labels).await;
        assert_eq!(other.alias, CallerAlias::new("CALLER-2"));
        assert_eq!(other.label, None);
        assert_eq!(other.masked, "98xxxx3210");
    }

    #[tokio::test]
    async fn context_dump_never_contains_the_raw_number() {
        let vault = MemoryVault::new();
        let labels = MemoryLabels::new();
        let ctx = resolve_caller(tenant(), Some("+919876543210"), Some(&vault), &labels).await;
        let dump = format!("{ctx:?}");
        assert!(dump.contains("CALLER-1"), "dump: {dump}");
        assert!(dump.contains("91xxxxxx3210"), "dump: {dump}");
        assert!(!dump.contains("9876543210"), "raw leaked: {dump}");
        assert!(!dump.contains("+91"), "raw leaked: {dump}");
    }

    #[tokio::test]
    async fn failures_fall_back_to_unknown_alias_without_panicking() {
        let labels = MemoryLabels::new();
        let vault = MemoryVault::new();

        let missing_from = resolve_caller(tenant(), None, Some(&vault), &labels).await;
        assert_eq!(missing_from, CallerContext::unknown("****".to_owned()));

        let no_vault = resolve_caller(tenant(), Some("9876543210"), None, &labels).await;
        assert_eq!(no_vault.alias, CallerAlias::new(UNKNOWN_ALIAS));
        assert_eq!(no_vault.masked, "98xxxx3210");

        let invalid = resolve_caller(tenant(), Some("anonymous"), Some(&vault), &labels).await;
        assert_eq!(invalid.alias, CallerAlias::new(UNKNOWN_ALIAS));
        assert_eq!(invalid.masked, "****");

        let failing = FailingVault;
        let down = resolve_caller(tenant(), Some("9876543210"), Some(&failing), &labels).await;
        assert_eq!(down.alias, CallerAlias::new(UNKNOWN_ALIAS));
        assert_eq!(down.masked, "98xxxx3210");
        let dump = format!("{down:?}");
        assert!(!dump.contains("9876543210"), "raw leaked: {dump}");
    }
}
