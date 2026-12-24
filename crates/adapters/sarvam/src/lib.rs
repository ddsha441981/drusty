//! Sarvam ASR/TTS adapter — implements the Asr and Tts ports (Hinglish voice stack).
//!
//! With default features the crate is an empty skeleton. Enable `mock` for the
//! in-memory [`FakeTts`] test double; enable `client` for the environment
//! [`Config`] and streaming Bulbul v4 Flash [`TtsClient`] (T-028, ADR-026).

#[cfg(feature = "client")]
pub mod config;
#[cfg(feature = "mock")]
pub mod mock;
#[cfg(feature = "client")]
pub mod tts;

#[cfg(feature = "client")]
pub use config::{Config, Error as ConfigError};
#[cfg(feature = "mock")]
pub use mock::{FakeTts, RecordedRequest};
#[cfg(feature = "client")]
pub use tts::Client as TtsClient;
