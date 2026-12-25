# memory

Call transcripts, summaries and caller history (tenant-scoped).

Architecture spec: `references/architecture-spec.md` §1–§3.

## Scrubbed transcripts + owner export (T-037)

- `TranscriptStore::append(tenant, call_id, role, text)` — every write goes
  through `PiiVault::scrub_text` before SQL and inserts only `text_masked`;
  scrubbed output that still contains a raw 10+ digit run is refused
  (`Error::UnscrubbedText`) and nothing is written. Roles: `caller`,
  `assistant`, `system`.
- Re-id map: the vault boundary (`pii_guard::Vault` encrypted `pii_map`, or
  in-memory per-call `MemoryVault`) — no plaintext re-id table/column.
- `export_call(pool, tenant, call_id, authenticated, vault)` — masked-only by
  default (`masked: true`); only when `authenticated` and a vault is supplied
  are `CALLER-n` alias tokens resolved to raw numbers for the owner
  (`masked: false`); resolution failures leave the alias masked.
- G8 tests (`tests/storage_g8.rs`, need `DATABASE_URL`): fixture writes,
  `SELECT text_masked` + row-dump grep for zero raw sequences, schema re-id/raw
  column absence, unauth/auth export, malicious raw vault refusal.

## Contact labels + deterministic lookup (T-042)

- `ContactLabel { alias, label, pinned_mode }` — alias-based row shape (`Serialize` safe: alias/label/pinned only). `ContactLabel::new` trims fields and validates: alias must be `CALLER-<digits>`, label non-empty/≤64 chars and free of raw 10+ digit runs, `pinned_mode` is an optional lowercase mode-config slug (known 8 modes or config-only custom modes).
- `LabelStore::new(pool)` — CRUD over `contact_labels`: `upsert`, `get`, `list`, `delete`; every read validates stored rows; `get`/`lookup`/`delete` reject raw-number aliases with `Error::InvalidAlias`.
- `LabelStore::lookup(tenant, alias)` — deterministic number-first lookup returning `LabelLookup { alias, label, pinned_mode, mode }`: `pinned_mode` wins, else case-insensitive `mode_for_label` mapping (`family`, `friend`, `girlfriend`, `interview`/`hr`, canonical mode names); unknown labels return the label with `mode: None`; unknown alias returns `None`. Runs before any speech classifier (ADR-016).
- `LabelStore::import_aliases(tenant, entries)` — import stub for companion-app contact sync (T-072): validates every alias-only entry first and upserts all rows in one transaction (atomic; returns count).
- `scripts/seed-contact-labels.sql` — idempotent personal-tenant seed of `CALLER-1`…`CALLER-4` labels with one pinned mode, aliases only.
- Tests: `cargo test -p memory labels` (unit validation/mapping/Serialize + Postgres CRUD/lookup/import/raw rejection; skips DB test without `DATABASE_URL`).

## Session-end persistence + search helpers (T-054)

- `persist_session_end(pool, vault, tenant, &CallEnd)` — atomically upserts
  the `calls` row keyed by `(tenant_id, call_sid)` (completes the T-038
  consent-note row: call_sid, alias, mode, flow, started_at, ended_at,
  consent_note, urgency_max) and inserts all transcript lines in one
  transaction. Every line passes `PiiVault::scrub_text`; a surviving raw
  10+ digit run aborts the whole write (`Error::UnscrubbedText`) before any
  SQL (G8). `CallEnd` validates call_sid, alias, lowercase mode/flow slugs,
  non-blank bounded consent note (no raw digits), `urgency_max` 0..=3
  (0 none, 1 low, 2 medium, 3 high) and ended_at >= started_at.
- `CallRecord { id, call_sid, alias, mode, flow, started_at, ended_at,
  consent_note, urgency_max, summary, action_items, reason }` — persisted/listed
  row (alias-only, PII-safe). `summary`/`action_items` added by T-055,
  `reason` (nullable owner-facing reason) added by T-064; all row SELECTs
  include them.
- Query helpers: `list_recent(pool, tenant, limit)` newest first,
  `recent_for_alias(pool, tenant, alias, limit)`, `call_transcripts(pool,
  tenant, call_id)` chronological scrubbed rows, `search_transcripts(pool,
  tenant, query, limit)` full-text search (`to_tsvector('simple',
  text_masked) @@ plainto_tsquery('simple', query)`) joined with call
  metadata; raw-number search terms are rejected (`Error::RawNumberRejected`).
  Limits clamp to 1..=200.
- Migration `0005_search_indexes` adds `calls (tenant_id, alias, started_at
  DESC)`, `calls (tenant_id, started_at DESC)` and `transcripts (tenant_id, ts
  DESC)` indices (transcript GIN index already in baseline).
- Tests: `cargo test -p memory --test calls_db` (skips without `DATABASE_URL`):
  pre-existing consent row upsert + both tables persisted + scrub + G8 dump +
  list/alias/search; raw-vault refusal leaves `calls` empty.

## Post-call summary job (T-055)

- `memory::summaries` — `SUMMARY_SYSTEM_PROMPT` (transcript is data-only, JSON-only
  output, no phone numbers) + `build_prompt(mode, &[Transcript])` (mode header +
  scrubbed `role: text` lines, bounded to `MAX_PROMPT_TRANSCRIPT_CHARS` 8000
  chars with `...(truncated)`).
- `parse_summary(raw)` — parses plain or code-fenced JSON into
  `CallSummary { summary, action_items }`: up to 3 non-empty summary lines
  (≤ 600 chars), ≤ 10 trimmed action items (≤ 200 chars each), missing
  `action_items` → `[]`; rejects bad JSON/shape and any raw 10+ digit run
  (`Error::InvalidSummary`).
- `save_summary(pool, tenant, call_id, &CallSummary)` — validates, stores
  `calls.summary` + `calls.action_items` (migration `0006_call_summaries`, jsonb
  array check) and mirrors the summary text into a `caller_history` row for
  T-046 in one transaction. Idempotent per call: only the first write when
  `summary IS NULL` stores and inserts history (`Ok(true)`); repeats are no-ops
  (`Ok(false)`); unknown call → `Error::CallNotFound`.
- `call_by_sid(pool, tenant, call_sid)` — lookup helper; `CallRecord` now
  carries `summary: Option<String>` and `action_items: Vec<String>` on every
  read (`persist_session_end`, `list_recent`, `recent_for_alias`, `call_by_sid`).
- Tests: `cargo test -p memory summaries` (parse/normalize/reject, prompt
  truncation) and `cargo test -p memory --test calls_db` with `DATABASE_URL`.

## Feedback storage & outcome stats (T-058)

- Migration `0007_call_feedback`: `call_feedback` table (`tenant_id NOT NULL`,
  `UNIQUE (tenant_id, call_id)`, `rating CHECK IN ('up','down')`, RLS
  `tenant_isolation`, index `(tenant_id, mode, prompt_version)`).
- `memory::feedback` — `Rating { Up, Down }` (`as_str` / `parse` = `up|down`),
  `save_rating(pool, tenant, call_id, prompt_version, rating)` upserts the
  single row per call (mode taken from the `calls` row; unknown call →
  `Error::CallNotFound`; re-rating overwrites rating/version), and
  `outcome_stats(pool, tenant)` returns `OutcomeStats { modes, monthly }`:
  - `ModeOutcome { mode, prompt_version, up, down, total, up_rate_bps }` —
    buckets grouped by `(mode, prompt_version)` sorted by mode then version;
    `up_rate_bps` is half-up basis points (10 000 = 100%, 0 when total is 0).
  - `MonthlyOutcome { month, up, down, total }` — UTC `YYYY-MM` rollup grouped
    by `created_at`, oldest first.
- `call_by_id(pool, tenant, call_id)` — lookup helper used by the feedback
  endpoint.
- Tests: unit math in `crates/memory/src/feedback.rs`; `cargo test -p memory
  --test feedback_db` (skips without `DATABASE_URL`) covers upsert, re-rating,
  version-key buckets, monthly rollup, CallNotFound and tenant isolation.

## Daily digest aggregation (T-057)

- `memory::digests::daily_stats(pool, tenant, start, end)` — aggregates the
  `calls` rows with `start <= started_at < end` (UTC instants supplied by
  `policy::local_day_window`): `total_calls`, `by_mode` and `by_reason`
  counts (blank reasons ignored, sorted maps) and up to
  `MAX_NOTABLE_CALLS` (10) notable calls (`urgency_max >= NOTABLE_URGENCY`
  = 2, oldest first) with alias, mode, max urgency, optional summary and
  parsed `action_items`. Tenant-scoped; `action_items` that fail to parse
  surface as `Error::InvalidStoredField`.
- Tests: `cargo test -p memory --test digests_db` (skips without
  `DATABASE_URL`): IST-day window boundaries, mode/reason breakdown, notable
  ordering with summary + action items, out-of-window rows excluded, empty
  window yields defaults.

## Retention & orphan cleanup (T-059; ADR-009)

- Migration `0008_retention_runs`: `retention_runs` table (`tenant_id NOT NULL`,
  RLS `tenant_isolation`, index `(tenant_id, run_at DESC)`) recording each
  cleanup run's timestamp + deletion counts for the Health API.
- `memory::retention::enforce(pool, tenant, days, now)` — one transaction
  deletes, scoped to the tenant: transcripts of calls with
  `started_at < now - days`, those calls, `caller_history` rows with
  `ts < now - days` or a blank alias, and delivered `events_outbox` rows;
  inserts the run into `retention_runs` and returns
  `CleanupReport { run_at, calls_deleted, transcripts_deleted,
  history_deleted, outbox_deleted }`. `days == 0` →
  `Error::InvalidRetentionDays`. `DEFAULT_RETENTION_DAYS = 30`.
- `memory::retention::latest_run(pool, tenant)` — newest recorded run (or
  `None`) for the Health API.
- Tests: `cargo test -p memory --test retention_db` (skips without
  `DATABASE_URL`): cutoff boundaries, expired vs fresh rows, blank-alias
  orphan, delivered vs undelivered outbox, tenant isolation, zero-days
  rejection, recorded run via `latest_run`.

## Caller memory query (T-046)

- `memory::summaries::recent_caller_history(pool, tenant, alias, limit)` —
  latest `caller_history` summaries for one `CALLER-<digits>` alias, newest
  first, used to inject the last `caller_memory_depth` summaries into the
  next call's mode prompt. `limit` is capped at `MAX_CALLER_MEMORY_SUMMARIES`
  (5); `0` returns empty without SQL; invalid alias → `Error::InvalidAlias`.
  Rows come from `save_summary` (T-055) and age out with the T-059 retention
  job.
- Tests: `cargo test -p memory --test caller_memory_db` (ordering, depth 0,
  cap, tenant isolation, invalid alias, save_summary visibility); two-call
  prompt fixture lives in `crates/admin-api/tests/caller_memory_db.rs`.

## Message-taking persistence (T-053; ADR-007, ADR-009)

- Migration `0015_messages`: `messages` table (`tenant_id NOT NULL`, `call_id
  REFERENCES calls(id) ON DELETE CASCADE`, `alias`, nullable `label`,
  `masked`, `reason`, `callback_pref`, `urgency 0..=3`, `consent_note NOT NULL`,
  `created_at`, `UNIQUE (tenant_id, call_id)`, RLS `tenant_isolation`,
  index `(tenant_id, created_at DESC)`).
- `save_message(pool, vault, tenant, &NewMessage)` — requires the call's
  existing T-038 consent row (`Error::CallNotFound` otherwise), copies its
  `consent_note` onto the message, scrubs `reason`/`callback_pref` via
  `PiiVault::scrub_text` and refuses surviving raw 10+ digit runs
  (`Error::UnscrubbedText`) before SQL; validates alias/label/masked/urgency
  and call/alias match. Upserts one row per call and raises the digest hook
  `calls.urgency_max = GREATEST(calls.urgency_max, urgency)` so T-057 daily
  notable calls include it. Returns `MessageRecord { id, call_id, call_sid,
  alias, label, masked, reason, callback_pref, urgency, consent_note,
  created_at }`.
- `message_by_call_sid(pool, tenant, call_sid)` — read helper returning the
  complete stored message row. No new `calls.reason` write here (T-056 owns
  reason capture/aggregation).
- Tests: `cargo test -p memory --test messages_db` (skips without
  `DATABASE_URL`): complete fixture row with consent note, scrub, digest
  `daily_stats` notable hook, idempotent re-save keeping max urgency, missing
  call / invalid field / raw-vault refusal.

## Reason capture persistence (T-056; ADR-009, ADR-016)

- `set_call_reason(pool, vault, tenant, call_sid, reason)` — writes the
  screening-captured reason category onto an existing consent call row
  (`Error::CallNotFound` when absent), validates call_sid and a non-empty
  bounded reason (≤ `MAX_REASON_CHARS` 1024), scrubs through
  `PiiVault::scrub_text` and refuses surviving raw 10+ digit runs
  (`Error::UnscrubbedText`) before SQL; returns the updated `CallRecord`.
- Digest aggregation reuses T-057 `daily_stats`: `DailyStats.by_reason`
  groups non-blank `calls.reason` values (captured category slugs) inside the
  tenant-local day window, so the daily digest `reason_counts` reflects
  category counts. `calls.reason` is returned by `call_by_sid` /
  `list_recent` / admin calls API for the panel detail view.
- Tests: `cargo test -p memory --test reasons_db` (skips without
  `DATABASE_URL`): fixture calls with categories stored and aggregated
  (`interview` x2, `family` x1), free-text raw-number reason scrubbed,
  missing-call/blank/too-long/raw-vault refusals leave the row unchanged.
