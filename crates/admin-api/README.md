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
| PUT | `/providers/{id}` | `{ name?, base_url?, kind?, priority?, weight?, enabled? }` | 200 `View`; empty payload → 400, duplicate name → 409 |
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

## Providers page backend (T-062)

Support endpoints for the panel Providers page (all behind the same auth
middleware; responses stay masked):

| Method | Path | Body | Result |
|---|---|---|---|
| PUT | `/providers/{id}` | partial provider fields (see table above) | 200 `View`; validation mirrors `POST /providers` |
| GET | `/keys/health` | — | `{ keys: [KeyHealth] }` — `MaskedKey` fields + `requests`, `errors`, `cooldown_until` |
| GET | `/routes` | — | `{ routes: [RouteRow] }` — every task's routes in effective order (`task`, `priority`, `weight` desc, `level`, ids) with `provider_enabled` |
| PUT | `/routes/{task}/order` | `{ route_ids: [uuid] }` (exact permutation of the task's routes) | 200 `{ routes }`; 400 on unknown task/duplicates/unknown ids |

- Reorder semantics: `routes.level` is rewritten `1..n` in the requested
  order (two-phase to dodge the unique `(tenant_id, task, level)` index) and
  the involved providers get `providers.priority = 1..n` in first-appearance
  order — the router's comparator is priority → weight → level → id, so the
  dragged order is what `RouteStore` serves after `reload_routes()` notifies
  subscribers. Persisted in one transaction; verified by fresh `AppState`.
- Key health counters are incremented by the summary job:
  `KeyStore::record_request` on a completed summary,
  `KeyStore::record_error` on provider open/stream failures
  (`RateLimited` sets a 60 s `cooldown_until`).
- Tests: `tests/routes_keys_db.rs` (auth 401s, reorder validation, persistence +
  reload + fresh-state order, provider edit, masked key health counters) and
  the summary-job e2e asserts the counters.

## Modes editor backend (T-063)

All behind the same auth middleware; rows are tenant-scoped:

| Method | Path | Body | Result |
|---|---|---|---|
| GET | `/modes` | — | `{ modes: [View] }` — every mode (enabled and disabled) sorted by name; `View` carries `name, persona_name, system_prompt, voice, rate, language_mix, policy, context_card, enabled, prompt_version, updated_at` (RFC 3339) |
| PUT | `/modes/{name}` | `{ persona_name?, system_prompt?, voice?, rate?, language_mix?, policy?, context_card?, enabled? }` | 200 updated `View`; 400 on empty body / validation error, 404 unknown mode |

- Validation: the partial update is merged onto the stored row and passed
  through `policy::ModeConfig::validate` (non-empty bounded fields, rate
  `0.5..=2.0`, strict `ModePolicy` schema with `caller_memory_depth ≤ 5`);
  `prompt_version` is computed by `policy::prompt_version` over
  `system_prompt` + `context_card` (T-058) so feedback buckets reset on
  prompt/context edits only.
- Write-through: `AppState` owns a `policy::ModeRegistry` loaded at startup
  (`ModeRegistry::from_db` for the configured tenant, exposed via
  `mode_registry`, `current_modes`, `subscribe_modes`). Every `PUT` persists
  the row, reloads `policy::load_configs` (enabled rows only) and calls
  `ModeRegistry::reload`, broadcasting a fresh snapshot to subscribers — the
  next call reads the new prompt/voice/policy without a restart. A disabled
  mode is filtered out by `load_configs`, so it leaves the snapshot (shuffle
  candidates skip it) while `GET /modes` still lists it for re-enabling.
- Migration `0010_mode_persona` adds `modes.persona_name text NOT NULL DEFAULT
  'drusty'`.
- Tests: `tests/modes_db.rs` (auth 401s, list fields + prompt version, prompt
  edit visible in the registry snapshot and `render_mode_prompt` for the next
  call, voice/policy/persona edits, validation matrix, disable removes the
  mode from the snapshot while list keeps it, re-enable restores it).

## Calls history, detail & search (T-064)

All behind the same auth middleware; rows are tenant-scoped:

| Method | Path | Query | Result |
|---|---|---|---|
| GET | `/calls` | `mode?, feedback? (up\|down\|none), from?, to? (YYYY-MM-DD), limit? (default 20, max 100), offset?` | `{ calls: [CallListItem], total, limit, offset }` newest first |
| GET | `/calls/search` | `q` (required, ≤128 chars, no raw phone digits), `limit?` (default 20) | `{ query, hits: [TranscriptHit] }` full-text search over `transcripts.text_masked` |
| GET | `/calls/{call_id}` | — | flattened `CallRecord` + `feedback: { rating, prompt_version, updated_at } \| null` + `transcript: [TranscriptLine]` (chronological, `text_masked` only) |

- `CallListItem` is `CallRecord` plus the latest `call_feedback` rating
  (`null` when unrated); `reason` is the nullable owner-facing call reason on
  `CallRecord` (memory T-064 column pass-through).
- Filters compose with AND: `feedback=none` means "no `call_feedback` row",
  `from`/`to` are inclusive calendar days UTC (`started_at >= from::date` and
  `started_at < to::date + 1 day`). Unknown date shape, bad mode slug or bad
  feedback value → 400.
- Search reuses `memory::search_transcripts` (`plainto_tsquery('simple', q)`
  over the GIN-indexed `text_masked`); `MemoryError::InvalidSearchQuery` → 400
  "query must be at most 128 characters", `RawNumberRejected` → 400 "query
  must not contain a phone number", empty `q` → 400 "query is required".
- Transcript text is never read from `transcripts.text`; only the scrubbed
  `text_masked` column leaves the API (G8).
- Tests: `tests/calls_api_db.rs` (auth 401s, flattened list + ordering + total,
  pagination, mode/feedback/date filter matrix, 400 invalid filters, detail
  fields + masked transcript + empty transcript, 404 unknown call, search hit
  /miss/empty/raw-number rejection).

## Budgets backend (T-065)

Both behind the same auth middleware; tenant-scoped:

| Method | Path | Body / Query | Result |
|---|---|---|---|
| GET | `/budgets` | — | `{ config, spend, tasks }` — hot-reloaded config snapshot + current UTC day/month spend |
| PUT | `/budgets` | `{ alert_threshold, breach_action, tenant_caps, task_caps? }` | 200 updated view; 400 validation / bad body |

- Config shape: `alert_threshold` fraction `0 < t < 1` (default `0.8`),
  `breach_action` one of `degrade_ladder` (default) / `message_only` /
  `alert_only`, `tenant_caps` + `task_caps` maps of
  `{ daily_usd?, monthly_usd? }` (each `null`/absent = uncapped, otherwise a
  finite amount `> 0`; task keys must be one of `brain`, `classify`,
  `summary`, `embed`). Invalid values → 400 with the typed message ("cap for
  brain must be a positive amount", "unknown cap task: voice", …).
- Storage: migration `0011_budget_config` adds `budget_config` (one row per
  tenant: `alert_threshold`, `breach_action`, `caps jsonb`, `updated_at`;
  RLS policy; schema audit expected list updated, 15 tables). `PUT` upserts
  the row, then `AppState::budget_store().reload(config)` broadcasts a new
  snapshot over the watch channel — `current_budget()` / `subscribe_budget()`
  expose it so the T-077 enforcement engine reacts without a restart.
- Spend: `spend` is computed from `usage_log` for the current UTC day
  (`ts >= date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'`) and
  month, per task + totals (`daily_spent_usd`, `monthly_spent_usd`, `day`,
  `month`).
- Types + store live in `router::budget` (`BudgetConfig`, `Caps`,
  `BreachAction`, `load`, `save`, `BudgetStore`; enforcement `Tracker` is
  on `AppState::budget_tracker()` for T-077 — see router README); unit tests cover threshold
  and cap validation + JSON round trip. Integration test
  `tests/budgets_db.rs` covers auth 401s, defaults + spend aggregation,
  validation matrix with no reload/persist, valid PUT hot-reloading the store,
  persistence verified by a fresh `AppState`, and clearing caps with nulls.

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

## Panel scaffold + single-user auth (T-060)

- `POST /auth/login` `{ password }` → 200 `{ ok: true }` with
  `Set-Cookie: drusty_session=<64 hex>; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=43200`
  (12 h TTL, at most 32 live sessions, oldest evicted); 400 empty/>1024-char
  password; 401 wrong password; 429 `{ error: "too many attempts" }` +
  `Retry-After` once 5 failures occur inside a 60 s window (even the right
  password is blocked until the window rolls; a success clears the window).
  Password compare is constant-time and fail-closed on empty config.
- `POST /auth/logout` → 204, revokes the presented token and returns
  `Max-Age=0` clear cookie. `GET /auth/session` → 200 `{ authenticated: true }`
  for a live cookie **or** bearer `ADMIN_PASSWORD`, else 401.
- Protected routes (`/providers*`, `/calls/{id}/accept|take-message|decline`)
  accept a live session cookie or the existing `Authorization: Bearer`
  password. `/calls/{id}/export` keeps its optional-bearer contract.
- Static SPA: `Config::panel_dir` (default `panel/dist`, `PANEL_DIR` env
  override, `Config::with_panel_dir`) is served via tower-http
  `ServeDir` with `index.html` fallback for client-side deep links. API routes
  are registered before the fallback so they are never swallowed.
- Tests: unit tests in `src/panel_auth.rs` (cookie parsing, limiter lockout +
  window recovery with paused Tokio time, session expiry/revocation);
  `tests/auth_session.rs` (gated on `DATABASE_URL`) e2e login/cookie flags/
  session/logout/bearer/rate-limit 429 + `Retry-After`, and static index,
  asset, and deep-link fallback serving.

## Live WS contract (T-061, frozen v1)

`GET /live/ws` (WebSocket upgrade). Auth: the browser sends the
`drusty_session` cookie automatically; non-browser clients may send
`Authorization: Bearer <ADMIN_PASSWORD>` instead. Missing/invalid auth is
rejected with HTTP 401 before the upgrade. The socket is **server-push only**:
client frames are ignored and a close frame ends the subscription. All frames
are UTF-8 JSON text tagged by `type`.

| Frame `type` | Payload |
|---|---|
| `snapshot` | `{ "calls": [LiveCallView] }` — always the first frame after connect, and re-sent after broadcast lag as a resync |
| `call_started` | `{ "call": LiveCallView }` |
| `state_changed` | `{ "call_id": "<uuid>", "state": "greeting\|screening\|conversing\|taking_message\|scheduling\|transferring", "ts": "<RFC3339>" }` |
| `transcript` | `{ "call_id": "<uuid>", "role": "caller\|assistant\|agent", "text": "<masked text>", "ts": "<RFC3339>" }` |
| `usage` | `{ "call_id": "<uuid>", "task": "brain", "model": "qwen/qwen3.7-flash", "input_tokens": 120, "output_tokens": 40, "cost_usd": 0.0005, "total_cost_usd": 0.0005, "ts": "<RFC3339>" }` |
| `call_ended` | `{ "call_id": "<uuid>", "ts": "<RFC3339>" }` |

`LiveCallView`:

```json
{
  "call_id": "11111111-1111-4111-8111-111111111111",
  "call_sid": "CA...",
  "alias": "CALLER-4",
  "label": "Family",
  "masked": "98xxxx3210",
  "mode": "normal",
  "state": "greeting",
  "started_at": "2026-12-23T10:00:00Z",
  "transcript": [{ "role": "caller", "text": "Hello", "ts": "2026-12-23T10:00:01Z" }],
  "total_cost_usd": 0.0012
}
```

- `label`/`mode` are omitted when unknown; `transcript` is oldest-first and
  bounded to the latest 200 lines; snapshot calls are sorted oldest start
  first. Maximum 64 active calls.
- PII guard: `alias` must be `CALLER-<digits>`; `text`, `label`, and `masked`
  must not contain a raw 10+ digit run (masked/scrubbed upstream and
  re-validated by the hub). Fields are bounded (transcript 2048 chars, label
  64, ids 128) and cost must be finite/non-negative.
- Actions are **not** WS frames: the Live page keeps calling the T-048 HTTP
  endpoints `POST /calls/{id}/accept|take-message|decline` with the session
  cookie. A successful action also publishes `state_changed` (or `call_ended`
  for a terminal state) on the hub when the call is tracked live, so all
  connected clients stay in sync.
- Producer API (in-process, for the session/gateway wiring as pipeline
  tickets land): `AppState::live()` → `LiveHub::call_started` (typed
  `NewLiveCall`), `state_changed`, `transcript`, `usage` (`UsageEvent`), and
  `call_ended`, all returning typed `LiveError` validation errors. The typed
  contract lives in `crates/admin-api/src/live_feed.rs` (`LiveMessage`,
  `LiveCallView`, `TranscriptRole`).
- Test: `tests/live_ws.rs` drives a mock call over a real socket (cookie
  login, snapshot, transcript stream, two usage events with the total arriving
  in < 2 s, HTTP Accept → `state_changed`, call end + reconnect snapshot).

## Post-call summary job (T-055)

`crates/admin-api/src/summary_job.rs` — async worker hosted by the admin-api
binary (the binary now spawns the T-047 `policy::run_outbox_consumer` onto an
`EventBus`, plus `summary_job::run(state, bus.subscribe())`):

- Reacts to `events_outbox` `call_ended` events only. For each event:
  loads the call + scrubbed transcript (`memory::call_by_sid` /
  `memory::call_transcripts`; never the raw audio or vault), builds the
  summary prompt, and calls the Summary task routes from the hot-reloaded
  `RouteStore` (cheap flash-class model first, fallback chain in pool order,
  vault key per provider; keyless/local providers get an empty bearer).
- Up to `MAX_ATTEMPTS = 3` tries per call with linear `RETRY_BACKOFF` 100 ms;
  every `BrainError` class (including mid-stream drops) fails over to the
  next candidate; parse/validation failures also retry. Each successful
  completion is metered into `usage_log` (`task = summary`, `call_id` set,
  input tokens estimated at 4 chars/token, output tokens = streamed chunks).
- Stores `{summary, action_items}` via `memory::save_summary` (caller_history
  mirror in the same transaction; idempotent — a call summarized twice is a
  no-op). Work runs on detached tasks bounded by `MAX_CONCURRENT_JOBS = 4` so
  call end is never blocked by model latency.
- Logs: `summary_stored` (`call_sid`, `attempts`, `action_items`,
  `latency_ms`), `summary_skipped`, `summary_failed`, `summary_completion`
  (metered usage incl. `latency_ms`), `summary_provider_failed` /
  `summary_stream_failed` / `summary_parse_failed`, `summary_bus_lagged`.
  Logs never carry transcript or summary text.
- Public API: `summary_job::{run, process_call, JobError, Outcome,
  MAX_ATTEMPTS, RETRY_BACKOFF, REQUEST_TIMEOUT}`. `AppState::keys()` +
  `AppState::current_routes(task)` expose the vault routes to the worker.
- T-077 budget hook: before generating, the job calls
  `state.budget_tracker().check(tenant, &state.current_budget(), now)`. In
  message-only mode it returns `Outcome::MessageOnlySkipped`
  (`summary_skipped_message_only` log, no provider call). Otherwise
  `decision.budget_flags(Task::Summary)` filters the Summary routes through
  the default ladder (`LadderConfig::default().allows_level`): a degraded
  budget skips the paid level-1 route and uses the free tier; with no
  budget-allowed route it logs `summary_budget_no_routes` and returns
  `NoRoutes`.

- Tests: `cargo test -p admin-api --test summary_job_db` (gated on
  `DATABASE_URL`): scripted raw-TCP OpenAI mock — call_ended outbox event →
  consumer → bus → job stores a 3-line summary + action items from a
  code-fenced reply, mirrors `caller_history`, meters one `summary` usage row,
  prompt carries the scrubbed transcript (`98xxxx3210`, never the raw number)
  and the vault bearer; 500-then-success retry (attempts=2, only the success
  metered); idempotent repeat; 3×500 exhausts retries with a typed
  `JobError::Provider`, stores nothing, and logs `summary_stored` with
  `latency_ms`.

## Feedback endpoints (T-058)

- `POST /calls/{call_id}/feedback` (bearer / panel session auth) — body
  `{"rating":"up"|"down"}`. Resolves the call's mode prompt version via
  `policy::prompt_version` over the tenant's `modes` row (missing row → the
  `prompt_version("", "")` sentinel) and upserts the rating through
  `memory::save_rating`. Responses: `200 {"call_id","mode","prompt_version",
  "rating"}`, `400 {"error":"invalid rating"}`, `404 {"error":"call not
  found"}`. Logs `feedback_saved` (`call_id`, `mode`, `prompt_version`,
  `rating` — no PII).
- `GET /feedback/stats` (auth) — `memory::outcome_stats` as JSON:
  `{"modes":[{"mode","prompt_version","up","down","total","up_rate_bps"}],
  "monthly":[{"month":"YYYY-MM","up","down","total"}]}`.
- Tests: `cargo test -p admin-api --test feedback_db` (gated on
  `DATABASE_URL`): auth on both endpoints, invalid rating 400, unknown call
  404, rating stored under prompt version A, mode prompt edit → new version
  key B, missing mode row → sentinel key, re-rating refiles under the current
  version, stats buckets + monthly rollup asserted.

## Digest pushes (T-057; ADR-009)

- `digests::send_call_digest(notify, tenant, call, summary)` — called by the
  summary job after a summary is stored (failures only warn
  `call_digest_failed`, never fail the job). Builds the policy per-call
  digest and sends through `ports::Notify`, logs `call_digest_sent`.
- `digests::dispatch_daily(pool, notify, tenant, tz, now)` — computes the
  tenant-local day window (`policy::local_day_window`), aggregates via
  `memory::daily_stats`, maps urgencies (`3`→high, `2`→medium, `1`→low,
  else none) and sends `policy::build_daily_digest`; logs `daily_digest_sent`
  with `date`, `calls`, `notable`. Typed `DigestError` (`Schedule` |
  `Memory` | `Notify` | `Db`).
- `digests::tenant_timezone(pool, tenant)` — reads `tenants.tz` (default
  `Asia/Kolkata` when missing/empty).
- `digests::run_scheduler(state, notify, hour)` — long-lived task: re-reads
  the tenant tz each cycle, sleeps until `policy::next_digest_at`, dispatches
  the digest; logs `daily_digest_scheduled` / `daily_digest_failed` and
  retries in 60 s on invalid schedule. `main.rs` enables it only when
  `FCM_PROJECT_ID` + `FCM_ACCESS_TOKEN` + `FCM_DEVICE_TOKEN` are set via
  `fcm::Config::from_env()` → `AppState::with_notify`; otherwise logs
  `digest_scheduler_disabled` and digest pushes stay off.
- Tests: `cargo test -p admin-api --test digests_db` (fixed clock + s3:
  window boundaries, payload shape incl. urgency labels, `No calls today`,
  Asia/Tokyo day view, invalid tz); `summary_job_db` asserts one per-call
  digest per stored summary (failed attempts and idempotent repeats do not
  push).

## Retention job & Health API (T-059, T-052, T-066)

- `retention_job::CleanupConfig` — `RETENTION_DAYS` env (default 30;
  invalid values warn `retention_config_invalid` and fall back to 30).
- `retention_job::run_once(pool, tenant, config, now)` — wraps
  `memory::enforce` and logs `retention_run` with the counts (no row
  content); returns `memory::CleanupReport`.
- `retention_job::run_scheduler(state, config)` — nightly task at
  `DEFAULT_RETENTION_HOUR` (03:00 tenant-local, reusing `tenants.tz` +
  `policy::next_digest_at`); logs `retention_scheduled` / `retention_failed`.
  Spawned unconditionally from `main.rs`.
- `GET /health` (authenticated, `health::get`) — `{"status":"ok",
  "generated_at", "retention": null | {"last_run_at","calls_deleted",
  "transcripts_deleted","history_deleted","outbox_deleted"}, "watchdog":
  null | {…}, "latency": {"window_hours":24,"stages":[{"stage","p50_ms",
  "p95_ms","samples"}]}, "breakers": {"statuses":[…],"events":[…]},
  "usage": {"window_days":14,"days":[{"day","cost_usd","events"}]}}`.
  `retention` comes from `memory::latest_run`; `watchdog` is forwarded from
  the gateway `GET /health` at `GATEWAY_HEALTH_URL` (T-052), `null` when
  unset, unreachable or malformed (fail-safe; logs
  `health_watchdog_unavailable` / `health_watchdog_unreadable` without
  secrets). `latency` aggregates `usage_log.latency_ms > 0` over the last
  24 h by task (`percentile_cont` p50/p95); `usage` is the last 14 UTC days
  including zero days (`generate_series`); `breakers` reads the shared
  `AppState::breaker()` (wired into `summary_job` provider attempts, T-066)
  and resolves provider names from `providers` (fallback id).
- Tests: `cargo test -p admin-api --test retention_db` (fixed clock 30-day
  window: expired call + transcript + history + delivered outbox deleted,
  fresh/undelivered kept, `/health` auth 401, null before first run, counts
  after `run_once`); `health_db` seeds usage, retention and breaker failures
  plus a gateway stub and asserts the full `/health` snapshot; `health` unit
  tests cover `fetch_watchdog` forwarding/null fallbacks and breaker state
  naming.
