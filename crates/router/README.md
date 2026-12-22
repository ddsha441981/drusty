# router

Provider pool, fallback strategies, circuit breaker, key vault and metering.

Architecture spec: `references/architecture-spec.md` §1–§3.

## Encrypted key vault (T-016)

`src/vault.rs` — AES-256-GCM at rest over the `keys` table, keyed by
`MASTER_KEY` (env, base64 of 32 bytes — `openssl rand -base64 32`):

- `MasterKey::from_base64` / `from_env` — validates the 32-byte key; zeroized
  on drop, redacted in Debug.
- `SecretKey` — plaintext provider key wrapper; zeroized on drop, redacted in
  Debug, exposed only via `expose()` for outbound provider calls.
- Blob layout: 12-byte random nonce ‖ AES-256-GCM ciphertext+tag
  (`vault::Error::{Encrypt, Decrypt}`; tampered/truncated/wrong-master blobs
  fail closed).
- `KeyStore` (tenant-scoped CRUD over `keys`): `create`, `get`, `list`,
  `reveal`, `set_enabled`, `delete`. Every query binds `tenant_id`.
- `MaskedKey` — the only browser/API-facing view: `id`, `tenant_id`,
  `provider_id`, `label`, `masked` (`****last4`, `mask_secret`), `enabled`.
  Never contains ciphertext or plaintext.
- DB integration test `tests/vault_db.rs` runs when `DATABASE_URL` is set:
  round-trip, raw `key_enc` bytes contain no plaintext, masked JSON contract,
  wrong master key, tenant scoping, update/delete.
