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
