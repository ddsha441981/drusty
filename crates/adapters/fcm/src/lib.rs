//! Firebase Cloud Messaging notification adapter — implements the Notify port (T-047).
//!
//! With default features the crate is an empty skeleton. Enable `mock` for the
//! in-memory [`FakeFcm`] test double; enable `client` for the HTTP v1
//! [`Client`] and payload renderer.

#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "client")]
pub mod config;
#[cfg(feature = "mock")]
pub mod mock;
#[cfg(feature = "client")]
pub mod payload;

#[cfg(feature = "client")]
pub use client::Client;
#[cfg(feature = "client")]
pub use config::Config;
#[cfg(feature = "mock")]
pub use mock::FakeFcm;
#[cfg(feature = "client")]
pub use payload::render_message;
