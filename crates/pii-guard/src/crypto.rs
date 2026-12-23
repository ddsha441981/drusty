//! AES-256-GCM envelope for `pii_map.enc_real`, keyed by `MASTER_KEY`
//! (env, base64 of 32 bytes — `openssl rand -base64 32`, T-033).
//!
//! Blob layout: 12-byte random nonce followed by AES-256-GCM
//! ciphertext+tag. Plaintext numbers exist only inside [`RawNumber`] and
//! zeroized buffers, never in `Debug` output or error strings.

use std::fmt;

use aes_gcm::aead::{rand_core::RngCore, Aead, OsRng};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use base64::Engine;
use zeroize::Zeroizing;

use crate::Error;

/// AES-256 key length in bytes.
const KEY_LEN: usize = 32;

/// AES-GCM nonce length in bytes.
const NONCE_LEN: usize = 12;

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

    fn cipher(&self) -> Aes256Gcm {
        // MasterKey is a fixed [u8; 32], so the key type always matches AES-256.
        let key = aes_gcm::Key::<Aes256Gcm>::from(*self.0);
        Aes256Gcm::new(&key)
    }

    /// Encrypts a plaintext with a fresh random nonce; returns nonce‖ciphertext.
    pub(crate) fn encrypt(&self, plaintext: &str) -> Result<Vec<u8>, Error> {
        let cipher = self.cipher();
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

    /// Decrypts a nonce‖ciphertext blob; wrong key or tampering → `Err(Decrypt)`.
    pub(crate) fn decrypt(&self, blob: &[u8]) -> Result<Zeroizing<String>, Error> {
        if blob.len() <= NONCE_LEN {
            return Err(Error::Decrypt);
        }
        let (nonce, ciphertext) = blob.split_at(NONCE_LEN);
        let cipher = self.cipher();
        let plaintext = Zeroizing::new(
            cipher
                .decrypt(Nonce::from_slice(nonce), ciphertext)
                .map_err(|_| Error::Decrypt)?,
        );
        let text = std::str::from_utf8(&plaintext).map_err(|_| Error::Decrypt)?;
        Ok(Zeroizing::new(text.to_owned()))
    }
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MasterKey(<redacted>)")
    }
}
