//! Sarvam ASR/TTS adapter — implements the Asr and Tts ports (Hinglish voice stack).
//!
//! With default features the crate is an empty skeleton. Enable `mock` for the
//! in-memory [`FakeTts`]/[`FakeAsr`] test doubles; enable `client` for the
//! environment configs and streaming Sarvam clients: Bulbul v4 Flash TTS
//! [`TtsClient`] (T-028, ADR-026) and Saaras v4 ASR [`AsrClient`] (T-027,
//! ADR-024).

#[cfg(feature = "client")]
pub mod asr;
#[cfg(feature = "client")]
pub mod config;
#[cfg(feature = "mock")]
pub mod mock;
#[cfg(feature = "client")]
pub mod tts;

#[cfg(feature = "client")]
pub use asr::Client as AsrClient;
#[cfg(feature = "client")]
pub use config::{AsrSettings, Config, Error as ConfigError};
#[cfg(feature = "mock")]
pub use mock::{FakeAsr, FakeTts, RecordedRequest};
#[cfg(feature = "client")]
pub use tts::Client as TtsClient;
