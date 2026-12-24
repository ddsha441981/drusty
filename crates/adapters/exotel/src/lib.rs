//! Exotel telephony adapter — implements the Telephony port (T-082, ADR-004/ADR-022).
//!
//! With default features the crate is an empty skeleton. Enable the `client`
//! feature for the environment-backed configuration, typed ExoML builders
//! (AgentStream `<StartStream>`, `<StartPlay>`), the REST client (Connect Voice
//! AI outbound stream call, ExoML leg actions) and the `ports::Telephony`
//! implementation.
//!
//! Capability boundary (see ADR-022): Exotel covers the Indian production
//! number, bidirectional AgentStream media and ExoML leg control. The app VoIP
//! takeover leg (`<Client>` identity dial / loop-guard TwiML) has no Exotel
//! equivalent and stays on the Twilio Voice SDK path (T-068).

#[cfg(feature = "client")]
pub mod agentstream;
#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "client")]
pub mod config;
#[cfg(feature = "client")]
pub mod exoml;

#[cfg(feature = "client")]
pub use client::Client;
#[cfg(feature = "client")]
pub use config::Config;
