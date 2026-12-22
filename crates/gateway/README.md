# gateway

Call gateway: TwiML webhook, Media Streams WebSocket and session orchestration.

## Config (T-005)

`src/config.rs` — typed, layered config with `tokio::watch` hot-reload.

- Resolution chain: `tenant override → owner prefs → mode defaults → code defaults`
  (v1 wires code defaults + mode defaults; the `Overlay` type serves all layers).
- `Store::reload(layers)` re-resolves and broadcasts a new snapshot; subscribers
  read via `subscribe()` / `next_change()`.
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
