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

## Brain port + OpenAI-compatible adapter (T-017)

Port: `ports::brain` (re-exported at crate root as `ports::Brain`,
`BrainRequest`, `BrainError`, `TokenStream`, `Task`, `Role`, `ChatMessage`,
`TokenChunk`). `Brain::stream(&Request) -> Result<TokenStream>` yields
`TokenChunk` deltas; `Error` taxonomy: `RateLimited`, `AuthFailed`,
`ServerError`, `Timeout`, `StreamDropped`, `BudgetExceeded`.

Adapter `router::openai::Client` (F-13, `references/verified-facts.md`):

- `POST {base_url}/chat/completions`, `Authorization: Bearer <vault key>`,
  body `{model, stream: true, messages:[{role,content}], temperature?}` —
  model/temperature come from the route entry (`BrainRequest`).
- Response SSE is decoded incrementally (`router::sse::Decoder`):
  `choices[0].delta.content` deltas until `data: [DONE]`; role-only/empty
  chunks skipped; malformed payload → `StreamDropped`.
- Error map: 401/403 → `AuthFailed`, 402 → `BudgetExceeded`, 429 →
  `RateLimited`, other non-2xx → `ServerError`, connect/header timeout →
  `Timeout`, body drop/corrupt mid-stream → `StreamDropped`.
- `Client::new(base_url, SecretKey, timeout)` — `timeout` bounds connect +
  header wait (first-token) and inter-chunk reads (`read_timeout`).
- `tests/brain_mock.rs`: raw-TCP mock provider suite covering the happy SSE
  path (request shape, token order, `[DONE]` stop, first token < 500 ms), the
  full error matrix, slow-header timeout, truncated-stream drop, malformed
  SSE, and clean `[DONE]` end.
