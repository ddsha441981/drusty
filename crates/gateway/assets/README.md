# Gateway assets

## `silero_vad.onnx`

Official Silero VAD v6.2.2 ONNX model, embedded into the gateway with
`include_bytes!` for caller-VAD inference (T-029).

- Source: <https://github.com/snakers4/silero-vad/blob/v6.2.2/src/silero_vad/data/silero_vad.onnx>
- License: MIT (`SILERO_VAD_LICENSE`, Copyright (c) 2020-present Silero Team)
- SHA-256: `1a153a22f4509e292a94e67d6f9b85e8deb25b4988682b7e174c65279d8788e3`
- Inputs: `input` f32 `[1, 576]` = 64-sample context + 512-sample frame at
  16 kHz (32 ms), `state` f32 `[2, 1, 128]`, `sr` i64 `[1]` (`16000` or
  `8000`; 8 kHz uses 32-sample context + 256-sample frame)
- Outputs: `output` f32 `[1, 1]` speech probability, `stateN` f32 `[2, 1, 128]`
- Runtime: pure-Rust `tract-onnx` (gateway `src/vad.rs`). `into_optimized()`
  rejects the model's `If` branches, so the gateway builds the runnable plan
  directly with `into_runnable()`.

The gateway may override the embedded file with `Config.vad_model_path`
(`Silero::from_path`).
