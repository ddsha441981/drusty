//! Call gateway: TwiML webhook, Media Streams WebSocket and session orchestration.

pub mod config;
pub mod consent;
pub mod echo;
pub mod exotel_media;
pub mod fallback;
pub mod harness;
pub mod health;
pub mod identity;
pub mod media;
pub mod midcall;
pub mod mulaw;
pub mod pipelining;
pub mod room_bridge;
pub mod silence;
pub mod swap;
pub mod telemetry;
#[cfg(test)]
mod test_log;
pub mod transfer;
pub mod tts_pump;
pub mod usage_meter;
pub mod vad;
pub mod watchdog;
pub mod webhook;
pub mod whisper;
