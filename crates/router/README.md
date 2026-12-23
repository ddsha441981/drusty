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
- Per-key health (T-062, migration `0009_key_health`): `keys.request_count` /
  `keys.error_count` counters; `KeyStore::health` returns `KeyHealth`
  (`MaskedKey` flattened + `requests`, `errors`, `cooldown_until` RFC 3339
  text); `record_request` increments successes and clears any cooldown;
  `record_error(…, cooldown_secs)` increments errors and optionally sets
  `cooldown_until = now() + cooldown_secs`. The summary job records outcomes
  per provider call (60 s cooldown on `RateLimited`).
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

## Provider pool + FallbackChain (T-018)

- `router::pool::RouteEntry` — one `routes` row joined with its provider
  metadata (`provider_id`, `provider_name`, `base_url`, `model`,
  `temperature` from `params->>'temperature'`, `level`, `priority`, `weight`);
  never carries key material.
- `pool::load_routes(pool, tenant_id, task)` — tenant-scoped query for enabled
  providers, then ordered by `priority` asc → `weight` desc → `level` asc →
  `provider_id` asc (`pool::order_entries`).
- Breaker-aware placeholder: `HealthFilter` trait + `AllowAll` default;
  `pool::select(entries, health)` filters rejected providers preserving order.
  T-019 plugs the circuit breaker in as a `HealthFilter`.
- `router::strategy::Strategy` trait + `FallbackChain` impl: iterates
  candidates in order, shapes each `BrainRequest` from its `RouteEntry`
  (`model`, `temperature`), and returns the first opened `TokenStream`.
  `strategy::failover_on(&BrainError)` matrix: every error class
  (`RateLimited`, `AuthFailed`, `BudgetExceeded`, `ServerError`, `Timeout`,
  `StreamDropped`) moves to the next candidate; when all fail (or no
  candidates) returns `strategy::Error::LocalFallback`.
- `tests/chaos.rs`: 429 → backup serves; error matrix across all six classes;
  all fail → `LocalFallback`; priority/weight/level ordering with health
  filter skip. `tests/pool_db.rs` (runs when `DATABASE_URL` is set): tenant,
  task, disabled-provider filtering and failover order against `routes` +
  `providers`.

## Circuit breaker (T-019)

- `router::breaker::Breaker` — per-provider state machine:
  `State::{Closed, Open { until }, HalfOpen}`; `Config { failure_threshold,
  cooldown }` with 3 failures / 30 s defaults.
- Pure transitions with explicit `now: Instant`: `allow_at`,
  `record_failure_at`, `record_success_at`. Closed failures hit the threshold
  → `Open { until: now + cooldown }`; after cooldown the next `allow_at`
  admits a single half-open probe; probe success closes and resets failures,
  probe failure re-opens for a full cooldown. Extra requests while a probe is
  in flight are denied.
- Pool integration: `impl HealthFilter for Breaker` (uses `Instant::now()`),
  so `pool::select(entries, &breaker)` skips open providers in order.
- Events: every transition emits a `tracing` event (`event =
  "breaker_transition"`, `provider_id`, `transition`) and is appended to a
  bounded in-memory log (`EVENT_LOG_CAPACITY = 256`), queryable via
  `events()`, `events_for(provider_id)`, and `statuses()` (state, failure
  count, probe flag) for the future Health page.
- Tests: unit state-transition tests (threshold, cooldown boundary, single
  probe, probe success/failure, bounded log) + chaos scenario
  `chaos_open_breaker_skips_provider_for_cooldown_window`.

## Task routes + degradation ladder (T-020)

- `migrations/0002_seed_routes.{up,down}.sql`: seeds providers `openrouter`
  (`https://openrouter.ai/api/v1`, F-14) and `ollama`
  (`http://localhost:11434/v1`, F-14) plus routes for
  `Task::{Brain, Classify, Summary, Embed}` on the personal tenant
  (`brain`/`classify`/`summary`: level 1 cloud model, level 2 local model;
  `embed`: level 1 local `nomic-embed-text`). No keys are seeded.
- `router::degrade`: `Tier { level, budget: BudgetClass::{Paid, Free} }`,
  ordered `Ladder`, per-task `LadderConfig` (defaults mirror the seed routes),
  and `BudgetFlags { allow_paid }`. `Ladder::select(candidates, health, budget)`
  walks tiers best-first, skipping unhealthy providers (via `HealthFilter`) and
  `Paid` tiers when `allow_paid` is false; returns `None` when nothing usable
  remains (upstream `LocalFallback`).
- `router::pool::RouteStore`: hot-reloadable route snapshot for one tenant +
  task over a `tokio::sync::watch` channel — `load`, `current`, `reload` (DB
  re-read + notify), `subscribe`. A route row edit + `reload()` updates the
  next selection without restart; T-022 mutations call `reload`.
- Tests: `degrade` unit tests (unhealthy tier skipped, budget flag honored,
  per-task config); `tests/ladder_db.rs` (gated on `DATABASE_URL`): seed
  coverage for all four tasks + default ladder picks the expected models, and
  route edit → `reload()` → watch notification → next selection changed.

## Usage metering + CLI report (T-021)

- `router::metering::Meter` — metering hook over `usage_log`: `record(&Completion)`
  inserts one row (tenant, call/provider/key ids when known, task, model,
  in_tok, out_tok, latency_ms, `cost_est numeric(12,6)`) returning `Recorded
  { id, cost_est }`.
- `PriceConfig` — per-model USD per-million-token prices (`set`, `price_for`,
  `cost`); `Default` seeds the F-15 verified rates: `google/gemini-4-neon`
  $3/$15, `qwen/qwen3.7-flash` $0.03/$0.13; local/unknown models cost 0.
  Cost = `in * in_rate / 1e6 + out * out_rate / 1e6`.
- `drain_stream(TokenStream)` returns the concatenated text and chunk count
  (output token count) for metering a router stream.
- `report(pool, tenant_id)` aggregates `usage_log` into `ReportRow`s by UTC
  day / task / provider name (`-` when unattributed), newest day first;
  `format_report` renders the plain-text table (`DAY TASK PROVIDER CALLS
  IN_TOK OUT_TOK COST_USD`, or `(no usage)`).
- CLI: `DATABASE_URL=... cargo run -p router --bin usage-report -- [--tenant <uuid>]`
  (defaults to the personal tenant); prints the daily table to stdout.
- Tests: unit tests for cost math, stream draining, and table formatting;
  `tests/metering_db.rs` (gated on `DATABASE_URL`) runs a mock completion
  through `FallbackChain`, meters it, checks the `usage_log` row, the report
  aggregate, and the CLI output end to end.

## Budget config store (T-065)

- `budget` module: `BudgetConfig { alert_threshold, breach_action (BreachAction:
  DegradeLadder | MessageOnly | AlertOnly), tenant_caps, task_caps }` with
  `Caps { daily_usd: Option<f64>, monthly_usd: Option<f64> }`.
- `BudgetConfig::validate` enforces `0 < alert_threshold < 1`, finite positive
  caps (zero/negative/NaN rejected) and task slugs from `CAP_TASKS`
  (`brain`, `classify`, `summary`, `embed`).
- Persistence: `load(pool, tenant)` / `save(pool, tenant, &config)` on
  `budget_config` (caps stored as JSON `{"tenant": …, "tasks": {task: …}}`);
  a missing row loads as defaults (`0.8`, `degrade_ladder`, no caps).
- `BudgetStore` mirrors `policy::ModeRegistry`: `from_db`, `current()`
  (`Arc<BudgetConfig>`), `subscribe()` (watch channel) and `reload(config)`
  (validates, swaps, logs `budget_config_reloaded`, broadcasts). The T-077
  budget enforcement engine will read `current()` per completion and flip
  `degrade::BudgetFlags { allow_paid }` / message-only state on breach.

## Budget enforcement (T-077)

- `enforce` module: `Tracker` loads tenant spend from `usage_log` (UTC
  day/month windows derived from an explicit `now: SystemTime` — fake-clock
  friendly) and assesses the T-065 `Config`: reaching `alert_threshold` of a
  cap raises a `AlertKind::Threshold` alert (once per scope/window/period);
  100% is a breach. `BreachAction::DegradeLadder` flips
  `BudgetFlags { allow_paid: false }` for the scope (ladder skips paid
  tiers), `MessageOnly` enters message-only immediately, `AlertOnly` only
  alerts. A breach still present on the next assessment of a degraded scope
  escalates to `Level::MessageOnly`.
- `Decision { level (Normal|Alert|Degraded|MessageOnly), tenant: ScopeFlags
  { allow_paid, message_only }, tasks: BTreeMap<task, ScopeFlags>, alerts }`;
  `flags_for(task)` / `budget_flags(task)` merge tenant + task restrictions.
  Published via `Tracker::{current, subscribe}` (watch channel) and kept in a
  bounded `events(tenant)` log (`EVENT_LOG_CAPACITY` 256; tracing events
  `budget_alert_threshold`, `budget_breach`, `budget_level_changed`).
- `load_spend(pool, tenant, now)` and `Tracker::{new, check, assess}`; spend
  dropping below the caps on the next UTC day/month clears restrictions back
  to `Normal` and re-arms alerts for the new period.
- `degrade::Ladder::allows_level(level, flags)` filters route entries by tier
  budget class (used by the summary job hook).
- Tests: unit tests in `enforce` (80% alert dedupe, persistent-breach
  escalation, breach-action rules, task vs tenant scoping, fake-clock
  next-day recovery, monthly window) and `tests/enforce_db.rs` (exhaustion →
  degrade → free tier selected, unhealthy free tier refuses paid fallback,
  escalation, next-day recovery).
