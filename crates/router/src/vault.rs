//! Encrypted provider-key vault (T-016): AES-256-GCM at rest keyed by
//! `MASTER_KEY` (env, base64 of 32 bytes — `openssl rand -base64 32`).
//!
//! Stored blob layout: 12-byte random nonce followed by the AES-256-GCM
//! ciphertext+tag. Plaintext key material lives only in [`SecretKey`] /
//! [`MasterKey`], which zeroize on drop and never print. The browser/API view
//! is [`MaskedKey`]: metadata plus a `****last4` mask — never the secret.

use std::fmt;

use aes_gcm::aead::{rand_core::RngCore, Aead, OsRng};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use base64::Engine;
use serde::Serialize;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;
use zeroize::Zeroizing;

/// AES-256 key length in bytes.
const KEY_LEN: usize = 32;

/// AES-GCM nonce length in bytes.
const NONCE_LEN: usize = 12;

/// Typed vault errors; never carries key material.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `MASTER_KEY` is missing, not base64, or not 32 bytes.
    #[error("vault master key missing or invalid")]
    InvalidMasterKey,
    /// Encryption failed (should not happen for valid inputs).
    #[error("key encryption failed")]
    Encrypt,
    /// Ciphertext was tampered with, truncated, or the wrong master key.
    #[error("key decryption failed")]
    Decrypt,
    /// No key with that id exists for the tenant.
    #[error("key not found")]
    NotFound,
    /// Database error (message never includes key material).
    #[error("vault database error")]
    Db(#[from] sqlx::Error),
}

/// 256-bit vault master key loaded from `MASTER_KEY`; zeroized on drop.
pub struct MasterKey(Zeroizing<[u8; KEY_LEN]>);

impl MasterKey {
    /// Parses a base64-encoded 32-byte master key.
    pub fn from_base64(encoded: &str) -> Result<Self, Error> {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .map_err(|_| Error::InvalidMasterKey)?;
        let decoded = Zeroizing::new(decoded);
        let bytes: [u8; KEY_LEN] = decoded
            .as_slice()
            .try_into()
            .map_err(|_| Error::InvalidMasterKey)?;
        Ok(Self(Zeroizing::new(bytes)))
    }

    /// Reads `MASTER_KEY` from the environment and parses it.
    pub fn from_env() -> Result<Self, Error> {
        let raw = std::env::var("MASTER_KEY").map_err(|_| Error::InvalidMasterKey)?;
        Self::from_base64(&raw)
    }
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MasterKey(<redacted>)")
    }
}

/// Plaintext provider key material; zeroized on drop, redacted in Debug.
pub struct SecretKey(Zeroizing<String>);

impl SecretKey {
    /// Wraps a provider secret.
    pub fn new(secret: impl Into<String>) -> Self {
        Self(Zeroizing::new(secret.into()))
    }

    /// Borrows the secret for an outbound provider call.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey(<redacted>)")
    }
}

/// Browser-safe view of a stored key: metadata plus masked last-4 only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MaskedKey {
    /// Key row id.
    pub id: Uuid,
    /// Owning tenant.
    pub tenant_id: Uuid,
    /// Provider the key belongs to.
    pub provider_id: Uuid,
    /// Human label ("primary", "backup", …).
    pub label: String,
    /// Masked secret — `****` plus last four characters.
    pub masked: String,
    /// Whether the router may use this key.
    pub enabled: bool,
}

/// Browser-safe per-key health view: masked key metadata plus usage counters
/// and the rate-limit cooldown deadline (RFC 3339 text, if recorded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeyHealth {
    /// Masked key metadata (`****last4` only).
    #[serde(flatten)]
    pub key: MaskedKey,
    /// Successful provider calls made with this key.
    pub requests: i64,
    /// Failed provider calls attributed to this key.
    pub errors: i64,
    /// Cooldown deadline after a rate limit, if recorded.
    pub cooldown_until: Option<String>,
}

/// Masks a secret to `****last4` (or `****` when too short to reveal any).
pub fn mask_secret(secret: &str) -> String {
    let count = secret.chars().count();
    if count <= 4 {
        return "****".to_owned();
    }
    let tail: String = secret.chars().skip(count - 4).collect();
    format!("****{tail}")
}

fn cipher(master: &MasterKey) -> Aes256Gcm {
    // MasterKey is a fixed [u8; 32], so the key type always matches AES-256.
    let key = aes_gcm::Key::<Aes256Gcm>::from(*master.0);
    Aes256Gcm::new(&key)
}

fn encrypt(master: &MasterKey, plaintext: &str) -> Result<Vec<u8>, Error> {
    let cipher = cipher(master);
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), plaintext.as_bytes())
        .map_err(|_| Error::Encrypt)?;
    let mut blob = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    blob.extend_from_slice(&nonce);
    blob.extend_from_slice(&ciphertext);
    Ok(blob)
}

fn decrypt(master: &MasterKey, blob: &[u8]) -> Result<SecretKey, Error> {
    if blob.len() <= NONCE_LEN {
        return Err(Error::Decrypt);
    }
    let (nonce, ciphertext) = blob.split_at(NONCE_LEN);
    let cipher = cipher(master);
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(Nonce::from_slice(nonce), ciphertext)
            .map_err(|_| Error::Decrypt)?,
    );
    let text = std::str::from_utf8(&plaintext).map_err(|_| Error::Decrypt)?;
    Ok(SecretKey::new(text))
}

fn row_to_masked(master: &MasterKey, row: &PgRow) -> Result<MaskedKey, Error> {
    let key_enc: Vec<u8> = row.try_get("key_enc")?;
    let secret = decrypt(master, &key_enc)?;
    Ok(MaskedKey {
        id: row.try_get("id")?,
        tenant_id: row.try_get("tenant_id")?,
        provider_id: row.try_get("provider_id")?,
        label: row.try_get("label")?,
        masked: mask_secret(secret.expose()),
        enabled: row.try_get("enabled")?,
    })
}

/// Tenant-scoped CRUD over the `keys` table with envelope encryption.
pub struct KeyStore {
    pool: PgPool,
    master: MasterKey,
}

impl KeyStore {
    /// Creates a store over the given pool and master key.
    pub fn new(pool: PgPool, master: MasterKey) -> Self {
        Self { pool, master }
    }

    /// Encrypts and inserts a provider key; returns the masked view.
    pub async fn create(
        &self,
        tenant_id: Uuid,
        provider_id: Uuid,
        label: &str,
        secret: &SecretKey,
    ) -> Result<MaskedKey, Error> {
        let blob = encrypt(&self.master, secret.expose())?;
        let row = sqlx::query(
            "INSERT INTO keys (tenant_id, provider_id, key_enc, label) \
             VALUES ($1, $2, $3, $4) \
             RETURNING id, tenant_id, provider_id, label, enabled, key_enc",
        )
        .bind(tenant_id)
        .bind(provider_id)
        .bind(&blob)
        .bind(label)
        .fetch_one(&self.pool)
        .await?;
        row_to_masked(&self.master, &row)
    }

    /// Fetches one key's masked view.
    pub async fn get(&self, tenant_id: Uuid, id: Uuid) -> Result<MaskedKey, Error> {
        let row = sqlx::query(
            "SELECT id, tenant_id, provider_id, label, enabled, key_enc \
             FROM keys WHERE id = $1 AND tenant_id = $2",
        )
        .bind(id)
        .bind(tenant_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Error::NotFound)?;
        row_to_masked(&self.master, &row)
    }

    /// Lists a tenant's keys as masked views, ordered by label then id.
    pub async fn list(&self, tenant_id: Uuid) -> Result<Vec<MaskedKey>, Error> {
        let rows = sqlx::query(
            "SELECT id, tenant_id, provider_id, label, enabled, key_enc \
             FROM keys WHERE tenant_id = $1 ORDER BY label, id",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| row_to_masked(&self.master, row))
            .collect()
    }

    /// Decrypts and returns the secret for an outbound provider call.
    pub async fn reveal(&self, tenant_id: Uuid, id: Uuid) -> Result<SecretKey, Error> {
        let row = sqlx::query("SELECT key_enc FROM keys WHERE id = $1 AND tenant_id = $2")
            .bind(id)
            .bind(tenant_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(Error::NotFound)?;
        let blob: Vec<u8> = row.try_get("key_enc")?;
        decrypt(&self.master, &blob)
    }

    /// Enables or disables a key; returns the masked view.
    pub async fn set_enabled(
        &self,
        tenant_id: Uuid,
        id: Uuid,
        enabled: bool,
    ) -> Result<MaskedKey, Error> {
        let row = sqlx::query(
            "UPDATE keys SET enabled = $1 WHERE id = $2 AND tenant_id = $3 \
             RETURNING id, tenant_id, provider_id, label, enabled, key_enc",
        )
        .bind(enabled)
        .bind(id)
        .bind(tenant_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Error::NotFound)?;
        row_to_masked(&self.master, &row)
    }

    /// Lists a tenant's keys with request/error counters and cooldown state.
    pub async fn health(&self, tenant_id: Uuid) -> Result<Vec<KeyHealth>, Error> {
        let rows = sqlx::query(
            "SELECT id, tenant_id, provider_id, label, enabled, key_enc, \
                    request_count, error_count, cooldown_until::text AS cooldown_text \
             FROM keys WHERE tenant_id = $1 ORDER BY label, id",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let key = row_to_masked(&self.master, row)?;
            let requests = i64::from(row.try_get::<i32, _>("request_count")?);
            let errors = i64::from(row.try_get::<i32, _>("error_count")?);
            out.push(KeyHealth {
                key,
                requests,
                errors,
                cooldown_until: row.try_get("cooldown_text")?,
            });
        }
        Ok(out)
    }

    /// Counts one successful provider call on a key and clears any cooldown.
    pub async fn record_request(&self, tenant_id: Uuid, id: Uuid) -> Result<(), Error> {
        sqlx::query(
            "UPDATE keys SET request_count = request_count + 1, cooldown_until = NULL \
             WHERE id = $1 AND tenant_id = $2",
        )
        .bind(id)
        .bind(tenant_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Counts one failed provider call; `cooldown_secs` starts a cooldown.
    pub async fn record_error(
        &self,
        tenant_id: Uuid,
        id: Uuid,
        cooldown_secs: Option<i64>,
    ) -> Result<(), Error> {
        sqlx::query(
            "UPDATE keys SET error_count = error_count + 1, \
                    cooldown_until = CASE WHEN $3::bigint IS NULL THEN cooldown_until \
                                          ELSE now() + ($3 * interval '1 second') END \
             WHERE id = $1 AND tenant_id = $2",
        )
        .bind(id)
        .bind(tenant_id)
        .bind(cooldown_secs)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Deletes a key; returns whether a row was removed.
    pub async fn delete(&self, tenant_id: Uuid, id: Uuid) -> Result<bool, Error> {
        let result = sqlx::query("DELETE FROM keys WHERE id = $1 AND tenant_id = $2")
            .bind(id)
            .bind(tenant_id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn master_with(byte: u8) -> Option<MasterKey> {
        let raw = base64::engine::general_purpose::STANDARD.encode([byte; KEY_LEN]);
        MasterKey::from_base64(&raw).ok()
    }

    #[test]
    fn vault_encrypt_decrypt_round_trip() {
        let Some(master) = master_with(7) else {
            return;
        };
        let secret = "sk-test-PLAINTEXT-1234567890-abcd";
        let blob = encrypt(&master, secret);
        assert!(blob.is_ok());
        if let Ok(blob) = blob {
            assert!(blob.len() > NONCE_LEN);
            let plain = decrypt(&master, &blob);
            assert!(matches!(&plain, Ok(key) if key.expose() == secret));
            // The blob is ciphertext: the plaintext never appears in it.
            assert!(!blob.windows(9).any(|w| w == b"PLAINTEXT"));
        }
    }

    #[test]
    fn vault_uses_unique_nonces_per_encryption() {
        let Some(master) = master_with(7) else {
            return;
        };
        let a = encrypt(&master, "same-secret");
        let b = encrypt(&master, "same-secret");
        assert!(matches!((&a, &b), (Ok(a), Ok(b)) if a != b));
        if let (Ok(a), Ok(b)) = (a, b) {
            assert_ne!(&a[..NONCE_LEN], &b[..NONCE_LEN]);
        }
    }

    #[test]
    fn vault_rejects_tampered_or_wrong_key_blobs() {
        let (Some(master), Some(other)) = (master_with(7), master_with(9)) else {
            return;
        };
        if let Ok(mut blob) = encrypt(&master, "secret-value") {
            let last = blob.len() - 1;
            blob[last] ^= 0x01;
            assert!(matches!(decrypt(&master, &blob), Err(Error::Decrypt)));
        }
        if let Ok(blob) = encrypt(&master, "secret-value") {
            assert!(matches!(decrypt(&other, &blob), Err(Error::Decrypt)));
        }
        assert!(matches!(decrypt(&master, b""), Err(Error::Decrypt)));
        assert!(matches!(decrypt(&master, b"short"), Err(Error::Decrypt)));
    }

    #[test]
    fn vault_master_key_rejects_bad_input() {
        assert!(matches!(
            MasterKey::from_base64("not base64!!"),
            Err(Error::InvalidMasterKey)
        ));
        assert!(matches!(
            MasterKey::from_base64("AAAA"),
            Err(Error::InvalidMasterKey)
        ));
        let good = base64::engine::general_purpose::STANDARD.encode([1u8; KEY_LEN]);
        assert!(MasterKey::from_base64(&format!("  {good}\n")).is_ok());
    }

    #[test]
    fn vault_mask_secret_shows_last_four_only() {
        assert_eq!(mask_secret("sk-test-PLAINTEXT-1234567890-abcd"), "****abcd");
        assert_eq!(mask_secret("1234"), "****");
        assert_eq!(mask_secret("123"), "****");
        assert_eq!(mask_secret(""), "****");
        assert_eq!(mask_secret("12345"), "****2345");
        assert!(!mask_secret("sk-test-PLAINTEXT-1234567890-abcd").contains("PLAINTEXT"));
    }

    #[test]
    fn vault_debug_output_redacts_secret_material() {
        let Some(master) = master_with(7) else {
            return;
        };
        let secret = SecretKey::new("sk-test-PLAINTEXT-1234567890-abcd");
        assert_eq!(format!("{master:?}"), "MasterKey(<redacted>)");
        assert_eq!(format!("{secret:?}"), "SecretKey(<redacted>)");
        assert_eq!(secret.expose(), "sk-test-PLAINTEXT-1234567890-abcd");
    }

    #[test]
    fn vault_masked_key_serializes_without_secret() {
        let masked = MaskedKey {
            id: Uuid::nil(),
            tenant_id: Uuid::nil(),
            provider_id: Uuid::nil(),
            label: "primary".to_owned(),
            masked: mask_secret("sk-test-PLAINTEXT-1234567890-abcd"),
            enabled: true,
        };
        let json = serde_json::to_string(&masked).unwrap_or_default();
        assert!(json.contains("\"masked\":\"****abcd\""), "json: {json}");
        assert!(!json.contains("PLAINTEXT"), "json: {json}");
        assert!(!json.contains("key_enc"), "json: {json}");
    }

    #[test]
    fn vault_error_messages_never_include_key_material() {
        let messages = [
            Error::InvalidMasterKey.to_string(),
            Error::Encrypt.to_string(),
            Error::Decrypt.to_string(),
            Error::NotFound.to_string(),
        ];
        for message in messages {
            assert!(!message.contains("sk-"));
        }
    }
}
