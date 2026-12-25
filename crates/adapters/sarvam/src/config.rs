//! Environment-backed Sarvam TTS configuration (feature `client`, T-028).
//!
//! The API key enters only via `SARVAM_API_KEY` and is never printed; `Debug`
//! redacts it. The default model is the T-025 winner `bulbul:v4-flash`
//! (ADR-026) and the default output rate is the call-path 8 kHz PCM16 rate.

use std::fmt;
use std::time::Duration;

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

/// Default Sarvam realtime ASR WebSocket endpoint (ADR-024).
pub const DEFAULT_ASR_WS_URL: &str = "wss://api.sarvam.ai/speech-to-text-realtime/ws";
/// Winner ASR model selected by T-026 / ADR-024.
pub const DEFAULT_ASR_MODEL: &str = "saaras:v4";
/// Default ASR language code (Hinglish code-mix).
pub const DEFAULT_ASR_LANGUAGE_CODE: &str = "hi-IN";
/// Default ASR mode: code-mixed transcription (keeps English in Latin script).
pub const DEFAULT_ASR_MODE: &str = "codemix";
/// Default server-side VAD endpointing silence in milliseconds (ADR-024).
pub const DEFAULT_ASR_SILENCE_MS: u32 = 500;
/// Default first reconnect backoff delay.
pub const DEFAULT_ASR_RECONNECT_BASE: Duration = Duration::from_millis(100);
/// Default reconnect backoff ceiling.
pub const DEFAULT_ASR_RECONNECT_MAX: Duration = Duration::from_secs(2);
/// Default maximum consecutive reconnect attempts.
pub const DEFAULT_ASR_RECONNECT_ATTEMPTS: u32 = 5;
/// Default replay buffer horizon for the in-progress utterance.
pub const DEFAULT_ASR_MAX_REPLAY_MS: u32 = 30_000;
/// Default wait for a final transcript after the audio stream ends.
pub const DEFAULT_ASR_FINALIZE_TIMEOUT: Duration = Duration::from_secs(5);

/// Sarvam streaming ASR settings; the API key is a secret and redacted in `Debug`.
#[derive(Clone)]
pub struct AsrSettings {
    api_key: String,
    ws_endpoint: String,
    model: String,
    language_code: String,
    mode: String,
    silence_duration_ms: u32,
    reconnect_base_delay: Duration,
    reconnect_max_delay: Duration,
    reconnect_max_attempts: u32,
    max_replay_ms: u32,
    finalize_timeout: Duration,
}

impl fmt::Debug for AsrSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AsrSettings")
            .field("api_key", &"<redacted>")
            .field("ws_endpoint", &self.ws_endpoint)
            .field("model", &self.model)
            .field("language_code", &self.language_code)
            .field("mode", &self.mode)
            .field("silence_duration_ms", &self.silence_duration_ms)
            .field("reconnect_base_delay", &self.reconnect_base_delay)
            .field("reconnect_max_delay", &self.reconnect_max_delay)
            .field("reconnect_max_attempts", &self.reconnect_max_attempts)
            .field("max_replay_ms", &self.max_replay_ms)
            .field("finalize_timeout", &self.finalize_timeout)
            .finish()
    }
}

impl AsrSettings {
    /// Builds an ASR config with the verified winner defaults (`saaras:v4`,
    /// `hi-IN`, `codemix`, 500 ms endpointing, 16 kHz input).
    pub fn new(api_key: impl Into<String>) -> Result<Self, Error> {
        let api_key = api_key.into().trim().to_owned();
        if api_key.is_empty() {
            return Err(Error::InvalidValue("SARVAM_API_KEY"));
        }
        Ok(Self {
            api_key,
            ws_endpoint: DEFAULT_ASR_WS_URL.to_owned(),
            model: DEFAULT_ASR_MODEL.to_owned(),
            language_code: DEFAULT_ASR_LANGUAGE_CODE.to_owned(),
            mode: DEFAULT_ASR_MODE.to_owned(),
            silence_duration_ms: DEFAULT_ASR_SILENCE_MS,
            reconnect_base_delay: DEFAULT_ASR_RECONNECT_BASE,
            reconnect_max_delay: DEFAULT_ASR_RECONNECT_MAX,
            reconnect_max_attempts: DEFAULT_ASR_RECONNECT_ATTEMPTS,
            max_replay_ms: DEFAULT_ASR_MAX_REPLAY_MS,
            finalize_timeout: DEFAULT_ASR_FINALIZE_TIMEOUT,
        })
    }

    /// Reads `SARVAM_API_KEY` from the process environment.
    pub fn from_env() -> Result<Self, Error> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, Error> {
        let api_key = lookup("SARVAM_API_KEY").ok_or(Error::MissingEnv("SARVAM_API_KEY"))?;
        Self::new(api_key)
    }

    /// Overrides the WebSocket endpoint (tests / sandbox); must be `ws://` or
    /// `wss://`.
    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Result<Self, Error> {
        self.ws_endpoint = validate_endpoint(endpoint.into().trim())?;
        Ok(self)
    }

    /// Overrides the ASR model id.
    pub fn with_model(mut self, model: impl Into<String>) -> Result<Self, Error> {
        self.model = validate_non_empty(model.into().trim(), "model")?;
        Ok(self)
    }

    /// Overrides the language code (for example `hi-IN` or `en-IN`).
    pub fn with_language_code(mut self, language_code: impl Into<String>) -> Result<Self, Error> {
        self.language_code = validate_non_empty(language_code.into().trim(), "language_code")?;
        Ok(self)
    }

    /// Overrides the transcription mode (`codemix` for Hinglish).
    pub fn with_mode(mut self, mode: impl Into<String>) -> Result<Self, Error> {
        self.mode = validate_non_empty(mode.into().trim(), "mode")?;
        Ok(self)
    }

    /// Overrides the server-side endpointing silence duration; must be non-zero.
    pub fn with_silence_duration_ms(mut self, silence_duration_ms: u32) -> Result<Self, Error> {
        if silence_duration_ms == 0 {
            return Err(Error::InvalidValue("silence_duration_ms"));
        }
        self.silence_duration_ms = silence_duration_ms;
        Ok(self)
    }

    /// Overrides reconnect backoff (base delay, ceiling, max consecutive
    /// attempts). Base must be non-zero and not greater than the ceiling.
    pub fn with_reconnect_policy(
        mut self,
        base_delay: Duration,
        max_delay: Duration,
        max_attempts: u32,
    ) -> Result<Self, Error> {
        if base_delay.is_zero() || base_delay > max_delay {
            return Err(Error::InvalidValue("reconnect_delay"));
        }
        if max_attempts == 0 {
            return Err(Error::InvalidValue("reconnect_max_attempts"));
        }
        self.reconnect_base_delay = base_delay;
        self.reconnect_max_delay = max_delay;
        self.reconnect_max_attempts = max_attempts;
        Ok(self)
    }

    /// Overrides the bounded replay-buffer horizon for an in-progress
    /// utterance; must be non-zero milliseconds.
    pub fn with_max_replay_ms(mut self, max_replay_ms: u32) -> Result<Self, Error> {
        if max_replay_ms == 0 {
            return Err(Error::InvalidValue("max_replay_ms"));
        }
        self.max_replay_ms = max_replay_ms;
        Ok(self)
    }

    /// Overrides the wait for a final transcript after the audio input ends.
    pub fn with_finalize_timeout(mut self, timeout: Duration) -> Result<Self, Error> {
        if timeout.is_zero() {
            return Err(Error::InvalidValue("finalize_timeout"));
        }
        self.finalize_timeout = timeout;
        Ok(self)
    }

    /// Full realtime ASR WebSocket URL with verified query parameters.
    pub(crate) fn ws_url(&self) -> String {
        let separator = if self.ws_endpoint.contains('?') {
            '&'
        } else {
            '?'
        };
        format!(
            "{}{}language_code={}&model={}&stream_type=fast&endpointing=vad&encoding=linear16&sample_rate={}&silence_duration_ms={}&mode={}",
            self.ws_endpoint,
            separator,
            percent_encode(&self.language_code),
            percent_encode(&self.model),
            ports::asr::SAMPLE_RATE_HZ,
            self.silence_duration_ms,
            percent_encode(&self.mode),
        )
    }

    /// API key accessor; never logged.
    pub(crate) fn api_key(&self) -> &str {
        &self.api_key
    }

    /// Reconnect backoff for a 1-based attempt number, capped at the ceiling.
    pub(crate) fn backoff_delay(&self, attempt: u32) -> Duration {
        let mut delay = self.reconnect_base_delay;
        for _ in 1..attempt {
            if delay >= self.reconnect_max_delay {
                break;
            }
            delay = delay.saturating_mul(2).min(self.reconnect_max_delay);
        }
        delay.min(self.reconnect_max_delay)
    }

    pub(crate) fn reconnect_max_attempts(&self) -> u32 {
        self.reconnect_max_attempts
    }

    pub(crate) fn max_replay_bytes(&self) -> usize {
        let bytes_per_ms = usize::try_from(ports::asr::SAMPLE_RATE_HZ)
            .unwrap_or(16_000)
            .saturating_mul(2)
            / 1_000;
        usize::try_from(self.max_replay_ms)
            .unwrap_or(30_000)
            .saturating_mul(bytes_per_ms.max(1))
    }

    pub(crate) fn finalize_timeout(&self) -> Duration {
        self.finalize_timeout
    }
}

fn validate_non_empty(value: &str, name: &'static str) -> Result<String, Error> {
    if value.is_empty() {
        return Err(Error::InvalidValue(name));
    }
    Ok(value.to_owned())
}

fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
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

    #[test]
    fn asr_config_defaults_url_and_redacts_key() {
        let config = AsrSettings::from_lookup(|name| {
            (name == "SARVAM_API_KEY").then(|| "asr-secret".to_owned())
        });
        assert!(config.is_ok());
        if let Ok(config) = config {
            assert_eq!(config.api_key(), "asr-secret");
            let url = config.ws_url();
            assert!(url.starts_with("wss://api.sarvam.ai/speech-to-text-realtime/ws?"));
            assert!(url.contains("language_code=hi-IN"));
            assert!(url.contains("model=saaras%3Av4"));
            assert!(url.contains("stream_type=fast"));
            assert!(url.contains("endpointing=vad"));
            assert!(url.contains("encoding=linear16"));
            assert!(url.contains("sample_rate=16000"));
            assert!(url.contains("silence_duration_ms=500"));
            assert!(url.contains("mode=codemix"));
            let debug = format!("{config:?}");
            assert!(debug.contains("<redacted>"));
            assert!(!debug.contains("asr-secret"));
        }
        assert_eq!(
            AsrSettings::from_lookup(|_| None).err(),
            Some(Error::MissingEnv("SARVAM_API_KEY"))
        );
        assert_eq!(
            AsrSettings::from_lookup(|_| Some("  ".to_owned())).err(),
            Some(Error::InvalidValue("SARVAM_API_KEY"))
        );
    }

    #[test]
    fn asr_config_validates_builders_and_backoff() {
        let config = AsrSettings::new("key");
        assert!(config.is_ok());
        if let Ok(config) = config {
            assert!(config.clone().with_endpoint("http://x").is_err());
            assert!(config.clone().with_model("  ").is_err());
            assert!(config.clone().with_language_code("").is_err());
            assert!(config.clone().with_mode("").is_err());
            assert!(config.clone().with_silence_duration_ms(0).is_err());
            assert!(config
                .clone()
                .with_reconnect_policy(Duration::ZERO, Duration::from_millis(10), 3)
                .is_err());
            assert!(config
                .clone()
                .with_reconnect_policy(Duration::from_millis(20), Duration::from_millis(10), 3)
                .is_err());
            assert!(config
                .clone()
                .with_reconnect_policy(Duration::from_millis(10), Duration::from_millis(40), 0)
                .is_err());
            assert!(config.clone().with_max_replay_ms(0).is_err());
            assert!(config
                .clone()
                .with_finalize_timeout(Duration::ZERO)
                .is_err());

            let tuned = config
                .with_language_code("en-IN")
                .and_then(|config| config.with_mode("transcribe"))
                .and_then(|config| config.with_model("saaras:v4"))
                .and_then(|config| config.with_silence_duration_ms(250))
                .and_then(|config| {
                    config.with_reconnect_policy(
                        Duration::from_millis(10),
                        Duration::from_millis(40),
                        3,
                    )
                })
                .and_then(|config| config.with_max_replay_ms(1_000))
                .and_then(|config| config.with_finalize_timeout(Duration::from_millis(100)));
            assert!(tuned.is_ok());
            if let Ok(tuned) = tuned {
                assert_eq!(tuned.backoff_delay(1), Duration::from_millis(10));
                assert_eq!(tuned.backoff_delay(2), Duration::from_millis(20));
                assert_eq!(tuned.backoff_delay(3), Duration::from_millis(40));
                assert_eq!(tuned.backoff_delay(9), Duration::from_millis(40));
                assert_eq!(tuned.reconnect_max_attempts(), 3);
                assert_eq!(tuned.max_replay_bytes(), 32_000);
                assert_eq!(tuned.finalize_timeout(), Duration::from_millis(100));
                let url = tuned.ws_url();
                assert!(url.contains("language_code=en-IN"));
                assert!(url.contains("mode=transcribe"));
                assert!(url.contains("silence_duration_ms=250"));
            }
        }
    }
}
