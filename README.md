# drusty — AI Call Secretary

> **TL;DR (Hinglish):** drusty ek personal AI call secretary hai — incoming phone calls cloud pe ek AI voice agent answer karta hai, mode system se caller ko screen karta hai, message leta hai, aur owner ko notification + VoIP takeover se handoff karta hai. Sab kuch browser admin panel se control hota hai.

## Overview

drusty forwards incoming SIM calls to a cloud number where a Rust voice agent
answers with a streaming pipeline (VAD → ASR → LLM → TTS), screens the caller
using a configurable mode system, takes messages, and hands the call to the
owner through a notification + VoIP takeover flow (with a short whisper
briefing before the call bridges). The architecture is hexagonal
(ports & adapters) and multi-tenant-ready from day one.

## Status

Early development. Code lands ticket by ticket — the Cargo workspace, gate
configs, CI, Postgres baseline schema, gateway config and observability
baseline, and the Telephony port + Twilio adapter skeleton are in. See
[CHANGELOG.md](CHANGELOG.md) for history.

## Stack

| Layer | Technology |
|---|---|
| Voice server | Rust (stable, tokio + axum), hexagonal crates |
| Companion app | Kotlin (Android, coroutines) |
| Admin panel | TypeScript (strict) + Vite SPA |
| Database | PostgreSQL 16 via sqlx |

## Planned layout

```
crates/
  domain-core/   # call session state machine, mode/policy types — pure, no I/O
  ports/         # trait definitions: Telephony, Asr, Tts, Brain, Storage, Notify, PiiVault
  adapters/      # provider adapters: twilio, deepgram, sarvam, ollama, pg, fcm (exotel lands T-082)
  router/        # provider pool, strategies, circuit breaker, metering, degradation ladder
  pii-guard/     # vault (AES-GCM), alias tokens, scrubber
  policy/        # mode registry, call-flow control, decision engine
  brain/         # adversarial injection corpus + G9 prompt-guard gate (T-075)
  memory/        # transcripts, summaries, caller history (sqlx, tenant-scoped)
  gateway/       # axum: webhooks, media streams WS, session orchestration
  admin-api/     # REST + WS for panel
  tenant/        # multi-tenant scoping middleware (stub in v1)
panel/           # TypeScript SPA
app/             # Kotlin companion app
```

## Development

Prerequisites: Rust (stable), Docker, Node LTS, JDK 17 + Android SDK,
[`just`](https://github.com/casey/just), [`cog`](https://github.com/cocogitto/cocogitto),
[`pre-commit`](https://pre-commit.com). After cloning, enable the local hooks once:
`pre-commit install && pre-commit install --hook-type commit-msg` (fmt, gitleaks,
ticket-ID commit check, loop-guard).

```bash
just          # list recipes
just build    # cargo build --workspace
just check    # fmt check + clippy + tests + purity + deny + secrets + commit lint
just changelog  # regenerate CHANGELOG.md from conventional commits
```

Local quick start (see WORKFLOWS.md §2 for the full setup):

```bash
docker compose up -d db      # Postgres 16 on host port 5433
cp .env.example .env         # fill MASTER_KEY + TWILIO_ACCOUNT_SID/TWILIO_AUTH_TOKEN
set -a; . ./.env; set +a     # export env vars (gateway reads env, not .env)
sqlx migrate run             # applies migrations/0001_baseline
cargo run --bin gateway      # /health + POST /telephony/voice/inbound + WS /gateway/media/{call_sid}
```

Commits follow Conventional Commits and reference a ticket ID
(e.g. `feat(gateway): two-way echo over media streams [T-012]`). Run
`just changelog` to regenerate [CHANGELOG.md](CHANGELOG.md).

## Changelog

See [CHANGELOG.md](CHANGELOG.md).

## License

Proprietary — All Rights Reserved. This repository is private and the code is
not shareable. See [LICENSE](LICENSE).
