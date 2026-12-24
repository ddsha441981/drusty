//! In-memory TTS double for tests (feature `mock`, T-028): records requests,
//! streams deterministic chunks and can fail on demand.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use async_trait::async_trait;
use ports::tts::{
    AudioChunk, AudioStream, Error as TtsError, Request, Result as TtsResult, Tts, VoiceParams,
    TELEPHONY_SAMPLE_RATE_HZ,
};

/// One synthesis request captured by [`FakeTts`].
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedRequest {
    /// Sentence text passed to the mock.
    pub text: String,
    /// Voice/rate/language parameters passed to the mock.
    pub params: VoiceParams,
}

/// Recording TTS double: streams `chunks_per_request` tiny chunks per call.
pub struct FakeTts {
    chunks_per_request: usize,
    sample_rate_hz: u32,
    requests: Mutex<Vec<RecordedRequest>>,
    failing: AtomicBool,
}

impl Default for FakeTts {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeTts {
    /// Creates a mock emitting two 160-sample chunks per request at 8 kHz.
    pub fn new() -> Self {
        Self {
            chunks_per_request: 2,
            sample_rate_hz: TELEPHONY_SAMPLE_RATE_HZ,
            requests: Mutex::new(Vec::new()),
            failing: AtomicBool::new(false),
        }
    }

    /// Sets how many chunks each synthesis yields (minimum 1).
    pub fn with_chunks_per_request(mut self, chunks: usize) -> Self {
        self.chunks_per_request = chunks.max(1);
        self
    }

    /// Overrides the advertised sample rate.
    pub fn with_sample_rate_hz(mut self, sample_rate_hz: u32) -> Self {
        self.sample_rate_hz = sample_rate_hz;
        self
    }

    /// Makes subsequent `stream` calls fail with a server error while true.
    pub fn set_failing(&self, failing: bool) {
        self.failing.store(failing, Ordering::SeqCst);
    }

    /// Snapshot of every request accepted so far, in call order.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        match self.requests.lock() {
            Ok(list) => list.clone(),
            Err(_) => Vec::new(),
        }
    }
}

#[async_trait]
impl Tts for FakeTts {
    async fn stream(&self, req: &Request<'_>) -> TtsResult<AudioStream> {
        req.params.validate()?;
        let text = req.text.trim();
        if text.is_empty() {
            return Err(TtsError::InvalidParams("text must not be empty"));
        }
        if self.failing.load(Ordering::SeqCst) {
            return Err(TtsError::ServerError);
        }
        match self.requests.lock() {
            Ok(mut list) => list.push(RecordedRequest {
                text: text.to_owned(),
                params: req.params.clone(),
            }),
            Err(_) => return Err(TtsError::ServerError),
        }
        let sample_rate_hz = self.sample_rate_hz;
        let chunks: Vec<TtsResult<AudioChunk>> = (0..self.chunks_per_request)
            .map(|index| {
                let level = i16::try_from(index % 16).unwrap_or(0);
                Ok(AudioChunk::new(vec![level; 160], sample_rate_hz))
            })
            .collect();
        Ok(Box::pin(futures_util::stream::iter(chunks)))
    }
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;
    use ports::tts::{Language, VoiceParams};

    use super::*;

    #[tokio::test]
    async fn fake_records_requests_and_streams_chunks() {
        let fake = FakeTts::new().with_chunks_per_request(3);
        let params = VoiceParams::new("shubh_enhi_ads", Language::Hinglish, 1.0);
        let request = Request {
            text: "नमस्ते, कैसे हो?",
            params: &params,
        };
        let stream = fake.stream(&request).await;
        assert!(stream.is_ok());
        if let Ok(mut stream) = stream {
            let mut chunks = Vec::new();
            while let Some(item) = stream.next().await {
                if let Ok(chunk) = item {
                    chunks.push(chunk);
                }
            }
            assert_eq!(chunks.len(), 3);
            assert!(chunks.iter().all(|chunk| chunk.sample_rate_hz() == 8_000));
            assert!(chunks.iter().all(|chunk| chunk.samples().len() == 160));
        }
        let recorded = fake.requests();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].text, "नमस्ते, कैसे हो?");
        assert_eq!(recorded[0].params, params);
    }

    #[tokio::test]
    async fn fake_rejects_bad_params_and_fails_on_demand() {
        let fake = FakeTts::new();
        let bad_params = VoiceParams::new("", Language::Hinglish, 1.0);
        let bad = fake
            .stream(&Request {
                text: "hello",
                params: &bad_params,
            })
            .await;
        assert!(matches!(bad, Err(TtsError::InvalidParams(_))));

        let good_params = VoiceParams::new("shubh_enhi_ads", Language::Hindi, 0.9);
        let empty = fake
            .stream(&Request {
                text: "   ",
                params: &good_params,
            })
            .await;
        assert!(matches!(empty, Err(TtsError::InvalidParams(_))));

        fake.set_failing(true);
        let failed = fake
            .stream(&Request {
                text: "hello",
                params: &good_params,
            })
            .await;
        assert!(matches!(failed, Err(TtsError::ServerError)));
        assert!(fake.requests().is_empty());
    }
}
