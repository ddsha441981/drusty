//! LiveKit room adapter — implements the `ports::VoiceRoom` port (T-087, ADR-023).
//!
//! With default features the crate is an empty skeleton. Enable the `client`
//! feature for environment-backed configuration (`LIVEKIT_*`), short-lived
//! room-scoped token minting (HS256 JWT), PCM16 8 kHz <-> 48 kHz resampling and
//! the room bridge backed by the official LiveKit Rust SDK.
//!
//! Naming: the folder is `crates/adapters/livekit` and the package is
//! `livekit-adapter` so it does not collide with the crates.io SDK crate
//! `livekit` (imported here under the alias `livekit-sdk`).

#[cfg(feature = "client")]
pub mod config;
#[cfg(feature = "client")]
pub mod resample;
#[cfg(feature = "client")]
pub mod room;
#[cfg(feature = "client")]
pub mod token;

#[cfg(feature = "client")]
pub use config::Config;
#[cfg(feature = "client")]
pub use room::Client;
