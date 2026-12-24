//! Environment-backed Sarvam TTS configuration (feature `client`, T-028).
//!
//! The API key enters only via `SARVAM_API_KEY` and is never printed; `Debug`
//! redacts it. The default model is the T-025 winner `bulbul:v4-flash`
//! (ADR-026) and the default output rate is the call-path 8 kHz PCM16 rate.

use std::fmt;

/// Default Sarvam streaming TTS WebSocket endpoint.
pub const DEFAULT_WS_URL: &str = "wss://api.sarvam.ai/text-to-speech/ws";

/// Winner model selected by T-025 / ADR-026.
pub const DEFAULT_MODEL: &str = "bulbul:v4-flash";

/// Default output sample rate (8 kHz mono PCM16, canonical call path).
pub const DEFAULT_SAMPLE_RATE_HZ: u32 = 8_000;

/// Default expressiveness temperature (docs default 0.6).
pub const DEFAULT_TEMPERATURE: f64 = 0.6;

/// Streaming-API-safe sample rates (verified from Sarvam docs).
const SUPPORTED_SAMPLE_RATES: [u32; 4] = [8_000, 16_000, 22_050, 24_000];

/// Errors while loading or validating adapter configuration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// A required environment variable is missing.
    #[error("missing required environment variable {0}")]
    MissingEnv(&'static str),
    /// A configuration value was empty or invalid.
    #[error("invalid sarvam config: {0}")]
    InvalidValue(&'static str),
}

/// Sarvam TTS settings; the API key is a secret and redacted in `Debug`.
#[derive(Clone)]
pub struct Config {
    api_key: String,
    ws_endpoint: String,
    sample_rate_hz: u32,
    temperature: f64,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("api_key", &"<redacted>")
            .field("ws_endpoint", &self.ws_endpoint)
            .field("sample_rate_hz", &self.sample_rate_hz)
            .field("temperature", &self.temperature)
            .finish()
    }
}

impl Config {
    /// Builds a config with the verified default endpoint, winner model and
    /// 8 kHz output rate. The key must be non-empty.
    pub fn new(api_key: impl Into<String>) -> Result<Self, Error> {
        Self::build(api_key.into(), DEFAULT_WS_URL.to_owned())
    }

    /// Reads `SARVAM_API_KEY` from the process environment.
    pub fn from_env() -> Result<Self, Error> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, Error> {
        let api_key = lookup("SARVAM_API_KEY").ok_or(Error::MissingEnv("SARVAM_API_KEY"))?;
        Self::new(api_key)
    }

    fn build(api_key: String, ws_endpoint: String) -> Result<Self, Error> {
        let api_key = api_key.trim().to_owned();
        if api_key.is_empty() {
            return Err(Error::InvalidValue("SARVAM_API_KEY"));
        }
        let ws_endpoint = validate_endpoint(ws_endpoint.trim())?;
        Ok(Self {
            api_key,
            ws_endpoint,
            sample_rate_hz: DEFAULT_SAMPLE_RATE_HZ,
            temperature: DEFAULT_TEMPERATURE,
        })
    }

    /// Overrides the WebSocket endpoint (tests / sandbox); must be `ws://` or
    /// `wss://`.
    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Result<Self, Error> {
        self.ws_endpoint = validate_endpoint(endpoint.into().trim())?;
        Ok(self)
    }

    /// Overrides the linear16 output sample rate; must be a streaming-API rate
    /// (8000, 16000, 22050 or 24000 Hz).
    pub fn with_sample_rate_hz(mut self, sample_rate_hz: u32) -> Result<Self, Error> {
        if !SUPPORTED_SAMPLE_RATES.contains(&sample_rate_hz) {
            return Err(Error::InvalidValue("speech_sample_rate"));
        }
        self.sample_rate_hz = sample_rate_hz;
        Ok(self)
    }

    pub(crate) fn api_key(&self) -> &str {
        &self.api_key
    }

    pub(crate) fn ws_endpoint(&self) -> &str {
        &self.ws_endpoint
    }

    pub(crate) fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    pub(crate) fn temperature(&self) -> f64 {
        self.temperature
    }
}

fn validate_endpoint(endpoint: &str) -> Result<String, Error> {
    if endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
        Ok(endpoint.to_owned())
    } else {
        Err(Error::InvalidValue("ws_endpoint"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_lookup_requires_key_and_uses_winner_defaults() {
        assert_eq!(
            Config::from_lookup(|_| None).err(),
            Some(Error::MissingEnv("SARVAM_API_KEY"))
        );
        assert_eq!(
            Config::from_lookup(|_| Some("   ".to_owned())).err(),
            Some(Error::InvalidValue("SARVAM_API_KEY"))
        );
        let config =
            Config::from_lookup(|name| (name == "SARVAM_API_KEY").then(|| "key-123".to_owned()));
        assert!(config.is_ok());
        if let Ok(config) = config {
            assert_eq!(config.ws_endpoint(), DEFAULT_WS_URL);
            assert_eq!(config.sample_rate_hz(), DEFAULT_SAMPLE_RATE_HZ);
            assert_eq!(config.temperature(), DEFAULT_TEMPERATURE);
            assert_eq!(config.api_key(), "key-123");
        }
    }

    #[test]
    fn debug_redacts_api_key() {
        let config = Config::new("super-secret-key");
        assert!(config.is_ok());
        if let Ok(config) = config {
            let debug = format!("{config:?}");
            assert!(debug.contains("<redacted>"));
            assert!(!debug.contains("super-secret-key"));
        }
    }

    #[test]
    fn endpoint_and_sample_rate_are_validated() {
        let config = Config::new("key-123");
        assert!(config.is_ok());
        if let Ok(config) = config {
            assert!(config.clone().with_endpoint("http://localhost").is_err());
            assert!(config
                .clone()
                .with_endpoint("ws://127.0.0.1:9000/text-to-speech/ws")
                .is_ok());
            assert!(config.clone().with_sample_rate_hz(32_000).is_err());
            assert!(config.with_sample_rate_hz(22_050).is_ok());
        }
    }
}
