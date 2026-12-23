//! Alias-based contact label repository and deterministic number-first lookup
//! (T-042; ADR-015, ADR-016).
//!
//! `contact_labels` rows only ever hold vault aliases (`CALLER-n`), never raw
//! phone numbers. [`LabelStore::lookup`] resolves a label and effective mode
//! before any speech classifier: an explicit `pinned_mode` wins, otherwise a
//! case-insensitive label mapping (`family`, `friend`, `hr`/`interview`, …)
//! decides the mode deterministically. Unknown labels still return the label
//! with `mode: None`; unknown aliases return `None`.

use ports::pii_vault::TenantId;
use serde::Serialize;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};

use crate::Error;

/// Maximum accepted contact label length (characters).
pub const MAX_LABEL_CHARS: usize = 64;

/// Maximum accepted pinned mode slug length (characters; matches T-039 modes).
pub const MAX_PINNED_MODE_CHARS: usize = 32;

/// One contact label row (alias-based; safe to serialize — no raw numbers).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContactLabel {
    /// Vault alias token (`CALLER-n`).
    pub alias: String,
    /// Human label ("Family", "Friend", "HR", …).
    pub label: String,
    /// Optional pinned mode config name; `None` falls back to label mapping.
    pub pinned_mode: Option<String>,
    /// Blacklist intent (spam-marked contact; T-072).
    pub blocked: bool,
}

impl ContactLabel {
    /// Creates and validates a contact label. Label and pinned-mode values are
    /// trimmed; aliases must be `CALLER-<digits>`, labels must be non-empty,
    /// under [`MAX_LABEL_CHARS`] and free of raw phone-number digit runs, and
    /// pinned modes must be valid mode config slugs.
    pub fn new(
        alias: impl Into<String>,
        label: impl Into<String>,
        pinned_mode: Option<&str>,
    ) -> Result<Self, Error> {
        let alias = alias.into().trim().to_owned();
        let label = label.into().trim().to_owned();
        let pinned_mode = pinned_mode.map(|mode| mode.trim().to_owned());
        validate_alias(&alias)?;
        validate_label(&label)?;
        if let Some(mode) = &pinned_mode {
            validate_pinned_mode(mode)?;
        }
        Ok(Self {
            alias,
            label,
            pinned_mode,
            blocked: false,
        })
    }

    /// Sets the blacklist intent flag (T-072 spam marks).
    pub fn with_blocked(mut self, blocked: bool) -> Self {
        self.blocked = blocked;
        self
    }

    /// Re-validates this label (and normalizes trimmed fields), keeping the
    /// blacklist intent flag.
    pub fn validated(&self) -> Result<Self, Error> {
        Ok(Self::new(
            self.alias.clone(),
            self.label.clone(),
            self.pinned_mode.as_deref(),
        )?
        .with_blocked(self.blocked))
    }
}

/// Deterministic number-first lookup result: label plus effective mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LabelLookup {
    /// Vault alias token (`CALLER-n`).
    pub alias: String,
    /// Stored human label.
    pub label: String,
    /// Explicit pinned mode from the contact row, if any.
    pub pinned_mode: Option<String>,
    /// Blacklist intent (spam-marked contact; T-072).
    pub blocked: bool,
    /// Effective mode: pinned mode, else deterministic label mapping, else `None`.
    pub mode: Option<String>,
}

/// Case-insensitive deterministic label → mode name mapping (ADR-016).
///
/// Covers the common contact labels plus canonical mode config names; unknown
/// labels return `None` and are left for the speech classifier fallback.
pub fn mode_for_label(label: &str) -> Option<&'static str> {
    match label.trim().to_ascii_lowercase().as_str() {
        "normal" => Some("normal"),
        "anonymous" => Some("anonymous"),
        "interview" | "hr" => Some("interview"),
        "family" => Some("family"),
        "friend" => Some("friend"),
        "girlfriend" => Some("girlfriend"),
        "other" => Some("other"),
        "spam" => Some("spam"),
        _ => None,
    }
}

/// Postgres-backed CRUD and lookup service over `contact_labels`.
pub struct LabelStore {
    pool: PgPool,
}

impl LabelStore {
    /// Creates a label store over the given pool.
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Inserts or updates the label row keyed by `(tenant_id, alias)`.
    pub async fn upsert(
        &self,
        tenant: TenantId,
        entry: &ContactLabel,
    ) -> Result<ContactLabel, Error> {
        let entry = entry.validated()?;
        let row = sqlx::query(
            "INSERT INTO contact_labels (tenant_id, alias, label, pinned_mode, blocked) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (tenant_id, alias) DO UPDATE \
             SET label = EXCLUDED.label, pinned_mode = EXCLUDED.pinned_mode, \
                 blocked = EXCLUDED.blocked \
             RETURNING alias, label, pinned_mode, blocked",
        )
        .bind(tenant.as_uuid())
        .bind(entry.alias.as_str())
        .bind(entry.label.as_str())
        .bind(entry.pinned_mode.as_deref())
        .bind(entry.blocked)
        .fetch_one(&self.pool)
        .await?;
        label_from_row(&row)
    }

    /// Fetches one contact label by tenant + alias.
    pub async fn get(&self, tenant: TenantId, alias: &str) -> Result<Option<ContactLabel>, Error> {
        validate_alias(alias)?;
        let row = sqlx::query(
            "SELECT alias, label, pinned_mode, blocked FROM contact_labels \
             WHERE tenant_id = $1 AND alias = $2",
        )
        .bind(tenant.as_uuid())
        .bind(alias)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(label_from_row).transpose()
    }

    /// Lists all contact labels for a tenant in alias order.
    pub async fn list(&self, tenant: TenantId) -> Result<Vec<ContactLabel>, Error> {
        let rows = sqlx::query(
            "SELECT alias, label, pinned_mode, blocked FROM contact_labels \
             WHERE tenant_id = $1 ORDER BY alias ASC",
        )
        .bind(tenant.as_uuid())
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(label_from_row).collect()
    }

    /// Deletes one contact label by alias; returns whether a row was removed.
    pub async fn delete(&self, tenant: TenantId, alias: &str) -> Result<bool, Error> {
        validate_alias(alias)?;
        let result = sqlx::query("DELETE FROM contact_labels WHERE tenant_id = $1 AND alias = $2")
            .bind(tenant.as_uuid())
            .bind(alias)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Deterministic number-first lookup by alias: returns label + effective
    /// mode (`pinned_mode` wins; otherwise label mapping). Returns `None` when
    /// the alias has no row.
    pub async fn lookup(
        &self,
        tenant: TenantId,
        alias: &str,
    ) -> Result<Option<LabelLookup>, Error> {
        let Some(entry) = self.get(tenant, alias).await? else {
            return Ok(None);
        };
        let mode = entry
            .pinned_mode
            .clone()
            .or_else(|| mode_for_label(&entry.label).map(str::to_owned));
        Ok(Some(LabelLookup {
            alias: entry.alias,
            label: entry.label,
            pinned_mode: entry.pinned_mode,
            blocked: entry.blocked,
            mode,
        }))
    }

    /// Import stub for the companion app contact-sync path (T-072): validates
    /// every alias-only entry before writing, then upserts all rows in one
    /// transaction (all-or-nothing). Returns the number of entries applied.
    pub async fn import_aliases(
        &self,
        tenant: TenantId,
        entries: &[ContactLabel],
    ) -> Result<usize, Error> {
        let mut validated = Vec::with_capacity(entries.len());
        for entry in entries {
            validated.push(entry.validated()?);
        }
        if validated.is_empty() {
            return Ok(0);
        }
        let mut tx = self.pool.begin().await?;
        for entry in &validated {
            sqlx::query(
                "INSERT INTO contact_labels (tenant_id, alias, label, pinned_mode, blocked) \
                 VALUES ($1, $2, $3, $4, $5) \
                 ON CONFLICT (tenant_id, alias) DO UPDATE \
                 SET label = EXCLUDED.label, pinned_mode = EXCLUDED.pinned_mode, \
                     blocked = EXCLUDED.blocked",
            )
            .bind(tenant.as_uuid())
            .bind(entry.alias.as_str())
            .bind(entry.label.as_str())
            .bind(entry.pinned_mode.as_deref())
            .bind(entry.blocked)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(validated.len())
    }
}

fn label_from_row(row: &PgRow) -> Result<ContactLabel, Error> {
    let alias: String = row.try_get("alias")?;
    let label: String = row.try_get("label")?;
    let pinned_mode: Option<String> = row.try_get("pinned_mode")?;
    let blocked: bool = row.try_get("blocked")?;
    Ok(ContactLabel::new(alias, label, pinned_mode.as_deref())?.with_blocked(blocked))
}

pub(crate) fn validate_alias(alias: &str) -> Result<(), Error> {
    let Some(digits) = alias.strip_prefix("CALLER-") else {
        return Err(Error::InvalidAlias);
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::InvalidAlias);
    }
    Ok(())
}

fn validate_label(label: &str) -> Result<(), Error> {
    if label.trim().is_empty() {
        return Err(Error::EmptyLabel);
    }
    if label.chars().count() > MAX_LABEL_CHARS {
        return Err(Error::LabelTooLong);
    }
    if crate::has_raw_digit_run(label) {
        return Err(Error::RawNumberRejected);
    }
    Ok(())
}

fn validate_pinned_mode(mode: &str) -> Result<(), Error> {
    if mode.is_empty() || mode.chars().count() > MAX_PINNED_MODE_CHARS {
        return Err(Error::InvalidPinnedMode);
    }
    if crate::has_raw_digit_run(mode) {
        return Err(Error::RawNumberRejected);
    }
    let mut chars = mode.chars();
    let Some(first) = chars.next() else {
        return Err(Error::InvalidPinnedMode);
    };
    if !first.is_ascii_lowercase() {
        return Err(Error::InvalidPinnedMode);
    }
    if !chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-') {
        return Err(Error::InvalidPinnedMode);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_validation_rejects_bad_aliases_labels_and_pins() {
        assert!(ContactLabel::new("CALLER-1", "Family", None).is_ok());
        assert!(ContactLabel::new("  CALLER-42 ", "  Family  ", Some(" friend ")).is_ok());
        for bad_alias in [
            "9876543210",
            "+919876543210",
            "CALLER-",
            "CALLER-1a",
            "caller-1",
            "CALLER-1-2",
            "OWNER",
        ] {
            assert!(
                matches!(
                    ContactLabel::new(bad_alias, "Family", None),
                    Err(Error::InvalidAlias)
                ),
                "expected InvalidAlias for {bad_alias}"
            );
        }
        assert!(matches!(
            ContactLabel::new("CALLER-1", "   ", None),
            Err(Error::EmptyLabel)
        ));
        assert!(matches!(
            ContactLabel::new("CALLER-1", "9876543210", None),
            Err(Error::RawNumberRejected)
        ));
        assert!(matches!(
            ContactLabel::new("CALLER-1", "+91 98765 43210", None),
            Err(Error::RawNumberRejected)
        ));
        let long = "x".repeat(MAX_LABEL_CHARS + 1);
        assert!(matches!(
            ContactLabel::new("CALLER-1", long, None),
            Err(Error::LabelTooLong)
        ));
        for bad_pin in [
            "",
            "Bad Mode",
            "UPPER",
            "1mode",
            "mode with space",
            "a1234567890",
        ] {
            assert!(
                ContactLabel::new("CALLER-1", "Family", Some(bad_pin)).is_err(),
                "expected pinned mode rejection for {bad_pin}"
            );
        }
        assert!(ContactLabel::new("CALLER-1", "Family", Some("custom-mode")).is_ok());
    }

    #[test]
    fn labels_deterministic_mapping_handles_family_friend_hr_and_unknown() {
        assert_eq!(mode_for_label("Family"), Some("family"));
        assert_eq!(mode_for_label("  FAMILY "), Some("family"));
        assert_eq!(mode_for_label("Friend"), Some("friend"));
        assert_eq!(mode_for_label("girlfriend"), Some("girlfriend"));
        assert_eq!(mode_for_label("HR"), Some("interview"));
        assert_eq!(mode_for_label("interview"), Some("interview"));
        assert_eq!(mode_for_label("anonymous"), Some("anonymous"));
        assert_eq!(mode_for_label("Spam"), Some("spam"));
        assert_eq!(mode_for_label("Bhai"), None);
        assert_eq!(mode_for_label(""), None);
    }

    #[test]
    fn labels_serialize_without_raw_number_fields() {
        let entry = match ContactLabel::new("CALLER-1", "Family", Some("family")) {
            Ok(entry) => entry,
            Err(_) => return,
        };
        let json = serde_json::to_string(&entry).unwrap_or_default();
        assert!(json.contains("CALLER-1"));
        assert!(json.contains("Family"));
        assert!(!json.contains("9876543210"));
    }
}
