//! Twilio telephony adapter — implements the Telephony port (ADR-003/ADR-004).
//!
//! With default features the crate is an empty skeleton. Enable the `client`
//! feature for the environment-backed configuration, `X-Twilio-Signature`
//! validation, typed TwiML builders and the `ports::Telephony` implementation.

#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "client")]
pub mod config;
#[cfg(feature = "client")]
pub mod signature;
#[cfg(feature = "client")]
pub mod twiml;

#[cfg(feature = "client")]
pub use client::Client;
#[cfg(feature = "client")]
pub use config::Config;
