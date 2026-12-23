//! PII vault port (T-033; ADR-015): tokenization, resolution and text scrubbing.
//!
//! The brain-facing path only ever handles [`CallerAlias`] tokens and scrubbed
//! text. Resolving an alias back to the raw number is reserved for the action
//! layer (dial/transfer). The raw-number newtype stays crate-private inside
//! `pii-guard`, so this port passes raw numbers as `&str` / `String` at the
//! boundary instead of naming that type.

use std::fmt;

use async_trait::async_trait;
use uuid::Uuid;

/// Tenant identifier for vault scoping; every row is isolated per tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TenantId(Uuid);

impl TenantId {
    /// Wraps a tenant UUID.
    pub fn new(id: Uuid) -> Self {
        Self(id)
    }

    /// Returns the underlying UUID.
    pub fn as_uuid(&self) -> Uuid {
        self.0
    }
}

impl fmt::Display for TenantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// Token shown to the LLM in place of a real caller number (`CALLER-n`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CallerAlias(String);

impl CallerAlias {
    /// Wraps an alias token.
    pub fn new(alias: impl Into<String>) -> Self {
        Self(alias.into())
    }

    /// Borrows the alias token as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CallerAlias {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Human label for a caller ("Bhai", "HR", …); optional on tokenization.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Label(String);

impl Label {
    /// Wraps a caller label.
    pub fn new(label: impl Into<String>) -> Self {
        Self(label.into())
    }

    /// Borrows the label as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Typed vault errors; never carries raw numbers or key material.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Input was not a plausible phone number (10–15 digits, optional `+`).
    #[error("invalid raw number")]
    InvalidNumber,
    /// Alias does not exist for this tenant.
    #[error("unknown caller alias")]
    UnknownAlias,
    /// `MASTER_KEY` is missing, not base64, or not 32 bytes.
    #[error("vault master key missing or invalid")]
    InvalidMasterKey,
    /// Encryption failed.
    #[error("vault encryption failed")]
    Encrypt,
    /// Ciphertext was tampered with, truncated, or the wrong master key.
    #[error("vault decryption failed")]
    Decrypt,
    /// Storage backend failure (message carries no PII).
    #[error("vault storage error")]
    Storage(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// Vault boundary: raw number → alias, alias → raw (action layer), text scrub.
#[async_trait]
pub trait PiiVault: Send + Sync {
    /// Tokens a raw phone number into a tenant-scoped alias (idempotent for the
    /// same number within a tenant). The optional label is accepted per the
    /// architecture contract; v1 stores it in `contact_labels` separately.
    async fn tokenize(
        &self,
        tenant: TenantId,
        raw: &str,
        label: Option<Label>,
    ) -> Result<CallerAlias, Error>;

    /// Resolves an alias back to the raw number string. Action layer only.
    async fn resolve(&self, tenant: TenantId, alias: &CallerAlias) -> Result<String, Error>;

    /// Scrubs raw phone-number sequences out of LLM-bound or stored text.
    async fn scrub_text(&self, tenant: TenantId, text: &str) -> Result<String, Error>;
}
