# gateway

Call gateway: TwiML webhook, Media Streams WebSocket and session orchestration.

## Config (T-005)

`src/config.rs` — typed, layered config with `tokio::watch` hot-reload.

- Resolution chain: `tenant override → owner prefs → mode defaults → code defaults`
  (v1 wires code defaults + mode defaults; the `Overlay` type serves all layers).
- `Store::reload(layers)` re-resolves and broadcasts a new snapshot; subscribers
  read via `subscribe()` / `next_change()`.
- Voice copy (T-031): `silence_prompt_secs` (default 5, `0` disables),
  `silence_prompt`, `fillers` (Hinglish filler bank), and per-mode
  `[mode_copy.<mode>]` overrides (`silence_prompt_secs`, `silence_prompt`,
  `fillers`); `Config::copy_for(mode)` resolves base + override with
  blank/empty fallback to defaults (ADR-008/009). Legacy `filler = "..."` is
  still accepted as a one-phrase bank; `fillers` wins in the same layer.
- Duration caps (T-076): `max_call_duration_secs` (default 300),
  `spam_max_call_duration_secs` (default 60, tighter spam-tier cap),
  `wrap_message` (default natural Hinglish wrap copy); `CopyDeck` carries the
  resolved per-mode `max_call_duration_secs` + `wrap_message`
  (`copy_for(Some("spam"))` selects the spam cap, blank wrap falls back to
  default).
- Secrets (`MASTER_KEY`, `DATABASE_URL`, `ADMIN_PASSWORD`) come from env only
  (`Secrets::from_env`); config overlays reject unknown keys.
- Admin-api override path (later): validate payload → `Overlay` → persist
  override layer → rebuild layer list → `Store::reload`.

Architecture spec: `references/architecture-spec.md` §6.

## Media Streams WS (T-011)

`GET /gateway/media/{call_sid}` (WebSocket upgrade; `call_sid` must be 1–64
ASCII alphanumerics). Implements the verified F-06 protocol
(`references/telephony-twilio.md` §2):

- `src/media.rs` — JSON frame parser/serializer (`connected`, `start`,
  `media`, `stop`, `mark`), `SessionContext::bootstrap` from the `start`
  custom parameters (`tenant`, `session`) cross-checked against the path
  `call_sid`, and the bounded-channel pump. Malformed/unknown frames are
  rejected with typed errors and logged — never panicked.
- `src/mulaw.rs` — G.711 μ-law codec (std-only, no `unsafe`): base64 μ-law
  8 kHz ↔ PCM i16; 20 ms ≈ 160 bytes per frame.
- Bounded channels: `INBOUND_CAPACITY = 32` frames (≈ 640 ms) and
  `OUTBOUND_CAPACITY = 64` frames (≈ 1.28 s, headroom for the T-012 echo
  delay). Inbound back-pressures WS reads when full.
- App wiring: `media::router(factory)`; the factory receives the
  `SessionContext` plus bounded inbound (`AudioFrame` PCM i16) / outbound
  (`Outbound::Audio` | `Outbound::Mark`) channels. `media::noop_factory()`
  is the T-011 placeholder (drains audio, holds the stream open until `stop`);
  T-012 supplies the echo loop.

Env: `GATEWAY_PUBLIC_URL` must be `https://...` — the T-010 webhook derives
`wss://{host}/gateway/media/{call_sid}` from it.

## Echo bot (T-012)

`src/echo.rs` — the session app wired into `media::router` by `echo::factory(delay)`:

- `DelayQueue`: bounded FIFO delay line (`MAX_QUEUED_FRAMES = 64`, oldest
  dropped when full) releasing each frame `delay` after arrival.
- `echo::run`: reads inbound `AudioFrame`s, queues them, and sends one
  `Outbound::Audio` per 20 ms tick (`FRAME_INTERVAL`) — paced playout, never a
  burst. Default delay `GATEWAY_ECHO_DELAY_MS` = 1000 ms.
- Stage timer: every 50 echoed frames logs `echo latency` with `frames_echoed`,
  `max_latency_ms`, `budget_ms = 300`, `within_budget` (processing latency
  excluding the deliberate delay); over budget logs `event =
  "latency_budget_exceeded"` at WARN.
- No business logic — pure loopback plumbing proof (pipeline arrives EPIC-04).

## Inbound webhook + owner loop guard (T-010, T-014)

`POST /telephony/voice/inbound` verifies the Twilio signature, `AccountSid`
and `CallSid`, then answers with stream TwiML. The T-014 loop guard runs
first when `OWNER_NUMBER` is set: a `From` matching the owner number (compared
on digits only, so `+`/spacing don't matter) skips screening entirely — the
answer is `telephony.dial_app_twiml(OWNER_APP_IDENTITY)` (default `owner-app`),
i.e. `<Dial><Client>owner-app</Client></Dial>`, never a stream and never a
PSTN `<Number>`. The guard logs `event = "loop_guard"` with the `call_sid`
only — caller numbers are never logged. `OWNER_NUMBER` unset disables the
guard.

## Failsafe fallback + watchdog stub (T-015)

- `POST /telephony/voice/fallback` — the Twilio `FallbackUrl` answer:
  `<Response><Dial timeout="20"><Client>owner-app</Client></Dial><Record transcribe="false" action="/telephony/voicemail"/></Response>`.
  Static, unsigned (no state, no PII) so it answers while the rest of the
  gateway is failing; rings the app VoIP leg first, then captures voicemail —
  never a PSTN `<Number>` (ADR-003). Configure `FallbackUrl` in Twilio to
  `{GATEWAY_PUBLIC_URL}/telephony/voice/fallback`.
- `POST /telephony/voicemail` — the `<Record action=…>` webhook: signature-
  verified like the inbound webhook, logs `event = "voicemail_recording"`
  (`call_sid`, `has_recording` — never the recording URL) and answers
  `<Response><Hangup/></Response>`.
- `src/watchdog.rs` — rolling speech→speech p95 (nearest-rank, window
  `DEFAULT_WINDOW = 100` samples) with `BUDGET_MS = 3000`; `Watchdog::record`
  returns the p95 and logs `event = "watchdog_p95"` with `metric =
  "speech_to_speech_p95_ms"`, `p95_ms`, `samples`, `budget_ms`,
  `over_budget`. Stub only — pass-through degradation lands in T-052.
- Dev drill: `scripts/drill-t015-fallback.sh` forces an inbound 500
  (`GATEWAY_PUBLIC_URL=http://…`), checks the fallback TwiML, the signed
  voicemail action and the log events end to end.

## Watchdog pass-through + failsafe (T-052)

- `src/watchdog.rs` — shared cloneable `Watchdog` handle (`Arc<Mutex<…>>`):
  rolling p95 window `watchdog_window` (default `DEFAULT_WINDOW = 100`), budget
  `watchdog_budget_ms` (default `BUDGET_MS = 3000`), sustain
  `watchdog_sustain_secs` (default `DEFAULT_SUSTAIN_SECS = 120`). Config via
  `GATEWAY_WATCHDOG_BUDGET_MS` / `GATEWAY_WATCHDOG_SUSTAIN_SECS` /
  `GATEWAY_WATCHDOG_WINDOW` overlay (see `config.rs`).
- State machine: p95 > budget starts `over_since`; any ≤-budget sample resets
  the timer; sustained over-budget for `sustain` flips `Normal →
  PassThrough` and records a `WatchdogEvent` (`PassThroughEntered`, logged
  WARN `watchdog_event`). While pass-through, p95 ≤ budget flips back
  `PassThrough → Normal` (`PassThroughRecovered`) — recovery hysteresis is the
  rolling window aging out slow samples. Bounded event log
  (`EVENT_LOG_CAPACITY = 256`).
- Degradation hooks for the session pipeline: `effective_policy(&ModePolicy)`
  forces message-only (`transfer = Never`, `take_message = true`,
  `schedule_callback = false`); `apply_prompt(&str)` appends
  `PASS_THROUGH_INSTRUCTION` (one short sentence, take name + message, end
  without transfer/callback). No live VAD→ASR→Brain→TTS loop exists yet
  (L-49), so wiring into a live call is deferred until the session loop lands.
- `GET /health` now returns `{"status","version","watchdog":{"state","p95_ms",
  "samples","budget_ms","window","sustain_ms","events":[…]}}`.
  Admin-api `GET /health` adds a `watchdog` field by polling
  `GATEWAY_HEALTH_URL` (null when unset/unreachable — fail-safe).
- Tests: `crates/gateway/tests/watchdog_pass_through.rs` (synthetic latency
  timeline: engages at 120 s sustained, recovers on healthy window, health
  state + events), `src/watchdog.rs` unit tests, webhook hard-failure tests,
  admin-api `fetch_watchdog` tests.
- Dev drill: `scripts/drill-t052-watchdog-fallback.sh` runs the synthetic
  timeline, boots the gateway, forces a hard failure, verifies fallback TwiML
  on inbound + `FallbackUrl` route, `/health` watchdog state and log events.

## Duration caps with graceful wrap (T-076)

- `Config::copy_for(mode)` resolves `CopyDeck { max_call_duration_secs,
  wrap_message, .. }`: normal 300 s, spam-tier 60 s via
  `spam_max_call_duration_secs`, overrideable through `Overlay`
  (`max_call_duration_secs`, `spam_max_call_duration_secs`, `wrap_message`);
  blank wrap copy falls back to the natural Hinglish default.
- Session loop integration: `policy::DurationGuard` carries the timer branch
  (`wait_until_due`) and drives the domain `Wrapping` transition
  (`DurationCapReached` / `WrapCompleted`). `crates/gateway/tests/
  duration_cap_fixture.rs` replays a deterministic long-call fixture under
  `tokio::time::pause`: wraps at exactly 300 s (normal, Conversing) and 60 s
  (spam tier, TakingMessage), pumps the wrap copy through `tts_pump` as
  fixture PCM frames (3 × 20 ms outbound frames), ends cleanly with
  `CallEnded`, and confirms the pre-wrap transcript turns are all preserved.
  Live session loop wiring remains deferred with L-49.

## Mid-call failover swap engine (T-023)

`src/swap.rs` — provider-agnostic session state machine for seamless provider
swaps (ADR-010):

- Canonical history: `Msg { speaker: Speaker::{Caller, Agent}, text }` in
  `History`; consecutive agent text merges into one assistant turn across
  swaps (`push_caller`, `push_agent`). `Engine::history` exposes it.
- Sentence boundary: `is_sentence_end` (terminal `.?!…।` + optional closing
  quote/bracket) and streaming `SentenceBuffer` — completed sentences are
  emitted as `Event::Sentence` and committed to history immediately; the
  unfinished tail stays buffered (punctuation heuristic, latency-budget
  §Pipelining rule 2).
- `Trigger::request` asks for a proactive swap (T-044 mode switch); the engine
  honors it only when the buffer is at a boundary and otherwise finishes the
  in-flight sentence on the old stream first.
- Stream error (`StreamDropped`, …) is urgent: the buffered partial sentence is
  discarded (never spoken/committed), `Event::Dropped` is emitted, and the
  engine swaps immediately.
- Every swap queues `Event::Filler` (next phrase from the `FillerBank`, T-031;
  legacy `Config::filler` maps to a one-phrase bank, default `ek second…`) to
  the TTS queue before new-provider text, then opens the replacement through
  `ProviderSource::open(Replay { history, instruction })`
  — history mapped Caller→User / Agent→Assistant after a leading System
  `DEFAULT_CONTINUE_INSTRUCTION` ("do not repeat … continue naturally").
- Swap budget: `Engine::with_max_swaps` (default 2); exhausted returns
  `swap::Error::Exhausted` so the session can fall back to message-taking.
- `Engine::respond` returns `Transcript { events, swaps, reply }` — the ordered
  TTS-queue/transcript fixture (`Sentence` / `Dropped` / `Filler` / `Swap`).
- Tests: unit tests for splitter shapes (quotes, Devanagari danda), boundary
  invariant, history merge, replay mapping, boundary-only proactive swap and
  clean-end flush; `tests/swap_chaos.rs`: mid-call drop → sentence, dropped,
  filler, swap, coherent continuation (replay contains history + instruction
  and never the discarded partial), two-drop budget with merged history, and
  budget exhaustion.

## Mid-call mode switch (T-044; ADR-016, ADR-010)

`src/midcall.rs` — mode switches reuse the T-023 swap engine as a proactive
`Trigger::request()` (honored only at a sentence boundary):

- Signals: `SwitchSignal::Classified(Classification)` is the T-043 classifier
  upgrade; the confidence gate decides (`gated_mode`) and low confidence /
  same-mode hints return `SwitchOutcome::Stay` (no swap, no duplicate event).
  `SwitchSignal::Explicit { mode, origin }` (`caller_request`, `owner_override`,
  `contact_label`) bypasses the gate but always carries `Unverified` intent so
  the Interview resume card stays locked (T-041).
- `SwitchController::{new, target_for, decide}` resolves a target `ModeTarget
  { mode, prompt, voice: VoiceParams, policy, intent }`: Interview renders via
  `render_interview_prompt` (locked or redacted resume card + policy answers),
  other modes via `render_state_prompt` (Anonymous guards re-applied). Voice
  params come from `ModeConfig::tts_params()`.
- `SwitchFlow::{new, handle, push_caller, history, respond}` wires the shared
  `CallSession`, swap `Engine`, `SwitchHandle` and a `ports::Brain` through
  `BrainSource` (system message = target prompt + `DEFAULT_CONTINUE_INSTRUCTION`
  when replaying history; Caller→User / Agent→Assistant replay, canonical
  history preserved across the switch). `SwitchHandle::{request, session,
  target, trigger}` lets out-of-band signals request a switch at the next
  boundary; requests outside a turn update the target without firing the
  trigger.
- Events: `decide` applies `Trigger::ModeClassified` (and gated
  `UrgencyDetected`) to the session, emitting `DomainEvent::ModeDetected`
  (+ optional `UrgencyAlarm`) — the T-047 owner push updates the notification
  in place (`event=mode_detected`, `update=true`, `mode=<canonical>`).
- Voice boundary: `voice_dispatches(events, initial, next)` maps swap events to
  per-sentence TTS dispatches; sentences and the filler before a requested
  `Swap` use the outgoing voice, dispatches after it use the incoming voice; a
  `Dropped` failover swap keeps the active voice. No sentence is split across
  voices.
- Tests: unit tests in `midcall.rs` (config validation/target mapping,
  classifier gate + explicit + illegal state, locked-resume explicit switch,
  voice dispatch boundary); `tests/mode_switch.rs`: scripted anonymous →
  interview switch (continuity in history + replay, event order, T-047
  notification stub receives `mode=interview` update), deterministic fixture
  audio check (constant-voice 20 ms frames, single transition at the swap
  boundary), low-confidence no-swap, mid-sentence explicit signal waits for
  the boundary with resume locked.
- Not yet wired into the gateway media session app (L-49 voice pipeline
  integration); `SwitchFlow` is the integration point.

## Silence handler + filler bank (T-031)

`src/silence.rs` — deterministic caller-silence detection and filler phrases:

- `silence::Detector` is frame-driven (`observe(frame, caller_speech)`):
  accumulates silence while the agent listens and emits
  `Event::Prompt(text)` once per silence episode at `silence_prompt_secs`
  (default 5 s; `0` disables). Caller speech resets and re-arms the next
  episode; `on_agent_speech()` resets pending silence without re-arming an
  already-emitted prompt (prompt playback cannot trigger a second prompt);
  `reset()` clears everything. `Detector::from_copy(&CopyDeck)` uses resolved
  mode copy.
- `silence::FillerBank` rotates non-empty filler phrases (`next_phrase()`);
  blank/empty config falls back to `DEFAULT_FILLERS`, so the bank is never
  empty. `swap::Engine::new` accepts a phrase, `String`, `Vec<String>` or a
  `FillerBank`, and queues the next bank phrase on every swap/gap.
- Default copy (config-driven; ADR-008 no fabricated claims, ADR-009 consent
  disclosure stays in the greeting): silence prompt
  `Hello, aap sun pa rahe hain? Aap aaram se boliye, main yahin hoon.`;
  filler bank `ek second…`, `ji, ek second…`, `haan ji, ek pal…`,
  `bas ek pal…`. Per-mode override via `[mode_copy.<mode>]` config overlay.
- Tests: unit tests for once-only prompt at threshold, speech re-arm, agent
  speech state, disabled threshold, mode copy, filler rotation/fallback,
  swap rotation; `tests/silence_fixture.rs` replays a deterministic 20 s
  silence fixture and prints the behavior log (`--nocapture`).

## Inbound caller tokenization (T-034)

`src/identity.rs` — callers are tokenized once at call start, before anything
else sees them (ADR-015):

- The signed webhook resolves `From` via `identity::resolve_caller`:
  `PiiVault::tokenize` → `CALLER-n`, label from `contact_labels`
  (`ContactLabels::label_for`, `PgLabels` in prod), masked form
  (`masked_number`: first 2 + x-fill + last 4 → `98xxxx3210`). The result is
  `CallerContext { alias, label: Option<Label>, masked }` — no raw-number
  field, safe `Debug` dump.
- The TwiML `<Stream>` custom parameters carry `alias`, `masked`, optional
  `label` (plus `tenant`, `session`); the WS `start` frame rebuilds
  `SessionContext::caller` with `SessionContext::bootstrap` (missing `alias`
  or `masked` rejects the stream). Raw digits never reach the media stream,
  session app or logs.
- Loop guard (ADR-003): the owner caller is tokenized too; the `loop_guard`
  log event carries the alias instead of the raw owner number. The dial
  response is unchanged.
- Fail-safe (ADR-010): missing `From`, invalid number, vault not configured,
  or tokenize/label lookup failures fall back to `CALLER-0` + locally masked
  digits + no label; errors are logged without raw digits.
- `main` wires `Vault` + `PgLabels` when `DATABASE_URL` + `MASTER_KEY` are
  set; otherwise runs with tokenization disabled (unknown-caller fallback).
- Tests: unit tests in `identity.rs` (masking, tokenize+label, idempotent
  alias, fallbacks, no-raw dump); webhook tests (alias/label/masked params,
  raw absent, owner loop-guard alias); media bootstrap tests; DB integration
  `tests/identity_db.rs` (Vault + `contact_labels` label resolution).

## Consent line + timestamped consent note (T-038)

- Greeting: `Config::greeting` (code default `DEFAULT_GREETING`, layered via
  `Overlay.greeting`, hot-reloaded by `config::Store`) is served by the inbound
  webhook as TwiML `<Say language="hi-IN">…</Say>` before
  `<Connect><Stream>` — the caller hears the AI-recording disclosure before
  the media stream (recording) starts. Text is XML-escaped by the TwiML
  builder. Owner loop-guard calls skip screening/recording and have no
  consent row.
- Consent note: `src/consent.rs` — `CONSENT_NOTE_PREFIX` +
  `record_note(pool, tenant, call_sid, alias)` inserts `calls` with
  `consent_note = "AI recording disclosed in greeting at <UTC RFC3339>"`
  (`ON CONFLICT (tenant_id, call_sid) DO NOTHING`, retries keep the first
  note). Migration `0003_consent_note` enforces `NOT NULL` + non-blank check.
- `InboundState` carries `config: Arc<config::Store>` and `pool: Option<PgPool>`.
  Accepted screened calls log `event = "consent"` (`call_sid`, `alias` — never
  the raw number). DB failure logs `event = "consent_record_failed"` and the
  call still answers (fail-safe). `tests/consent_db.rs` covers greeting,
  row/alias, timestamp format, retry idempotency and schema constraints.

## Call-flow Direct toggle branch (T-051)

- `InboundState` carries `flow: Arc<policy::ToggleStore>` (default `On` =
  AI-first). Each inbound webhook reads the current toggle after the loop
  guard, resolves `policy::RoutingBranch` and logs
  `event = "call_flow_branch"` with `direct=on|off` and
  `branch=ai_first|forwarded_on_missed_or_busy` before answering with the
  normal consent greeting. Hot flip is visible on the next request (< 1 s);
  test `direct_toggle_flip_switches_inbound_branch_under_one_second`.

## Sentence-level pipelining (T-030)

`src/pipelining.rs` — LLM token stream → sentence splitter → TTS queue:

- `SentenceSplitter` (shared with the T-023 swap engine via `swap::SentenceBuffer`)
  emits a sentence the moment terminal punctuation arrives (latency-budget
  §Pipelining rule 2). Hinglish-aware: `।`/`॥`, `.?!…`, grouped punctuation
  (`?!`, `...`), closing quotes/brackets; decimals (`10.30`, `₹499.50`), domains
  and dotted abbreviations (`a.m.`, `e.g.`, `U.S.`) / titles (`Dr.`, `Mr.`,
  `Mrs.`) / `Rs.`/`No.` before digits do not false-split. A length heuristic
  force-splits run-on clauses at the last natural boundary after
  `Config::sentence_max_chars` characters (default 180, `Overlay`-tunable).
- `start_turn(tokens, splitter, tts, params)` validates `VoiceParams`, then
  runs the LLM reader and one ordered TTS worker concurrently over a bounded
  sentence queue (4) and bounded audio queue (64). Each completed sentence is
  dispatched to `ports::Tts::stream` as soon as it is split; PCM chunks arrive
  on `RunningTurn::audio` while the LLM is still producing tokens. `finish()`
  returns `TurnSummary { sentences, llm_chunks, audio_chunks, samples }`.
- Errors are typed (`PipelineError::{Llm, Tts, AudioClosed, TaskFailed}`);
  LLM stream errors discard the buffered partial sentence and let already
  dispatched sentences finish synthesizing; dropping the audio receiver stops
  the worker with `AudioClosed` (barge-in path, T-029).
- Tests: splitter fixtures (T-025 Hinglish sentences, abbreviations,
  decimals, code-mixed punctuation, boundary invariant, length heuristic);
  synthetic token stream that blocks tokens 2+ until TTS dispatch #1 fires
  (prints `pipelining_dispatch_timeline`); TTS failure, LLM error and invalid
  params paths.

## Caller VAD, endpointing and barge-in (T-029)

- `src/vad.rs` — `Silero` runs the official Silero VAD v6.2.2 ONNX model via
  pure-Rust `tract-onnx` (the `ort` fallback was rejected because static
  onnxruntime + `libwebrtc` in the gateway binary fail to link with duplicate
  `google::protobuf` symbols). The model is embedded at compile time from
  `assets/silero_vad.onnx` (MIT, SHA-256 + provenance in `assets/README.md`);
  `Silero::from_configured(Config.vad_model_path, sr)` overrides it from disk.
  Frames are 32 ms: 16 kHz = 512 samples + 64 carried context, 8 kHz = 256 + 32;
  recurrent state is `[2, 1, 128]`. `push_samples` buffers partial frames,
  `process_frame` scores one frame and `reset` clears state/context/pending.
  The tract plan is built with `into_runnable()` (`into_optimized()` rejects
  the model's `If` branches).
- Config (`src/config.rs`, hot-reload overlay): `vad_threshold_milli` (default
  500), `vad_min_speech_ms` (default 64 = 2 frames), `vad_endpoint_silence_ms`
  (default 224 = 7 frames, frame-quantized endpoint latency 224 ms ≤ 250 ms
  budget), `vad_model_path` (optional override). `EndpointingConfig` clamps the
  threshold to 0..=1000 and durations to ≥1 ms, and quantizes to 32 ms frames;
  active speech uses a `threshold - 0.15` hysteresis end threshold.
- `EndpointDetector::push(prob)` emits `SpeechStart { onset_ms, detected_ms }`
  after `min_speech_frames` contiguous high frames and `SpeechEnd
  { detected_ms, endpoint_latency_ms }` after `endpoint_silence_frames` low
  frames; blips shorter than min speech are ignored.
- `BargeInMonitor` keeps VAD scoring while TTS plays (`set_tts_active(true)`
  closes the mic path); confirmed caller speech during TTS becomes
  `EndpointEvent::BargeIn { onset_ms, detected_ms, latency_ms }`, clears
  `tts_active`, opens `mic_open` and increments `barge_ins`.
- Pipelining barge-in path: `RunningTurn::barge_in()` signals a watch channel
  that cancels both the LLM reader and TTS worker with
  `PipelineError::BargedIn`; `RunningTurn::flush_audio() -> AudioFlush
  { chunks, samples }` drains queued PCM chunks without blocking, and
  `tts_pump::flush_outbound(&mut rx) -> FlushSummary { frames, samples }`
  drains queued `Outbound` messages while leaving the channel usable.
- Tests: deterministic unit coverage in `src/vad.rs`, `src/tts_pump.rs` and
  `src/pipelining.rs` (barge-in test logs `barge_in_flush_timing`); ignored
  live fixture suite `tests/live_vad.rs` replays the 20 local T-026 PCM clips
  and a constructed barge-in clip:
  `cargo test -p gateway --release --test live_vad -- --ignored --nocapture`
  (release profile because debug tract inference is too slow for the 150 ms
  wall-clock assertion; logical detection latency is 64 ms).

## Latency harness (T-032)

- `src/harness.rs` + `src/bin/latency-harness.rs` inject 16 kHz PCM fixture
  audio through the real Silero VAD/endpoint detector, `pipelining::start_turn`
  + `SentenceSplitter`, `tts_pump::flush_outbound` and `silence::Detector`.
  Provider stages use deterministic in-process doubles implementing
  `ports::Asr`, `ports::Brain` and `ports::Tts` with a configurable `Profile`
  (defaults: ASR final 185 ms = T-027 measured p50, LLM first token 400 ms
  baseline inside the 500 ms budget, TTS first byte 130 ms = T-028 measured
  p50; override with `--asr-ms`, `--llm-ms`, `--tts-ms`). No network or API
  keys are used.
- Suites: `full` (speech→speech stage timings), `barge-in` (Silero frames
  paced at 32 ms into `BargeInMonitor` + queue flush), `silence` (20 ms
  silence/re-arm frames + filler rotation) and `fixtures` (all three over
  fixture audio). When `.fixtures/benchmarks/t026/audio16k` is absent (CI),
  `fixtures` generates 20 deterministic voiced-speech-like PCM clips so the
  nightly job runs without local recordings; `--fixtures DIR` or `--synthetic`
  override the source.
- Report (`Outcome::render`) prints p50/p95 per stage with budget p50 and
  signed delta from `references/latency-budget.md`, p95 watchdog status,
  barge-in onset→flush timings and silence prompt timing:
  `cargo run --bin latency-harness -- --suite fixtures --report out.md`.
  Nightly workflow runs it and uploads `out.md` (never blocking; regressions
  open tickets per `ci/quality-gates.md` G-nightly).
- Tests: `src/harness.rs` unit coverage for percentiles, suite parsing,
  synthetic clip VAD endpoint, fast-profile all-suite run/report rows, budget
  FAIL delta rendering and explicit missing fixture dir error.

## Accept-driven VoIP transfer with fail-open (T-049)

- `src/transfer.rs` — `Coordinator` orchestrates the owner Accept tap:
  `ControlledSession::apply_action(Accept)` moves `Conversing → Transferring`
  (`TransferRequested`), the owner app identity is dialed through
  `ports::Telephony::dial_app_identity`, and the call joins conference/room
  `call-{call_sid}` (shared with the T-014 Twilio bridge helper and the
  ADR-023 LiveKit room name). `Coordinator::accept` waits up to
  `Config::transfer_leg_join_timeout_secs` (default 20 s, overridable via the
  config overlay `transfer_leg_join_timeout_secs`) for the session layer's
  owner-join signal.
- Happy path: join signal arrives → domain `TransferCompleted` ends the AI
  session and the owner notification updates in place to `Call connected`
  (`data.update=true`, `event=transfer_connected`). Fail-open: dial failure,
  join-signal close or timeout → domain `TransferFailed` moves the call to
  `TakingMessage`, the coordinator returns the configured announcement
  (`transfer_fail_open_message`, default `connect nahi ho pa raha`) for the
  agent to speak and logs `transfer_fail_open`; the notification updates to
  `Could not connect — taking a message` (`event=transfer_failed`). Transfers
  never dial a PSTN number (ADR-003).
- Notifications reuse the call's `call_sid` tag (`Connecting your call…` →
  `Call connected` / `Could not connect — taking a message`) and carry only
  alias/label/masked plus `direct=on|off` — no raw numbers. Notification
  failures are logged (`transfer_notify_failed`) and never break the bridge or
  fail-open path.
- `Config::transfer_config()` builds `transfer::Config` from the resolved
  gateway config (`transfer_leg_join_timeout_secs`,
  `transfer_fail_open_message`). The live session loop is still not wired
  (L-49), so `Coordinator::accept` is the session-pipeline hook exercised by
  `tests/transfer_fixture.rs` (happy bridge, leg-never-joins timeout chaos,
  dial-failure chaos, message taken after fail-open).

## Whisper briefing before bridge (T-050; ADR-018)

`gateway::whisper` generates the owner-only pre-bridge briefing from the live
session state snapshot (`mode`, `reason`, `urgency`, `last_exchanges`) on the
Summary task route (`ports::Brain`), scrubs PII before prompt/TTS, truncates to
`briefing_max_words` (default 24 ≈ 5 s; overlay key `briefing_max_words`) and
synthesizes 8 kHz μ-law audio through `ports::Tts`.

`transfer::Coordinator::with_whisper(pipeline)` plays that audio via
`Telephony::play_to_owner_leg(owner_leg, AudioRef::Mulaw8k(..))` after the
owner joins and before `TransferCompleted`; marks `briefing-start` /
`briefing-done` bracket the playback and the caller stream never receives it.
`Outcome::Bridged.briefing` returns the scrubbed facts/text/marks for owner
display (T-070). Summary/TTS/playback failures log and skip the briefing while
the call still bridges. Fixture:
`cargo test -p gateway --test whisper_briefing_fixture -- --nocapture`.
