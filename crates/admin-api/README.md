# admin-api

REST + WebSocket API for the browser panel, auth and static assets.

## Providers REST API (T-022)

Single-user bearer auth: every route requires
`Authorization: Bearer <ADMIN_PASSWORD>` (constant-time compare; empty
password fails closed). Responses use the vault's `MaskedKey` (`****last4`)
only — plaintext and ciphertext never leave the process.

| Method | Path | Body | Result |
|---|---|---|---|
| GET | `/providers` | — | `{ providers: [View] }` (keys masked) |
| POST | `/providers` | `{ name, base_url, kind, priority?, weight?, label?, secret? }` | 201 `View`; duplicate name → 409 |
| POST | `/providers/{id}/rotate` | `{ secret, label? }` | 201 `MaskedKey`; new key enabled, older keys disabled |
| POST | `/providers/{id}/disable` | — | 200 `View` with `enabled=false` |
| POST | `/providers/{id}/ping` | — | 200 `{ ok, http_status, latency_ms, detail }`; GETs `{base_url}/models` with the first enabled key (if any) and writes `providers.status` `healthy`/`unhealthy` |

- Validation at the boundary: bounded non-empty fields, `http(s)://` base URL,
  secret ≤ 4096 bytes; 16 KiB JSON body cap.
- Every mutation reloads all four task `RouteStore`s so watch subscribers see
  the change immediately (`AppState::subscribe_routes`).
- `AppState::new(pool, MasterKey, Config)` loads route snapshots for the
  configured tenant (default `PERSONAL_TENANT`). `Config::from_env` reads
  `ADMIN_PASSWORD`.
- Binary: `cargo run -p admin-api` with `DATABASE_URL`, `MASTER_KEY`,
  `ADMIN_PASSWORD`, optional `ADMIN_API_ADDR` (default `127.0.0.1:8081`).
- Tests: unit tests for auth compare/fail-closed and request validation;
  `tests/providers_db.rs` (gated on `DATABASE_URL`) e2e
  add→list→rotate→disable, masked contract (no raw secret in any response),
  ping healthy/unhealthy against a raw-TCP `/models` mock asserting the active
  rotated key is sent, and watch notification on rotate/disable.

## Owner export (T-037)

`GET /calls/{call_id}/export` is outside the global auth middleware so an
unauthenticated request receives the masked-only export (`masked: true`, 200)
rather than an error with data. The optional `Authorization: Bearer` token is
checked constant-time against `ADMIN_PASSWORD`; a valid session with an
attached PII vault resolves `CALLER-n` aliases for the owner (`masked: false`).
`AppState::with_pii(vault)` attaches the vault; the binary builds
`pii_guard::Vault` from `MASTER_KEY` when present, otherwise export stays
masked-only. Unknown call → 404; errors → 500 without details. Tests:
`tests/export_db.rs`.

## Call action endpoints (T-048)

Authenticated (bearer middleware) `POST` routes steering a live call:

| Method | Path | Headers | Result |
|---|---|---|---|
| POST | `/calls/{call_id}/accept` | optional `Idempotency-Key` (1..=128 visible ASCII) | 200 `{ action, status, state, events }` |
| POST | `/calls/{call_id}/take-message` | optional `Idempotency-Key` | 200 same shape |
| POST | `/calls/{call_id}/decline` | optional `Idempotency-Key` | 200 same shape |

- Errors: 401 missing/wrong bearer; 400 `invalid idempotency key`; 404 `call not found`; 409 `invalid state` (with `state`, `action`) or `call not live`; 504 `action timeout`. Responses carry no PII.
- Actions are dispatched via `policy::ControlRegistry` to the live session's `ControlChannel` (bounded, 16) which the session runs inside its `tokio::select!` loop. Guards/idempotency: Accept from Conversing → Transferring + `transfer_requested`; double-accept → `duplicate`; take-message → TakingMessage; decline → Ended + `call_ended`.
- Idempotent replays: repeating a request with the same `Idempotency-Key` returns the cached status+body for that call (in-memory per process).
- Tests: `tests/actions_db.rs` (gated on `DATABASE_URL`) covers the HTTP status matrix with a mock session loop.
