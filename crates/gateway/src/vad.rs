//! Silero VAD, aggressive endpointing and barge-in detection (T-029).
//!
//! [`Silero`] runs the official Silero VAD v6 ONNX model through pure-Rust
//! `tract` on mono PCM16 caller audio: 32 ms frames (512 samples + 64 samples
//! of carried context at 16 kHz; 256 + 32 at 8 kHz). The model artifact is
//! embedded at compile time (`crates/gateway/assets/silero_vad.onnx`, MIT,
//! provenance in `assets/README.md`) and can be overridden with
//! [`Silero::from_path`].
//!
//! [`EndpointDetector`] converts per-frame speech probabilities into speech
//! start/end events with aggressive endpointing (default 224 ms of trailing
//! silence = seven 32 ms frames, inside the 250 ms latency-budget row).
//! [`BargeInMonitor`] stays active while TTS is playing and emits
//! [`EndpointEvent::BargeIn`] as soon as caller speech is confirmed, so the
//! session loop can cancel synthesis, flush the TTS queue and open the caller
//! path.

use std::io::Cursor;
use std::path::Path;

use tract_onnx::prelude::*;

use crate::config::{
    DEFAULT_VAD_ENDPOINT_SILENCE_MS, DEFAULT_VAD_MIN_SPEECH_MS, DEFAULT_VAD_THRESHOLD_MILLI,
};

/// Canonical VAD input sample rate: 16 kHz mono PCM16 (matches the ASR port).
pub const SAMPLE_RATE_HZ: u32 = 16_000;
/// Samples per Silero frame at 16 kHz (32 ms).
pub const FRAME_SAMPLES_16K: usize = 512;
/// Samples per Silero frame at 8 kHz (32 ms).
pub const FRAME_SAMPLES_8K: usize = 256;
/// Duration of one Silero frame in milliseconds (32 ms at 8 and 16 kHz).
pub const FRAME_MS: u64 = 32;
/// Maximum threshold value in thousandths.
const MAX_THRESHOLD_MILLI: u16 = 1000;
/// Probability band below the speech threshold still counted as speech once
/// an utterance is active (hysteresis to avoid splitting on brief dips).
const HYSTERESIS: f32 = 0.15;
/// Silero recurrent state length (`[2, 1, 128]`).
const STATE_LEN: usize = 2 * 128;

/// Embedded official Silero VAD v6.2.2 ONNX model (MIT; see
/// `assets/SILERO_VAD_LICENSE`).
const EMBEDDED_MODEL: &[u8] = include_bytes!("../assets/silero_vad.onnx");

/// Errors from Silero VAD model loading and inference.
#[derive(Debug, thiserror::Error)]
pub enum SileroError {
    /// The requested sample rate is not supported (only 8 kHz and 16 kHz).
    #[error("silero vad does not support {0} Hz")]
    UnsupportedSampleRate(u32),
    /// The ONNX model bytes could not be loaded into a tract plan.
    #[error("silero vad model load failed: {0}")]
    ModelLoad(TractError),
    /// The ONNX model file could not be read from disk.
    #[error("silero vad model file read failed: {0}")]
    ModelIo(#[from] std::io::Error),
    /// A tract inference call failed.
    #[error("silero vad inference failed: {0}")]
    Inference(TractError),
    /// A frame did not have exactly [`Silero::frame_samples`] samples.
    #[error("silero vad frame has {got} samples, expected {expected}")]
    InvalidFrame {
        /// Expected frame length.
        expected: usize,
        /// Actual frame length.
        got: usize,
    },
}

/// Streaming Silero VAD scorer over mono PCM16 audio.
pub struct Silero {
    plan: Arc<InferenceSimplePlan>,
    sample_rate_hz: u32,
    frame_samples: usize,
    context_samples: usize,
    state: Vec<f32>,
    context: Vec<f32>,
    pending: Vec<i16>,
}

impl std::fmt::Debug for Silero {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Silero")
            .field("sample_rate_hz", &self.sample_rate_hz)
            .field("frame_samples", &self.frame_samples)
            .field("pending_samples", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl Silero {
    /// Loads the embedded Silero VAD model for `sample_rate_hz` (8 kHz or
    /// 16 kHz).
    pub fn from_embedded(sample_rate_hz: u32) -> Result<Self, SileroError> {
        Self::from_bytes(EMBEDDED_MODEL, sample_rate_hz)
    }

    /// Loads a Silero VAD ONNX model from `path` (overrides the embedded
    /// asset via `Config.vad_model_path`).
    pub fn from_path(path: &Path, sample_rate_hz: u32) -> Result<Self, SileroError> {
        let bytes = std::fs::read(path)?;
        Self::from_bytes(&bytes, sample_rate_hz)
    }

    /// Loads the configured model path when set, otherwise the embedded asset.
    pub fn from_configured(
        model_path: Option<&str>,
        sample_rate_hz: u32,
    ) -> Result<Self, SileroError> {
        match model_path {
            Some(path) => Self::from_path(Path::new(path), sample_rate_hz),
            None => Self::from_embedded(sample_rate_hz),
        }
    }

    fn from_bytes(bytes: &[u8], sample_rate_hz: u32) -> Result<Self, SileroError> {
        let (frame_samples, context_samples) = match sample_rate_hz {
            16_000 => (FRAME_SAMPLES_16K, 64usize),
            8_000 => (FRAME_SAMPLES_8K, 32usize),
            other => return Err(SileroError::UnsupportedSampleRate(other)),
        };
        let model = tract_onnx::onnx()
            .model_for_read(&mut Cursor::new(bytes))
            .map_err(SileroError::ModelLoad)?;
        // `into_optimized` rejects the model's If branches; the unoptimized
        // runnable plan is exact and fast enough (32 ms frames).
        let model = model
            .with_input_fact(0, f32::fact([1, context_samples + frame_samples]).into())
            .map_err(SileroError::ModelLoad)?
            .with_input_fact(1, f32::fact([2, 1, 128]).into())
            .map_err(SileroError::ModelLoad)?
            .with_input_fact(2, i64::fact([1]).into())
            .map_err(SileroError::ModelLoad)?;
        let plan = model.into_runnable().map_err(SileroError::ModelLoad)?;
        Ok(Self {
            plan,
            sample_rate_hz,
            frame_samples,
            context_samples,
            state: vec![0.0; STATE_LEN],
            context: vec![0.0; context_samples],
            pending: Vec::with_capacity(frame_samples),
        })
    }

    /// Sample rate this scorer was built for (8 kHz or 16 kHz).
    pub fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    /// Number of samples per inference frame (32 ms).
    pub fn frame_samples(&self) -> usize {
        self.frame_samples
    }

    /// Number of buffered samples waiting for a complete frame.
    pub fn pending_samples(&self) -> usize {
        self.pending.len()
    }

    /// Clears recurrent state, carried context and buffered samples.
    pub fn reset(&mut self) {
        self.state.fill(0.0);
        self.context.fill(0.0);
        self.pending.clear();
    }

    /// Buffers `samples` and scores every complete 32 ms frame, returning one
    /// speech probability per frame. Remainder samples stay buffered for the
    /// next call.
    pub fn push_samples(&mut self, samples: &[i16]) -> Result<Vec<f32>, SileroError> {
        self.pending.extend_from_slice(samples);
        let mut probabilities = Vec::new();
        while self.pending.len() >= self.frame_samples {
            let frame: Vec<i16> = self.pending.drain(..self.frame_samples).collect();
            probabilities.push(self.process_frame(&frame)?);
        }
        Ok(probabilities)
    }

    /// Scores exactly one 32 ms frame and advances the recurrent state.
    pub fn process_frame(&mut self, frame: &[i16]) -> Result<f32, SileroError> {
        if frame.len() != self.frame_samples {
            return Err(SileroError::InvalidFrame {
                expected: self.frame_samples,
                got: frame.len(),
            });
        }
        let normalized: Vec<f32> = frame
            .iter()
            .map(|&sample| f32::from(sample) / f32::from(i16::MAX))
            .collect();
        let mut input = Vec::with_capacity(self.context_samples + normalized.len());
        input.extend_from_slice(&self.context);
        input.extend_from_slice(&normalized);
        let length = input.len();
        let frame_tensor =
            Tensor::from_shape(&[1, length], &input).map_err(SileroError::Inference)?;
        let state_tensor =
            Tensor::from_shape(&[2, 1, 128], &self.state).map_err(SileroError::Inference)?;
        let sample_rate = tensor1(&[i64::from(self.sample_rate_hz)]);
        let outputs = self
            .plan
            .run(tvec!(
                frame_tensor.into(),
                state_tensor.into(),
                sample_rate.into()
            ))
            .map_err(SileroError::Inference)?;

        if let Some(state_output) = outputs.get(1) {
            if let Ok(state_data) = state_output.to_plain_array_view::<f32>() {
                for (dst, src) in self.state.iter_mut().zip(state_data.iter()) {
                    *dst = *src;
                }
            }
        }
        if normalized.len() >= self.context_samples {
            let tail = &normalized[normalized.len() - self.context_samples..];
            self.context.copy_from_slice(tail);
        }
        let probability = outputs
            .first()
            .and_then(|output| output.to_plain_array_view::<f32>().ok())
            .and_then(|data| data.iter().copied().next())
            .unwrap_or(0.0);
        Ok(probability)
    }
}

/// Endpointing thresholds; every value comes from gateway config (T-029).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndpointingConfig {
    threshold_milli: u16,
    min_speech_ms: u64,
    endpoint_silence_ms: u64,
}

impl Default for EndpointingConfig {
    fn default() -> Self {
        Self::new(
            DEFAULT_VAD_THRESHOLD_MILLI,
            DEFAULT_VAD_MIN_SPEECH_MS,
            DEFAULT_VAD_ENDPOINT_SILENCE_MS,
        )
    }
}

impl EndpointingConfig {
    /// Builds an endpointing config; the threshold is clamped to 0..=1000
    /// thousandths and durations below one frame become one frame.
    pub fn new(threshold_milli: u16, min_speech_ms: u64, endpoint_silence_ms: u64) -> Self {
        Self {
            threshold_milli: threshold_milli.min(MAX_THRESHOLD_MILLI),
            min_speech_ms: min_speech_ms.max(1),
            endpoint_silence_ms: endpoint_silence_ms.max(1),
        }
    }

    /// Builds endpointing config from a gateway [`crate::config::Config`].
    pub fn from_config(config: &crate::config::Config) -> Self {
        Self::new(
            config.vad_threshold_milli,
            config.vad_min_speech_ms,
            config.vad_endpoint_silence_ms,
        )
    }

    /// Speech probability threshold in thousandths.
    pub fn threshold_milli(&self) -> u16 {
        self.threshold_milli
    }

    /// Configured minimum speech duration in milliseconds.
    pub fn min_speech_ms(&self) -> u64 {
        self.min_speech_ms
    }

    /// Configured trailing silence duration in milliseconds.
    pub fn endpoint_silence_ms(&self) -> u64 {
        self.endpoint_silence_ms
    }

    /// Speech start threshold as a probability.
    pub fn speech_threshold(&self) -> f32 {
        f32::from(self.threshold_milli) / 1000.0
    }

    /// Hysteresis threshold that keeps an active utterance going.
    pub fn speech_end_threshold(&self) -> f32 {
        (self.speech_threshold() - HYSTERESIS).max(0.0)
    }

    /// Frames of contiguous speech required to confirm speech start.
    pub fn min_speech_frames(&self) -> u32 {
        ceil_frames(self.min_speech_ms)
    }

    /// Silent frames required to emit end-of-speech.
    pub fn endpoint_silence_frames(&self) -> u32 {
        ceil_frames(self.endpoint_silence_ms)
    }

    /// Actual frame-quantized endpointing latency in milliseconds.
    pub fn endpoint_latency_ms(&self) -> u64 {
        u64::from(self.endpoint_silence_frames()).saturating_mul(FRAME_MS)
    }
}

fn ceil_frames(duration_ms: u64) -> u32 {
    let frames = duration_ms.saturating_add(FRAME_MS - 1) / FRAME_MS;
    u32::try_from(frames.max(1)).unwrap_or(u32::MAX)
}

/// Endpointing / barge-in event emitted per Silero frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointEvent {
    /// Caller speech confirmed outside TTS playback.
    SpeechStart {
        /// Start of the first high-probability frame in stream time (ms).
        onset_ms: u64,
        /// End of the confirming frame in stream time (ms).
        detected_ms: u64,
    },
    /// End of caller speech after the configured trailing silence.
    SpeechEnd {
        /// End of the frame that confirmed endpoint in stream time (ms).
        detected_ms: u64,
        /// Trailing silent audio duration before detection (ms).
        endpoint_latency_ms: u64,
    },
    /// Caller speech confirmed while TTS was playing: flush the TTS queue
    /// and open the caller path now.
    BargeIn {
        /// Start of the first high-probability frame in stream time (ms).
        onset_ms: u64,
        /// End of the confirming frame in stream time (ms).
        detected_ms: u64,
        /// Audio-time latency from speech onset to confirmation (ms).
        latency_ms: u64,
    },
}

/// Pure endpointing state machine over per-frame Silero probabilities.
#[derive(Debug, Clone)]
pub struct EndpointDetector {
    config: EndpointingConfig,
    frames_processed: u64,
    speaking: bool,
    speech_run: u32,
    speech_run_start: u64,
    silence_run: u32,
}

impl EndpointDetector {
    /// Creates a detector at stream time 0 with no speech active.
    pub fn new(config: EndpointingConfig) -> Self {
        Self {
            config,
            frames_processed: 0,
            speaking: false,
            speech_run: 0,
            speech_run_start: 0,
            silence_run: 0,
        }
    }

    /// Active endpointing configuration.
    pub fn config(&self) -> EndpointingConfig {
        self.config
    }

    /// True between a confirmed [`EndpointEvent::SpeechStart`] and its
    /// [`EndpointEvent::SpeechEnd`].
    pub fn is_speaking(&self) -> bool {
        self.speaking
    }

    /// Number of frames scored so far.
    pub fn frames_processed(&self) -> u64 {
        self.frames_processed
    }

    /// Clears speech state and resets stream time to 0.
    pub fn reset(&mut self) {
        self.frames_processed = 0;
        self.speaking = false;
        self.speech_run = 0;
        self.speech_run_start = 0;
        self.silence_run = 0;
    }

    /// Scores one frame's speech probability and returns an event when the
    /// speech state changes.
    pub fn push(&mut self, probability: f32) -> Option<EndpointEvent> {
        let frame_index = self.frames_processed;
        let frame_end_ms = frame_index.saturating_add(1).saturating_mul(FRAME_MS);
        self.frames_processed += 1;
        if self.speaking {
            if probability >= self.config.speech_end_threshold() {
                self.silence_run = 0;
                return None;
            }
            self.silence_run += 1;
            if self.silence_run >= self.config.endpoint_silence_frames() {
                let latency = u64::from(self.silence_run).saturating_mul(FRAME_MS);
                self.speaking = false;
                self.silence_run = 0;
                self.speech_run = 0;
                return Some(EndpointEvent::SpeechEnd {
                    detected_ms: frame_end_ms,
                    endpoint_latency_ms: latency,
                });
            }
            return None;
        }
        if probability >= self.config.speech_threshold() {
            if self.speech_run == 0 {
                self.speech_run_start = frame_index;
            }
            self.speech_run += 1;
            if self.speech_run >= self.config.min_speech_frames() {
                self.speaking = true;
                self.speech_run = 0;
                self.silence_run = 0;
                return Some(EndpointEvent::SpeechStart {
                    onset_ms: self.speech_run_start.saturating_mul(FRAME_MS),
                    detected_ms: frame_end_ms,
                });
            }
            return None;
        }
        self.speech_run = 0;
        None
    }
}

/// VAD watch that stays active during TTS playback (T-029 barge-in).
#[derive(Debug, Clone)]
pub struct BargeInMonitor {
    detector: EndpointDetector,
    tts_active: bool,
    mic_open: bool,
    barge_ins: u64,
}

impl BargeInMonitor {
    /// Creates a monitor outside TTS playback with the caller path open.
    pub fn new(config: EndpointingConfig) -> Self {
        Self {
            detector: EndpointDetector::new(config),
            tts_active: false,
            mic_open: true,
            barge_ins: 0,
        }
    }

    /// Marks TTS playback active/inactive. The VAD keeps scoring in both
    /// states; while active, confirmed caller speech becomes a barge-in.
    pub fn set_tts_active(&mut self, active: bool) {
        self.tts_active = active;
        self.mic_open = !active;
    }

    /// True while TTS audio is playing and barge-in is armed.
    pub fn tts_active(&self) -> bool {
        self.tts_active
    }

    /// True when caller audio should flow to ASR (open mic path).
    pub fn mic_open(&self) -> bool {
        self.mic_open
    }

    /// Number of barge-ins triggered since creation.
    pub fn barge_ins(&self) -> u64 {
        self.barge_ins
    }

    /// True while the endpoint detector has an active caller utterance.
    pub fn is_speaking(&self) -> bool {
        self.detector.is_speaking()
    }

    /// Scores one frame. A confirmed speech start during TTS playback closes
    /// the TTS state, opens the caller path and emits
    /// [`EndpointEvent::BargeIn`].
    pub fn push(&mut self, probability: f32) -> Option<EndpointEvent> {
        match self.detector.push(probability)? {
            EndpointEvent::SpeechStart {
                onset_ms,
                detected_ms,
            } if self.tts_active => {
                self.tts_active = false;
                self.mic_open = true;
                self.barge_ins += 1;
                Some(EndpointEvent::BargeIn {
                    onset_ms,
                    detected_ms,
                    latency_ms: detected_ms.saturating_sub(onset_ms),
                })
            }
            other => Some(other),
        }
    }

    /// Clears speech state and stream time; keeps TTS/mic flags.
    pub fn reset_detector(&mut self) {
        self.detector.reset();
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn push_frames(detector: &mut EndpointDetector, probs: &[f32]) -> Vec<EndpointEvent> {
        probs
            .iter()
            .filter_map(|&prob| detector.push(prob))
            .collect()
    }

    #[test]
    fn endpointing_config_clamps_and_quantizes() {
        let config = EndpointingConfig::new(9_999, 0, 0);
        assert_eq!(config.threshold_milli(), 1000);
        assert_eq!(config.min_speech_ms(), 1);
        assert_eq!(config.endpoint_silence_ms(), 1);
        assert_eq!(config.min_speech_frames(), 1);
        assert_eq!(config.endpoint_silence_frames(), 1);
        assert_eq!(config.endpoint_latency_ms(), 32);

        let defaults = EndpointingConfig::default();
        assert_eq!(defaults.threshold_milli(), 500);
        assert_eq!(defaults.min_speech_frames(), 2);
        assert_eq!(defaults.endpoint_silence_frames(), 7);
        assert_eq!(defaults.endpoint_latency_ms(), 224);
        assert!(defaults.endpoint_latency_ms() <= 250);
    }

    #[test]
    fn endpointing_config_uses_gateway_config_fields() {
        let mut config = crate::config::Config::code_defaults();
        config.vad_threshold_milli = 650;
        config.vad_min_speech_ms = 96;
        config.vad_endpoint_silence_ms = 160;
        let endpoint = EndpointingConfig::from_config(&config);
        assert_eq!(endpoint.threshold_milli(), 650);
        assert_eq!(endpoint.min_speech_frames(), 3);
        assert_eq!(endpoint.endpoint_silence_frames(), 5);
    }

    #[test]
    fn detector_emits_start_after_min_speech_and_end_after_silence() {
        let mut detector = EndpointDetector::new(EndpointingConfig::default());
        assert!(detector.push(0.0).is_none());
        assert!(detector.push(0.8).is_none());
        assert_eq!(
            detector.push(0.9),
            Some(EndpointEvent::SpeechStart {
                onset_ms: 32,
                detected_ms: 96
            })
        );
        assert!(detector.is_speaking());
        // Hysteresis: 0.4 is above the 0.35 end threshold, so no silence yet.
        assert!(detector.push(0.4).is_none());
        let events = push_frames(&mut detector, &[0.1; 7]);
        assert_eq!(
            events,
            vec![EndpointEvent::SpeechEnd {
                detected_ms: 352,
                endpoint_latency_ms: 224
            }]
        );
        assert!(!detector.is_speaking());
        assert!(detector.push(0.0).is_none());
    }

    #[test]
    fn detector_ignores_short_speech_blips_and_restarts_silence_count() {
        let mut detector = EndpointDetector::new(EndpointingConfig::default());
        assert!(detector.push(0.9).is_none());
        assert!(detector.push(0.1).is_none());
        assert!(detector.push(0.9).is_none());
        assert_eq!(
            detector.push(0.9),
            Some(EndpointEvent::SpeechStart {
                onset_ms: 64,
                detected_ms: 128
            })
        );
        assert!(detector.push(0.8).is_none());
        for _ in 0..6 {
            assert!(detector.push(0.1).is_none());
        }
        // Speech resumes on the seventh frame: silence counter resets.
        assert!(detector.push(0.8).is_none());
        let events = push_frames(&mut detector, &[0.0; 7]);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events.first(),
            Some(EndpointEvent::SpeechEnd {
                endpoint_latency_ms: 224,
                ..
            })
        ));
    }

    #[test]
    fn monitor_turns_speech_during_tts_into_barge_in() {
        let mut monitor = BargeInMonitor::new(EndpointingConfig::default());
        assert!(monitor.mic_open());
        assert!(!monitor.tts_active());
        monitor.set_tts_active(true);
        assert!(!monitor.mic_open());
        assert!(monitor.tts_active());

        assert!(monitor.push(0.9).is_none());
        let event = monitor.push(0.95);
        assert_eq!(
            event,
            Some(EndpointEvent::BargeIn {
                onset_ms: 0,
                detected_ms: 64,
                latency_ms: 64
            })
        );
        assert_eq!(monitor.barge_ins(), 1);
        assert!(monitor.mic_open());
        assert!(!monitor.tts_active());
        assert!(monitor.is_speaking());

        // Speech while TTS is not active is an ordinary speech start.
        monitor.reset_detector();
        assert_eq!(monitor.push(0.9), None);
        assert_eq!(
            monitor.push(0.9),
            Some(EndpointEvent::SpeechStart {
                onset_ms: 0,
                detected_ms: 64
            })
        );
        assert_eq!(monitor.barge_ins(), 1);
    }

    #[tokio::test]
    async fn barge_in_monitor_flushes_outbound_queue_under_150ms() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        for _ in 0..50 {
            assert!(tx
                .send(crate::media::Outbound::Audio(vec![0i16; 160]))
                .await
                .is_ok());
        }
        let mut monitor = BargeInMonitor::new(EndpointingConfig::default());
        monitor.set_tts_active(true);
        let started = tokio::time::Instant::now();
        tokio::time::sleep(std::time::Duration::from_millis(FRAME_MS)).await;
        assert!(monitor.push(0.9).is_none());
        tokio::time::sleep(std::time::Duration::from_millis(FRAME_MS)).await;
        let event = monitor.push(0.9);
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        let flush = crate::tts_pump::flush_outbound(&mut rx);
        let _ = writeln!(
            std::io::stderr().lock(),
            "barge_in_monitor_flush_timing: detection_latency_ms=64 flush_wall_ms={elapsed_ms:.2} flushed_frames={} flushed_samples={} mic_open={} tts_active={}",
            flush.frames,
            flush.samples,
            monitor.mic_open(),
            monitor.tts_active()
        );
        assert!(matches!(
            event,
            Some(EndpointEvent::BargeIn {
                onset_ms: 0,
                detected_ms: 64,
                latency_ms: 64
            })
        ));
        assert_eq!(flush.frames, 50);
        assert_eq!(flush.samples, 50 * 160);
        assert!(monitor.mic_open());
        assert!(!monitor.tts_active());
        assert!(elapsed_ms < 150.0, "barge-in flush took {elapsed_ms:.1} ms");
    }

    #[test]
    fn embedded_model_loads_and_scores_silence_low() {
        let mut silero = Silero::from_embedded(SAMPLE_RATE_HZ);
        assert!(silero.is_ok());
        if let Ok(mut vad) = silero {
            let probs = vad.push_samples(&vec![0i16; 1024]);
            assert!(probs.is_ok());
            if let Ok(probs) = probs {
                assert_eq!(probs.len(), 2);
                assert!(probs.iter().all(|&p| p < 0.5), "probs={probs:?}");
            }
            assert!(matches!(
                vad.process_frame(&[0i16; 10]),
                Err(SileroError::InvalidFrame {
                    expected: FRAME_SAMPLES_16K,
                    got: 10
                })
            ));
        }
        silero = Silero::from_embedded(22_050);
        assert!(matches!(
            silero,
            Err(SileroError::UnsupportedSampleRate(22_050))
        ));
    }

    #[test]
    fn model_can_be_loaded_from_configured_path_or_missing_file() {
        let missing = Silero::from_path(Path::new("/nonexistent/silero.onnx"), SAMPLE_RATE_HZ);
        assert!(matches!(missing, Err(SileroError::ModelIo(_))));
        let embedded_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/silero_vad.onnx");
        let path_text = embedded_path.to_string_lossy().into_owned();
        let loaded = Silero::from_configured(Some(&path_text), SAMPLE_RATE_HZ);
        assert!(loaded.is_ok());
        let default = Silero::from_configured(None, SAMPLE_RATE_HZ);
        assert!(default.is_ok());
    }

    #[test]
    fn framer_buffers_partial_frames_and_resets() {
        let loaded = Silero::from_embedded(8_000);
        assert!(loaded.is_ok(), "model must load");
        let Ok(mut silero) = loaded else {
            return;
        };
        assert_eq!(silero.frame_samples(), FRAME_SAMPLES_8K);
        let first = silero.push_samples(&[0i16; 100]);
        assert!(matches!(first, Ok(ref probs) if probs.is_empty()));
        assert_eq!(silero.pending_samples(), 100);
        let second = silero.push_samples(&[0i16; 200]);
        assert!(matches!(second, Ok(ref probs) if probs.len() == 1));
        assert_eq!(silero.pending_samples(), 44);
        silero.reset();
        assert_eq!(silero.pending_samples(), 0);
        let debug = format!("{silero:?}");
        assert!(debug.contains("sample_rate_hz: 8000"));
    }
}
