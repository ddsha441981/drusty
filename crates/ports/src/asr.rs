//! ASR port: provider-agnostic streaming speech recognition (T-027, ADR-024).
//!
//! Callers stream PCM16 mono audio chunks into [`Asr::stream`] and consume
//! [`Event`]s as partial and final transcripts arrive — never waiting for a
//! whole utterance to be transcribed before the first partial is usable. The
//! canonical input rate is 16 kHz mono PCM16 (ADR-024); callers resample the
//! 8 kHz telephony path upstream of the port.

use std::pin::Pin;

use async_trait::async_trait;
use futures_core::Stream;

/// Canonical ASR input sample rate in Hz (mono 16-bit signed PCM; ADR-024).
pub const SAMPLE_RATE_HZ: u32 = 16_000;

/// One chunk of PCM16 mono audio fed into [`Asr::stream`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioChunk {
    samples: Vec<i16>,
    sample_rate_hz: u32,
}

impl AudioChunk {
    /// Creates an audio chunk from signed 16-bit mono samples.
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

/// Stream of caller audio chunks; ends when the caller utterance input closes.
pub type AudioStream = Pin<Box<dyn Stream<Item = AudioChunk> + Send>>;

/// One transcript event emitted while audio is being recognized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Interim transcript; later partials or the final may revise it.
    Partial {
        /// Current best-effort text for the in-progress utterance.
        text: String,
    },
    /// Finalized transcript segment for one utterance.
    Final {
        /// Final text of the utterance.
        text: String,
    },
}

/// Stream of transcript events; an item error is terminal for the stream.
pub type TranscriptStream = Pin<Box<dyn Stream<Item = std::result::Result<Event, Error>> + Send>>;

/// Errors an ASR provider can return; the router maps these to failover.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Input chunks used a sample rate other than [`SAMPLE_RATE_HZ`].
    #[error("asr input sample rate is not supported")]
    UnsupportedSampleRate,
    /// Provider throttled the request (HTTP 429).
    #[error("asr provider rate limited")]
    RateLimited,
    /// Provider rejected the credentials (HTTP 401/403).
    #[error("asr provider authentication failed")]
    AuthFailed,
    /// Provider quota or local budget exhausted (HTTP 402).
    #[error("asr provider budget exceeded")]
    BudgetExceeded,
    /// Provider returned a server-side or malformed response.
    #[error("asr provider server error")]
    ServerError,
    /// Provider did not respond within the timeout.
    #[error("asr provider timed out")]
    Timeout,
    /// The stream dropped or became invalid mid-session and could not reconnect.
    #[error("asr provider stream dropped")]
    StreamDropped,
}

/// Result alias for ASR operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Provider-agnostic streaming speech recognizer.
#[async_trait]
pub trait Asr: Send + Sync {
    /// Starts a streaming transcription session over `audio`.
    ///
    /// The returned stream yields [`Event::Partial`] and [`Event::Final`]
    /// items as they arrive; dropping it stops the session. Input chunks must
    /// use [`SAMPLE_RATE_HZ`], otherwise the stream yields
    /// [`Error::UnsupportedSampleRate`].
    async fn stream(&self, audio: AudioStream) -> Result<TranscriptStream>;
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;

    use super::*;

    struct MockAsr;

    #[async_trait]
    impl Asr for MockAsr {
        async fn stream(&self, mut audio: AudioStream) -> Result<TranscriptStream> {
            let mut samples = 0usize;
            while let Some(chunk) = audio.next().await {
                if chunk.sample_rate_hz() != SAMPLE_RATE_HZ {
                    return Err(Error::UnsupportedSampleRate);
                }
                samples += chunk.samples().len();
            }
            let text = format!("samples={samples}");
            let events = vec![
                Ok(Event::Partial {
                    text: "samples".to_owned(),
                }),
                Ok(Event::Final { text }),
            ];
            Ok(Box::pin(futures_util::stream::iter(events)))
        }
    }

    /// Polls a future that is expected to be immediately ready (the mock never yields).
    fn poll_now<F: std::future::Future>(fut: F) -> Option<F::Output> {
        let mut fut = std::pin::pin!(fut);
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        match fut.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(value) => Some(value),
            std::task::Poll::Pending => None,
        }
    }

    #[test]
    fn mock_collects_audio_and_emits_partial_final() {
        let input: AudioStream = Box::pin(futures_util::stream::iter(vec![
            AudioChunk::new(vec![1, 2], SAMPLE_RATE_HZ),
            AudioChunk::new(vec![3], SAMPLE_RATE_HZ),
        ]));
        let result = poll_now(MockAsr.stream(input));
        assert!(matches!(result, Some(Ok(_))));
        if let Some(Ok(mut stream)) = result {
            let mut events = Vec::new();
            loop {
                match poll_now(stream.next()) {
                    None => break,
                    Some(None) => break,
                    Some(Some(Ok(event))) => events.push(event),
                    Some(Some(Err(_))) => break,
                }
            }
            assert_eq!(
                events,
                vec![
                    Event::Partial {
                        text: "samples".to_owned()
                    },
                    Event::Final {
                        text: "samples=3".to_owned()
                    }
                ]
            );
        }
    }

    #[test]
    fn mock_rejects_unsupported_sample_rate() {
        let input: AudioStream = Box::pin(futures_util::stream::iter(vec![AudioChunk::new(
            vec![1, 2],
            8_000,
        )]));
        let result = poll_now(MockAsr.stream(input));
        assert!(matches!(result, Some(Err(Error::UnsupportedSampleRate))));
    }

    #[test]
    fn audio_chunk_accessors_and_errors_are_distinct() {
        let chunk = AudioChunk::new(vec![0, 10], SAMPLE_RATE_HZ);
        assert_eq!(chunk.samples(), &[0, 10]);
        assert_eq!(chunk.sample_rate_hz(), 16_000);
        assert!(!chunk.is_empty());
        assert_eq!(chunk.clone().into_samples(), vec![0, 10]);
        assert!(AudioChunk::new(Vec::new(), SAMPLE_RATE_HZ).is_empty());

        let messages = [
            Error::UnsupportedSampleRate.to_string(),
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
        assert!(messages[1..].iter().all(|m| m.starts_with("asr provider")));
        assert_eq!(
            Error::UnsupportedSampleRate.to_string(),
            "asr input sample rate is not supported"
        );
    }

    #[test]
    fn mock_satisfies_dyn_asr() {
        fn assert_asr<T: Asr + 'static>() {}
        assert_asr::<MockAsr>();
        let _boxed: Box<dyn Asr> = Box::new(MockAsr);
    }
}
