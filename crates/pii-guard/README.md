# pii-guard

PII vault (AES-GCM), CallerAlias tokens, inbound tokenization and outbound scrubber.

Architecture spec: `references/architecture-spec.md` §1–§3.

## Vault (T-033)

- `ports::pii_vault`: `PiiVault` trait (`tokenize`, `resolve`, `scrub_text`),
  `TenantId`, `CallerAlias`, `Label`, typed `Error`. Raw numbers cross the port
  as `&str`/`String` because the `RawNumber` newtype is `pub(crate)` inside
  `pii-guard` (ADR-015 type-hiding — the port cannot name it).
- `pii_guard::vault::Vault`: Postgres store over `pii_map`, AES-256-GCM
  (`enc_real` = nonce‖ciphertext) keyed by `MASTER_KEY` (base64 32 bytes),
  tenant-scoped queries, idempotent `CALLER-n` aliases, `resolve` for the
  action layer only.
- `pii_guard::memory_vault::MemoryVault`: process-local implementation for
  tests and the per-call re-id map.
- `scrub_text`: regex-free digit-run masker (first 2 + `x`s + last 4).
- `RawNumber` is `pub(crate)`; the `compile_fail` doctest in `src/lib.rs` is
  the visibility gate. `cargo test -p pii-guard` runs unit + doc tests;
  `tests/vault_db.rs` runs when `DATABASE_URL` is set.
