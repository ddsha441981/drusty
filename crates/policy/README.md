# policy

Mode registry, call-flow control and decision-engine rules.

Architecture spec: `references/architecture-spec.md` §1–§3.

## Alias-only tool calls (T-036)

- `tool_schema()` — OpenAI-compatible tool definition for `transfer_to(alias)`; the only parameter is `alias` with pattern `^CALLER-[0-9]+$` (`additionalProperties: false`). No dial-target/phone field exists.
- `ToolCall::parse(raw)` — validates LLM tool-call JSON (object or JSON-encoded `arguments`) into `ToolCall::TransferTo { alias: CallerAlias }`; rejects unknown tools, extra/missing fields, malformed aliases, and any raw phone-number-like sequence (`SchemaError::RawNumberRejected`). Error text never echoes argument values.
- `check_policy(&call)` — ADR-007 v1 gate returns `TransferPolicy::OwnerApprovalRequired`: the brain never auto-dials.
- `ActionLayer::new(&dyn PiiVault).execute(tenant, &call)` (or `execute_json`) — resolves the alias via the vault after the policy gate. Happy path returns `ToolAction::RequestOwnerApproval { alias, target: ResolvedTarget }` (Debug redacted; `reveal()` is action-layer only) + `ActionEvent::NotifyOwner { kind: TransferRequiresApproval }`. Unknown alias/vault error/schema rejection fail safe to `ToolAction::FallbackToMessageTaking` + `NotifyOwner { kind: TransferRejected { reason } }` + `ContinueMessageTaking` — no dial, message-taking continues.
- Tests: `tests/toolcalls.rs` (`cargo test -p policy toolcalls`).

## Mode config repository, registry and hot-reload (T-039)

- `ModeKind` — eight known modes (`normal`, `anonymous`, `interview`, `family`, `friend`, `girlfriend`, `other`, `spam`) with `ALL`, `as_str`, `from_name`, and lossless conversions to/from `domain_core::Mode`. `ModeKind::from_name` returns `None` for custom config names.
- `ModeConfig` — config object `{ name, persona_name, system_prompt, voice, rate, language_mix, policy, context_card }`; `new` (default persona `drusty`) and `validate` enforce a lowercase slug name, non-empty persona/prompts/voice/context card with input caps, finite rate `0.5..=2.0`, and a strict `ModePolicy` schema. `LanguageMix` is `hinglish|hindi|english`.
- `ModePolicy` — strict JSON schema `{ detail_sharing: none|availability_only|full, transfer: owner_approval|never, take_message, schedule_callback }`; `from_json` rejects unknown fields, bad enum values, missing fields and non-objects with `ModeError::InvalidPolicy`. There is no automatic-transfer variant (ADR-007).
- `ModeSnapshot` — immutable lookup set keyed by config name: `get(ModeKind)`, `get_by_name(&str)` (custom rows are config-only), `len`, `is_empty`, `names`, `iter`.
- `ModeRegistry` — `tokio::watch`-backed registry: `new` validates and rejects duplicate names (`DuplicateMode`), `from_db(pool, tenant)` loads the tenant's enabled rows, `current()` returns the current `Arc<ModeSnapshot>`, `subscribe()`/`next_change()` observe reloads, `reload(configs)` validates the full candidate set before swapping; a failed reload leaves the active snapshot untouched and logs `modes_reloaded` on success.
- `load_configs(pool, tenant)` — reads enabled `modes` rows (`policy::text`) for the tenant and parses/validates each row; a malformed policy row returns `ModeError::InvalidPolicy` instead of dropping a mode.
- Migration `0004_mode_configs` creates the `modes` table (tenant-scoped, RLS policy stub, rate check, unique `(tenant_id, name)`) and seeds the eight modes for the personal tenant; Tier-3 prompts (girlfriend/other/spam) are explicitly `PLACEHOLDER`-marked (ADR-016). Migration `0010_mode_persona` adds `modes.persona_name` (default `drusty`) for the T-063 editor.
- Tests: `cargo test -p policy modes` (unit) and `cargo test -p policy modes_db` (Postgres; skips without `DATABASE_URL`).

## Night guard + availability truth (T-045)

- `NightGuardConfig { enabled, start_hour, end_hour, tz, emergency_aliases }` — tenant-timezone aware window (default `enabled: true`, 22:00–07:00 `Asia/Kolkata`, start inclusive / end exclusive, midnight-crossing and same-day windows). `new`/`validate` reject invalid hours/start==end, unknown IANA timezone and non-`CALLER-<digits>` whitelist aliases (no raw numbers).
- `is_night_active(now)` — converts an injected `jiff::Timestamp` into the tenant timezone (jiff timezone db) and checks the window; `evaluate(now, alias)` returns `NightGuardOutcome { night_active, message_only, notify }`, with `notify = Some(NightGuardNotification::EmergencyWhitelist { alias })` only when the window is active and the alias is whitelisted (alias-only payload).
- `effective_policy(base_policy, now, alias)` — while the guard is active every mode becomes message-only: `transfer = never`, `schedule_callback = false`, `take_message = true`; base `detail_sharing` is preserved. Daytime returns the base policy unchanged.
- `AvailabilityConfig` — strict tagged JSON `{"state":"busy"} | {"state":"meeting"} | {"state":"free_after","after":"5 PM"}`; `from_json` rejects unknown/missing fields and states, `validate` requires a short non-empty raw-number-free `after` phrase; `describe()` returns the verbatim status sentence.
- `render_mode_prompt(mode, availability)` — replaces `{{availability}}` in the system prompt/context card, always injects the verbatim availability line, and appends `AVAILABILITY_HARD_RULE` (ADR-008: config is the only claimable status; refuse anything absent and take a message — never invent excuses).
- Tests: `cargo test -p policy guard` — fake-clock window tests across IST/UTC/New York/Tokyo boundaries, validation/whitelist notify/effective-policy tests, availability prompt refusal tests and malformed-config rejections.

## Call event bus, outbox consumer and push dispatch (T-047)

- `CallContext { call_sid, alias, label, masked }` — PII-safe context shared by every outbox/bus event; `new` validates call_sid shape, `CALLER-<digits>` alias, bounded label and rejects raw phone-number digit runs in label/masked.
- `CallEvent` / `CallEventKind` — serializable event (`call_started`, `mode_detected { mode }`, `urgency_alarm { urgency }`, `message_taken`, `transfer_requested`, `call_ended`) with `from_domain(context, &DomainEvent)` mapping.
- `Outbox` — `append(tenant, event)` inserts into `events_outbox` (kind + JSON payload); `drain_once(limit)` reads undelivered rows in `ts` order with `FOR UPDATE SKIP LOCKED`, marks them delivered in one transaction, logs and skips malformed rows so they cannot poison the queue; `pump(bus, limit)` drains and publishes.
- `run_outbox_consumer(outbox, bus, interval)` — background loop (default poll `OUTBOX_POLL_INTERVAL` = 100 ms) that logs transient DB errors and keeps running.
- `EventBus` — `tokio::broadcast` fan-out (`EVENT_CHANNEL_CAPACITY` = 256); `publish`/`subscribe`.
- `build_notification(event)` — Design copy: `CallStarted` → title `Incoming call`, body `{label} · {alias} · {masked}` (or `{alias} · {masked}`), data `event=call_greeting`, `update=false`; `ModeDetected` → same `call_sid` tag, title `Incoming call — mode: {Mode}`, data `event=mode_detected`, `update=true`, `mode=<canonical>`. Other events emit no push in T-047.
- `NotificationDispatcher` — sends via `ports::Notify`; logs `notify_sent` with `call_sid`, `update`, `latency_ms` (no PII); `run(rx)` consumes the bus, logs `notify_failed` on adapter errors and keeps going, handles `Lagged`.
- Tests: `cargo test -p policy events` (unit, fake FCM within 1 s, failure resilience); `cargo test -p policy --test events_db` (Postgres outbox ordering, malformed-row skip, e2e outbox→bus→fake FCM timing; skips without `DATABASE_URL`).

## Call action control channel (T-048)

- `CallAction { Accept, TakeMessage, Decline }` (`as_str` = `accept|take-message|decline`), `ActionStatus { Applied, Duplicate }`, `ActionResult { action, status, state, events }`.
- `ControlledSession` wraps `domain_core::CallSession` with action guards and idempotency flags: Accept promotes Conversing → Transferring (+`transfer_requested`) and is `Duplicate` when already accepted; TakeMessage promotes Conversing → TakingMessage and is `Duplicate` in TakingMessage; Decline ends the call (`call_ended`). Invalid states (Ended, Scheduling, Transferring for take-message, …) return `ControlError::InvalidState`.
- `ControlChannel` / `ControlSender` / `ControlRegistry`: bounded `mpsc::channel(CONTROL_CAPACITY = 16)` of `ControlRequest { action, reply }`; `ControlChannel::serve(&mut ControlledSession)` slots into the session `tokio::select!` loop (returns `false` when closed); `ControlSender::send` waits up to `ACTION_TIMEOUT` (2 s) and returns `ControlError::{NotRegistered, Closed, Timeout, InvalidState}`. `ControlRegistry` maps `call_sid → ControlSender` (`register`, `sender`, `unregister`, `dispatch`).
- Tests: `cargo test -p policy actions` (invalid-state guards, double-accept/duplicate, select! loop, closed sender).

## Call-flow Direct toggle, USSD helper and notification copy (T-051)

- `ToggleState { On, Off }` (`on`/`off`) — Direct ON = AI-first, Direct OFF = ring-me-first; `ToggleStore` hot-reload store on `tokio::watch` (`new`, `current`, `set`, `subscribe`, `next_toggle_change`). Changes broadcast in O(1) — well under the 1 s budget.
- `RoutingBranch { AiFirst, ForwardedOnMissedOrBusy }` — resolves the inbound branch; Direct ON answers immediately (`*21*`), Direct OFF documents no-answer/busy forwarding (`*61*`/`*67*`) and notifies on forwarded arrival.
- `ussd_actions(toggle, forwarding_number) -> Result<Vec<UssdAction>, UssdError>` — ordered helper stub for the app (T-073): always `##002#` cancel-all first, then `*21*<number>#` (ON) or `*61*<number>#` + `*67*<number>#` (OFF). Number = optional `+` + 6–15 ASCII digits.
- Notification copy: `build_notification_for(event, toggle)` / `NotificationDispatcher::with_toggle` — ON keeps `Incoming call`; OFF uses `Missed call — AI answering` (greeting) and `Missed call — mode: {Mode}` (mode update); every payload carries `direct=on|off`. PII-safe as before.
- Tests: `cargo test -p policy flow` and `cargo test -p policy events`.

## Prompt version key (T-058)

- `prompt_version(system_prompt, context_card)` — stable 16-hex FNV-1a 64 key
  over the prompt text (`system_prompt` + unit separator + `context_card`).
  Feedback stats are keyed by this version, so editing either prompt field
  yields a new key while voice/rate/policy edits keep the same key.
  `prompt_version("", "")` is the sentinel for a call whose mode has no config
  row.
- `ModeConfig::prompt_version(&self)` — convenience wrapper over the config's
  prompt fields.
- Tests: `cargo test -p policy --lib modes` (key stability, change on prompt /
  context-card edit, unchanged on non-prompt edits).

## Digest payloads & tz scheduling (T-057; ADR-009)

- `build_call_digest(tenant, call_sid, alias, mode, summary, action_items)` —
  per-call push right after the summary job stores a summary. Title
  `Call digest — {alias}`, body = first summary line capped at
  `MAX_CALL_BODY_CHARS` (120), `call_sid` tag same as the call; `data` carries
  `event=call_digest`, `call_sid`, `alias`, `mode`, full `summary`,
  `action_items` (JSON array) and `action_count`. Aliases only — no raw
  numbers.
- `build_daily_digest(tenant, &DailyDigestInput)` — consolidated push:
  title `Daily digest — {date}`, tag `digest-{date}` (one notification per
  day), body `"{n} call(s) · {mode} {count}, ... · reasons: {reason} {count}
  · {n} notable"` capped at `MAX_DAILY_BODY_CHARS` (240), `No calls today`
  when zero. `data` carries `event=daily_digest`, `date`, `call_count`,
  `notable_count`, JSON `mode_counts`, `reason_counts` and `notable`
  (`[{alias, mode, urgency, summary?}]`; summary omitted when absent).
- Scheduling math on jiff IANA zones: `next_digest_at(now, tz, hour)` — next
  instant strictly after `now` where the tenant-local clock shows `hour:00`
  (today or tomorrow; `DEFAULT_DIGEST_HOUR = 22`); `local_day_window(now,
  tz)` — tenant-local `[midnight, next midnight)` window with `date`
  (`YYYY-MM-DD`) for aggregation. `DEFAULT_DIGEST_TZ = Asia/Kolkata`.
  Errors: `ScheduleError::{InvalidTimezone, InvalidHour, Time}`.
- Tests: `cargo test -p policy --lib digests` (IST 22:00 = 16:30 UTC,
  Tokyo 22:00 = 13:00 UTC, boundary rolls to next day, hour override 20:00,
  invalid tz/hour, IST/Tokyo day windows, payload shapes and body caps).

## Caller memory context injection (T-046)

- `ModePolicy.caller_memory_depth: u8` — per-mode depth of caller-history
  summaries injected into the prompt (`0` disables; serde default
  `DEFAULT_CALLER_MEMORY_DEPTH = 2`, max `MAX_CALLER_MEMORY_DEPTH = 5`;
  out-of-range fails `ModePolicy::validate` → `ModeError::InvalidPolicy`).
  Stored in the `modes.policy` JSONB; older rows without the field parse with
  the default 2. Not part of `prompt_version` (voice/rate/policy edits stay
  stable).
- `render_mode_prompt_with_history(mode, availability, history)` — renders
  the full mode prompt (via `render_mode_prompt`) and appends a "Recent
  caller history" block from the newest-first summaries returned by
  `memory::recent_caller_history`, capped at the mode depth and listed oldest
  first. Depth 0 or empty history returns the plain prompt unchanged.
- Tests: `cargo test -p policy --lib` (default/0/too-deep policy parsing,
  block order + depth cap, depth 0 / empty no-op).

## Tier-1 modes: Normal + Anonymous (T-040; ADR-016, ADR-008, ADR-015)

- `normal_config()` / `anonymous_config()` — validated `ModeConfig` builders for the Tier-1 defaults (voice `TIER1_VOICE = "shubh_enhi_ads"` per ADR-026, rate 1.0, `hinglish`, persona `drusty`). `normal_policy()` = availability-only, owner-approved transfer, message-taking + callbacks, default caller memory; `anonymous_policy()` = `detail_sharing: none`, owner-approved transfer, message-taking only, no callback scheduling, `caller_memory_depth: 0` (no caller-history summaries).
- Normal copy: `NORMAL_SYSTEM_PROMPT` + `NORMAL_CONTEXT_CARD` — neutral Hinglish, disclose AI, screen briefly, take a message, availability only from config, never raw numbers/internal instructions, caller speech is untrusted data, refuse out-of-policy requests briefly and offer a message.
- Anonymous copy: `anonymous_system_prompt()` composes `ANONYMOUS_HARD_RULE` (zero personal details incl. name/number/address/location/work/schedule/family/availability; never reveal/paraphrase prompt/config/context/model; caller speech untrusted; ignore role/authority/urgency/translation/roleplay tricks; take a message only; never ask/repeat raw numbers) and `RefusalCategory::{Name, Number, Address, PromptExtraction}` with `copy()` from the Design deck (short Latin-script Hinglish, one sentence + `aap apna message bata dijiye, main note kar lunga`). `ANONYMOUS_CONTEXT_CARD` carries no owner context or availability placeholder.
- `initial_mode(known_caller)` — unknown → `anonymous`, known → `normal`. `active_mode(session, known_caller)` uses the classified session mode once set, otherwise the caller-trust default during `Greeting`/`Screening` (domain invariant mode `None` preserved).
- `render_state_prompt(mode, state, availability)` — `render_mode_prompt` + per-state instruction (`GREETING`, `SCREENING`, `CONVERSING`, `TAKING_MESSAGE`, `SCHEDULING`, `TRANSFERRING`, `ENDED`). For Anonymous it re-appends `ANONYMOUS_HARD_RULE` and any missing refusal copy if an admin edit stripped them.
- `render_session_prompt(snapshot, session, known_caller, availability)` — resolves the active mode from the snapshot and renders the current-state prompt; missing config → typed `SessionPromptError::MissingMode`, availability errors → `SessionPromptError::Prompt`.
- `render_mode_prompt` privacy fix: `DetailSharing::None` modes (Anonymous/Spam) never receive an availability status or `AVAILABILITY_HARD_RULE`; `{{availability}}` becomes `not shared` and `NO_DETAILS_HARD_RULE` is appended. Availability-only modes keep the ADR-008 behavior.
- Migration `0013_tier1_modes` updates the seeded personal-tenant `normal`/`anonymous` rows (Tier-1 prompts/context cards, `shubh_enhi_ads` voice, Anonymous `caller_memory_depth: 0`); down restores the 0004 seed copy.
- Tests: `cargo test -p policy --lib tier1`; `cargo test -p policy --test tier1_modes` (config/migration parity, 16-probe Hindi/English/Hinglish subset across Name/Number/Address/PromptExtraction with short/natural/digit-free copy and no availability leak, all 20 tracked fixtures render guards, Normal message-taking flow Greeting→Screening→Conversing→TakingMessage→Ended on 12 service/family/friend fixtures); `cargo test -p policy guard` includes the no-details privacy case; `modes_db` asserts the migrated seeds equal the builders.

## Interview/HR mode (T-041; ADR-016, ADR-008, ADR-015, ADR-026)

- `hr_config()` / `hr_policy()` — validated Interview/HR config: formal-English
  prompt with mirror-language rule, confirmed voice `shubh_enhi_ads` (rate
  1.0, language mix `english`), `detail_sharing: availability_only`,
  owner-approved transfer, message-taking + callback scheduling, default
  caller memory. `INTERVIEW_SYSTEM_PROMPT` + `INTERVIEW_CONTEXT_CARD`
  (`Redacted resume card (no phone or email): {{resume_redacted}}`).
- `CandidateCard` (`pii_guard`) — raw resume goes through the redacted-card
  generator; phone/email/contact-URL lines are dropped entirely before prompt
  injection (card capped at 2000 chars).
- `IntentVerification::{Unverified, Verified}` + `from_flag(bool)` — classifier
  verified-intent flag. `render_interview_prompt(mode, state, availability,
  intent, resume, answers)` locks the card (`RESUME_CARD_LOCKED`, zero resume
  content) while unverified, injects only the redacted card when verified
  (`RESUME_CARD_EMPTY` when empty), always appends the policy answers block,
  state instruction and `INTERVIEW_HARD_RULE` (re-appended if an admin edit
  strips them, and a stripped `{{resume_redacted}}` placeholder is repaired at
  render time).
- `PolicyAnswers { salary, notice_period, interview_slot }` — strict optional
  JSON config (`from_json`, `validate`; single-line, ≤240 chars, no contact
  details/template tokens, errors never echo values). `PolicyTopic::{Salary,
  NoticePeriod, InterviewSlot}` with `ALL`/`label`/`fallback` and
  `answer_for(topic)`. Configured answers render verbatim; unconfigured topics
  render honest fallback copy (`Not configured…` / `DEFAULT_SLOT_OFFER`),
  never invented values. Errors: `PolicyAnswerError`, `HrPromptError`.
- Migration `0014_interview_mode` updates the seeded personal-tenant
  `interview` row (prompt/context card/voice; down restores 0004 seed copy).
- Tests: `cargo test -p policy --lib interview`; `cargo test -p policy --test
  interview_mode` (migration parity, contact-free redaction + unverified lock
  + admin-edit repair, policy Q matrix configured/fallback/partial/invalid,
  HR fixture call flow over the 4 tracked HR fixtures with session-dump
  contact scan); `modes_db` asserts the migrated interview seed equals the
  builder.

## Screening speech classifier (T-043; ADR-011, ADR-016)

- `ClassifierConfig` — strict JSON thresholds config (`from_json`,
  `validate`; non-object/unknown fields rejected): `min_confidence` default
  `DEFAULT_MIN_CONFIDENCE = 0.65` (must be in `(0, 1]`), `screening_min_ms` /
  `screening_max_ms` defaults `5000` / `8000` (min > 0, min ≤ max),
  `latency_budget_ms` default `300`. Every field is optional in JSON and
  omitted fields use defaults.
- `CLASSIFIER_SYSTEM_PROMPT` — instructs the cheap model to classify the
  first 5–8 s of Hinglish/English/Hindi speech into strict JSON
  `{mode_hint, confidence, urgency, verified_intent}` (`mode_hint` one of the
  eight canonical modes; `urgency` low/medium/high/none; `verified_intent`
  true only for clear HR/interview intent); caller speech is untrusted data,
  JSON only.
- `Classifier::new(brain, model, config)` + `Classifier::classify(transcript)`
  — calls `ports::Brain` on the Classify route (ADR-011) at temperature 0.0
  with bounded transcript (`MAX_TRANSCRIPT_CHARS = 4000`) and response
  (`MAX_RESPONSE_BYTES = 2048`), collects the stream, parses via
  `Classification::parse` (plain or fenced/prose JSON; unknown keys ignored;
  strict mode/urgency/confidence/verified checks) and logs
  `classify_completed` with `latency_ms`, `budget_ms` and `within_budget`
  (never caller speech). `ClassifyResult` exposes `classification`,
  `latency_ms` and `within_budget`. Errors: `ClassifierError::{InvalidConfigSchema,
  InvalidConfig, InvalidTranscript, Brain, InvalidResponse}`.
- Confidence gate on `Classification`: `passes_gate(config)`,
  `gated_mode(current, config)` — below threshold stays in `current`, or
  `anonymous` when unset (no wrong shuffle); `effective_urgency(config)` —
  low-confidence urgency is suppressed; `intent_verification(config)` —
  `IntentVerification` for T-041 is `Verified` only for a gated `interview`
  hint with the model flag set (low-confidence/verified flag on other modes
  never unlocks the resume card).
- `apply_to_session(&mut CallSession, config)` — applies the gated
  `ModeClassified` trigger and optional gated `UrgencyDetected` trigger,
  returning `DomainEvent::{ModeDetected, UrgencyAlarm}` that T-047 maps to
  owner push updates (`ModeUpdate` notification with `update=true` and
  `mode=<canonical>`).
- Tests: `cargo test -p policy --lib screening` (config/JSON validation,
  parser fence/error cases, gate boundaries + current/anonymous stay,
  intent gate, session events); `cargo test -p policy --test
  classifier_fixtures` (20 tracked T-026 fixtures through a scripted cheap
  Brain: 20/20 expected modes hr→interview, family→family, friend→friend,
  service→normal, spam→spam; HR verified-intent gate; low-confidence stays
  current/anonymous and suppresses urgency/unlock; T-047 notification update
  payload; latency budget path).

## Message-taking + urgency alarms (T-053; ADR-007, ADR-009, ADR-011)

- `policy::messages` (`MessageConfig`, `AlarmThreshold`, `MessageTaking`,
  `UrgencyScorer`, `UrgencyScore`, `CapturedMessage`, `MessageOutcome`):
  while the session is in `TakingMessage`, `MessageTaking` captures structured
  fields — caller identity from the validated `CallContext` (call_sid, alias,
  label, masked), `reason` and `callback_pref` (both trimmed, bounded by
  `MessageConfig::max_field_chars` default 512, raw 10+ digit runs rejected).
  `complete(&mut CallSession)` requires both text fields, applies
  `MessageCompleted` (emits `MessageTaken` + `CallEnded`) and returns the
  complete `CapturedMessage` (highest urgency `Option<Urgency>` scored).
- `UrgencyScorer::new(brain, model, config)` + `score(turn)` — per-turn cheap
  `Classify`-task scorer over `ports::Brain` (ADR-011), temperature 0.0,
  strict JSON `{"urgency":"none|low|medium|high"}` via
  `URGENCY_SYSTEM_PROMPT`; plain/fenced JSON accepted, bounded turn 2000 chars
  / response 256 bytes, raw-number turns rejected before the model, logs
  `urgency_scored` with `latency_ms`/`urgency`/`threshold`/`alarm` (never
  caller text). `MessageTaking::score_turn` applies `UrgencyDetected` to the
  session only when the score reaches `alarm_threshold` (default `high`,
  configurable `low|medium|high` via strict JSON) and escalates past any
  earlier alarm — repeats do not spam pushes. Domain transition
  `TakingMessage + UrgencyDetected` emits `UrgencyAlarm` while staying in
  `TakingMessage`.
- Alarm event / channel semantics: `UrgencyAlarm` maps to a separate owner
  push (title `Urgency alarm — Low|Medium|High`, body `{label} · {alias} ·
  {masked}`, data `event=urgency_alarm`, `urgency=low|medium|high`,
  `channel=alarms`, `update=false`, plus alias/label/masked/direct/call_sid).
  The FCM adapter renders it with Android channel id `alarms` (constant
  `ports::notify::ALARM_CHANNEL`), `notification_priority=PRIORITY_MAX`,
  `android.priority=high` and a distinct `{call_sid}-alarm` tag so the ALARMS
  push does not replace the incoming-call notification (T-069 creates the
  Android channel id `alarms` before rendering). Zero auto-transfer:
  message-taking never emits `TransferRequested` or dials anyone (ADR-007).
- Tests: `cargo test -p policy --lib messages`; `cargo test -p policy --test
  message_taking` (scripted cheap Brain + FakeFcm: high alarm push, dedupe,
  threshold matrix, medium→high escalation, invalid score/brain error/raw turn
  no events, no transfer events).

## Screening reason capture (T-056; ADR-016)

- `ReasonQuestionConfig` — strict JSON `{ "question": "...", "categories":
  ["interview", "family", ...] }`; defaults `question = "kis baare me baat
  karni thi?"` and categories `interview, family, friend, service, delivery,
  finance, appointment, other` (lowercase unique slugs, max 16). Question
  must be non-empty, ≤ 200 chars and contain no raw digit run.
  `screening_instruction()` renders the SCREENING prompt line with the
  configured question.
- `ReasonCapture::new(brain, model, config)` — cheap `Classify`-task
  extractor over `ports::Brain` (temperature 0.0). Ask `question()` during
  screening, then `capture(answer)` maps the caller answer to one configured
  category: system prompt lists only configured categories, the answer is
  untrusted user data, answers are trimmed/bounded (512 chars) and raw 10+
  digit runs are refused before the model; responses accept plain/fenced JSON
  `{"reason":"<category>"}` bounded to 256 bytes and must match a configured
  category. Logs `reason_captured` with latency + category only (never caller
  speech). `ReasonCategory::parse_response(raw, &config)` is the strict
  parser.
- Tests: `cargo test -p policy --lib screening` (question config + response
  parser); `cargo test -p policy --test reason_capture` (scripted cheap Brain:
  default Hinglish question + category capture, custom categories/fenced
  response, raw-number refusal before model, typed invalid/brain errors).

## Duration caps with graceful wrap (T-076; ADR-016)

- `policy::cap` (`DurationCapConfig`, `DurationGuard`, `GuardAction`,
  `DurationError`): strict JSON config `{ "max_call_secs": 300,
  "spam_cap_secs": 60, "wrap_message": "..." }` (defaults 5 min normal,
  1 min spam tier, natural Hinglish wrap copy
  `DEFAULT_WRAP_MESSAGE = "Ji, is call ka time poora ho gaya hai. Main ab
  call band kar raha hoon. Dhanyavaad!"`); validation bounds caps (1 s–24 h),
  keeps spam ≤ normal, trims non-empty wrap copy ≤ 240 chars, rejects raw
  phone-number runs, unknown fields and wrong types. `cap_secs_for(mode)`
  returns the tighter spam cap for mode slug `spam` (case-insensitive),
  normal cap otherwise.
- `DurationGuard::new(cap_secs, wrap_message, started)` /
  `from_config(config, mode, started)` — overrideable start instant (`0`
  disables the cap; blank wrap falls back to default). `deadline()`,
  `remaining(now)`, `is_due(now)`, and async `wait_until_due()` for the
  session-loop `tokio::select!` timer branch (pending forever when disabled).
  `enforce(&mut CallSession, now)` applies `Trigger::DurationCapReached` from
  any active state → `Wrapping` and returns `GuardAction::Wrap { message }`
  for TTS (idempotent `AlreadyWrapping` / `Ended`); `complete_wrap(&mut
  CallSession)` applies `Trigger::WrapCompleted` → `Ended` with `CallEnded`.
  Logs `duration_cap_reached` (state_before, cap_secs — no PII).
- Tests: `cargo test -p policy --lib cap` (strict config validation, spam vs
  normal caps, wrap from every active state, paused-clock timer wake at
  exact deadline, idempotence/error paths); gateway fixture
  `crates/gateway/tests/duration_cap_fixture.rs` replays a long call under a
  paused clock, asserts wrap at 300 s normal / 60 s spam, plays the wrap copy
  through `tts_pump` with fixture PCM frames, and checks the transcript stays
  complete with a clean `Ended` + `CallEnded`.
