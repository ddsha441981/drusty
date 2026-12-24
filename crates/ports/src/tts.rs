//! TTS port: provider-agnostic chunked speech synthesis (T-028, ADR-005/026).
//!
//! A caller hands one sentence to [`Tts::stream`] and consumes PCM16 mono
//! [`AudioChunk`]s as the provider emits them — never a buffered full
//! utterance. The first chunk budget is 400 ms (references/latency-budget.md).

use std::pin::Pin;

use async_trait::async_trait;
use futures_core::Stream;

/// Lowest accepted speech rate multiplier (matches `ModeConfig` bounds).
pub const MIN_RATE: f64 = 0.5;

/// Highest accepted speech rate multiplier (matches `ModeConfig` bounds).
pub const MAX_RATE: f64 = 2.0;

/// Canonical call-path sample rate (8 kHz mono PCM16).
pub const TELEPHONY_SAMPLE_RATE_HZ: u32 = 8_000;

/// Provider-neutral language choice for synthesis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    /// Hindi + English code-mixed (default Hinglish).
    Hinglish,
    /// Hindi-dominant.
    Hindi,
    /// English.
    English,
}

impl Language {
    /// Stable config/wire name (matches `ModeConfig.language_mix`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hinglish => "hinglish",
            Self::Hindi => "hindi",
            Self::English => "english",
        }
    }
}

/// Voice selection and pacing parameters for one synthesis request.
///
/// These come from `ModeConfig` (voice, rate, language mix) and take effect on
/// the very next [`Tts::stream`] call when they change.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceParams {
    /// Provider voice/persona identifier.
    pub voice: String,
    /// Language mix for the sentence.
    pub language: Language,
    /// Speech rate multiplier in `0.5..=2.0`.
    pub rate: f64,
}

impl VoiceParams {
    /// Builds parameters; call [`Self::validate`] (or let the adapter validate)
    /// before use.
    pub fn new(voice: impl Into<String>, language: Language, rate: f64) -> Self {
        Self {
            voice: voice.into(),
            language,
            rate,
        }
    }

    /// Rejects an empty voice or a non-finite/out-of-range rate.
    pub fn validate(&self) -> Result<()> {
        if self.voice.trim().is_empty() {
            return Err(Error::InvalidParams("voice must not be empty"));
        }
        if !self.rate.is_finite() || !(MIN_RATE..=MAX_RATE).contains(&self.rate) {
            return Err(Error::InvalidParams(
                "rate must be between 0.5 and 2.0 inclusive",
            ));
        }
        Ok(())
    }
}

/// One sentence synthesis request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Request<'a> {
    /// Sentence text — already PII-scrubbed by the caller.
    pub text: &'a str,
    /// Voice and pacing parameters for this sentence.
    pub params: &'a VoiceParams,
}

/// One streamed PCM16 mono audio chunk with its sample rate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioChunk {
    samples: Vec<i16>,
    sample_rate_hz: u32,
}

impl AudioChunk {
    /// Creates a chunk from signed 16-bit mono samples.
    pub fn new(samples: Vec<i16>, sample_rate_hz: u32) -> Self {
        Self {
            samples,
            sample_rate_hz,
        }
    }

    /// PCM16 mono samples in this chunk.
    pub fn samples(&self) -> &[i16] {
        &self.samples
    }

    /// Consumes the chunk and returns its samples.
    pub fn into_samples(self) -> Vec<i16> {
        self.samples
    }

    /// Sample rate of the samples in Hz.
    pub fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    /// True when the chunk carries no samples.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }
}

/// Stream of audio chunks; an item error is terminal for the stream.
pub type AudioStream = Pin<Box<dyn Stream<Item = std::result::Result<AudioChunk, Error>> + Send>>;

/// Errors a TTS provider can return; the router maps these to failover.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Request text or voice parameters are invalid.
    #[error("tts parameters invalid: {0}")]
    InvalidParams(&'static str),
    /// Provider throttled the request (HTTP 429).
    #[error("tts provider rate limited")]
    RateLimited,
    /// Provider rejected the credentials (HTTP 401/403).
    #[error("tts provider authentication failed")]
    AuthFailed,
    /// Provider quota or local budget exhausted (HTTP 402).
    #[error("tts provider budget exceeded")]
    BudgetExceeded,
    /// Provider returned a server-side or malformed response.
    #[error("tts provider server error")]
    ServerError,
    /// Provider did not respond within the timeout.
    #[error("tts provider timed out")]
    Timeout,
    /// The stream dropped or became invalid mid-response.
    #[error("tts provider stream dropped")]
    StreamDropped,
}

/// Result alias for TTS operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Provider-agnostic streaming speech synthesizer.
#[async_trait]
pub trait Tts: Send + Sync {
    /// Starts synthesis for one sentence; audio chunks arrive as generated.
    async fn stream(&self, req: &Request<'_>) -> Result<AudioStream>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockTts;

    #[async_trait]
    impl Tts for MockTts {
        async fn stream(&self, req: &Request<'_>) -> Result<AudioStream> {
            req.params.validate()?;
            let chunk = AudioChunk::new(vec![1, -1], TELEPHONY_SAMPLE_RATE_HZ);
            Ok(Box::pin(futures_util::stream::iter([Ok(chunk)])))
        }
    }

    #[test]
    fn language_names_match_mode_config() {
        assert_eq!(Language::Hinglish.as_str(), "hinglish");
        assert_eq!(Language::Hindi.as_str(), "hindi");
        assert_eq!(Language::English.as_str(), "english");
    }

    #[test]
    fn voice_params_validate_bounds() {
        let ok = VoiceParams::new("shubh_enhi_ads", Language::Hinglish, 1.0);
        assert!(ok.validate().is_ok());
        assert!(VoiceParams::new("", Language::Hinglish, 1.0)
            .validate()
            .is_err());
        assert!(VoiceParams::new("   ", Language::Hindi, 1.0)
            .validate()
            .is_err());
        assert!(VoiceParams::new("x", Language::English, 0.49)
            .validate()
            .is_err());
        assert!(VoiceParams::new("x", Language::English, 2.01)
            .validate()
            .is_err());
        assert!(VoiceParams::new("x", Language::English, f64::NAN)
            .validate()
            .is_err());
        assert!(VoiceParams::new("x", Language::English, f64::INFINITY)
            .validate()
            .is_err());
        assert!(VoiceParams::new("x", Language::English, MIN_RATE)
            .validate()
            .is_ok());
        assert!(VoiceParams::new("x", Language::English, MAX_RATE)
            .validate()
            .is_ok());
    }

    #[test]
    fn audio_chunk_exposes_samples_and_rate() {
        let chunk = AudioChunk::new(vec![0, 10, -10], TELEPHONY_SAMPLE_RATE_HZ);
        assert_eq!(chunk.samples(), &[0, 10, -10]);
        assert_eq!(chunk.sample_rate_hz(), 8_000);
        assert!(!chunk.is_empty());
        assert_eq!(chunk.clone().into_samples(), vec![0, 10, -10]);
        assert!(AudioChunk::new(Vec::new(), 8_000).is_empty());
    }

    #[test]
    fn error_variants_have_distinct_messages() {
        let messages = [
            Error::InvalidParams("bad").to_string(),
            Error::RateLimited.to_string(),
            Error::AuthFailed.to_string(),
            Error::BudgetExceeded.to_string(),
            Error::ServerError.to_string(),
            Error::Timeout.to_string(),
            Error::StreamDropped.to_string(),
        ];
        let mut unique = messages.to_vec();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), messages.len());
        assert!(Error::InvalidParams("x")
            .to_string()
            .starts_with("tts parameters"));
        assert!(messages[1..].iter().all(|m| m.starts_with("tts provider")));
    }

    #[test]
    fn mock_satisfies_dyn_tts() {
        fn assert_tts<T: Tts + 'static>() {}
        assert_tts::<MockTts>();
        let _boxed: Box<dyn Tts> = Box::new(MockTts);
    }
}
