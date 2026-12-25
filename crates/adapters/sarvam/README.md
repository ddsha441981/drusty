# sarvam

Sarvam ASR/TTS adapter (implements ports::Asr and ports::Tts).

Architecture spec: `references/architecture-spec.md` §1–§3.

## TTS (T-028, ADR-026)

Enable features explicitly (default features are an empty skeleton):

- `mock` — `FakeTts` in-memory recording test double (`ports::Tts`).
- `client` — env-backed `Config` (`SARVAM_API_KEY`), streaming Bulbul v4 Flash
  `TtsClient` over the verified WebSocket protocol (`config` → `text` → `flush`
  → `audio` chunks → `final`), 8 kHz linear16 default, persistent warm
  connection with hot `config` updates when `VoiceParams` change.

```bash
cargo test -p sarvam --features client
# live smoke/timing (needs SARVAM_API_KEY):
cargo test -p sarvam --features client --test live_tts -- --ignored --nocapture
```

## ASR (T-027, ADR-024)

- `mock` also exposes `FakeAsr` (recording ASR double for pipeline tests).
- `client` also exposes `AsrSettings` (`SARVAM_API_KEY`, winner defaults:
  `wss://api.sarvam.ai/speech-to-text-realtime/ws`, `saaras:v4`, `hi-IN`,
  `codemix`, `endpointing=vad`, `silence_duration_ms=500`, 16 kHz linear16)
  and `AsrClient` implementing `ports::Asr`. Partials/finals stream as they
  arrive; transport drops reconnect with exponential backoff and replay the
  bounded in-progress utterance buffer (no lost audio beyond that buffer).
  Input chunks must be 16 kHz mono PCM16 (`ports::asr::SAMPLE_RATE_HZ`);
  gateway 8 kHz telephony audio is resampled upstream.

```bash
cargo test -p sarvam --features client
# live fixture replay (needs SARVAM_API_KEY and local T-026 PCM fixtures):
cargo test -p sarvam --features client --test live_asr -- --ignored --nocapture
```
