//! Latency harness (T-032): stage timers over the real gateway pipeline.
//!
//! Injects 16 kHz PCM fixture audio through the production [`crate::vad`]
//! endpoint detector, sentence pipeline ([`crate::pipelining`]), TTS frame
//! pump, barge-in queue flush ([`crate::tts_pump`]) and silence detector
//! ([`crate::silence`]). Provider calls are deterministic in-process doubles
//! configured with a latency [`Profile`] so the nightly run needs no API keys
//! and no network. The report prints p50/p95 per stage and the delta against
//! `references/latency-budget.md` rows.

use std::cmp::Ordering;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use ports::asr::{
    Asr, AudioChunk as AsrAudioChunk, AudioStream as AsrAudioStream, Event as AsrEvent,
    TranscriptStream,
};
use ports::brain::{Brain, Request as BrainRequest, TokenChunk, TokenStream};
use ports::tts::{
    AudioChunk as TtsAudioChunk, AudioStream as TtsAudioStream, Language, Request as TtsRequest,
    Tts, VoiceParams, TELEPHONY_SAMPLE_RATE_HZ,
};
use tokio::sync::mpsc;

use crate::config::Config;
use crate::media::Outbound;
use crate::pipelining::{start_turn, SentenceSplitter};
use crate::silence::{Detector as SilenceDetector, Event as SilenceEvent, FillerBank};
use crate::tts_pump::flush_outbound;
use crate::vad::{
    BargeInMonitor, EndpointDetector, EndpointEvent, EndpointingConfig, Silero, SileroError,
    FRAME_MS, SAMPLE_RATE_HZ,
};

/// Default simulated ASR finalization latency in ms (T-027 live fixture p50).
pub const DEFAULT_ASR_FINAL_MS: u64 = 185;
/// Default simulated LLM first-token latency in ms (flash-class baseline inside
/// the 500 ms budget; override with `--llm-ms` from live chain measurements).
pub const DEFAULT_LLM_FIRST_TOKEN_MS: u64 = 400;
/// Default interval between subsequent LLM token chunks in ms.
pub const DEFAULT_LLM_TOKEN_INTERVAL_MS: u64 = 20;
/// Default simulated TTS first-byte latency in ms (T-028 live p50).
pub const DEFAULT_TTS_FIRST_BYTE_MS: u64 = 130;
/// Default interval between subsequent TTS audio chunks in ms.
pub const DEFAULT_TTS_CHUNK_INTERVAL_MS: u64 = 15;
/// Default number of 40 ms TTS chunks per sentence.
pub const DEFAULT_TTS_CHUNKS: usize = 3;
/// Default number of synthetic clips generated when local fixtures are absent.
pub const DEFAULT_SYNTHETIC_CLIPS: usize = 20;
/// Default repetitions for the barge-in suite.
pub const DEFAULT_BARGE_IN_RUNS: usize = 5;
/// Default repetitions for the silence suite.
pub const DEFAULT_SILENCE_RUNS: usize = 3;

/// Budget thresholds from `references/latency-budget.md` (ms).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Budget {
    /// VAD end-of-speech detect p50 budget.
    pub vad_ms: f64,
    /// ASR partial→final p50 budget.
    pub asr_ms: f64,
    /// LLM first-token p50 budget.
    pub llm_first_token_ms: f64,
    /// Sentence→TTS first-byte p50 budget.
    pub tts_first_byte_ms: f64,
    /// TTS network p50 budget.
    pub tts_network_ms: f64,
    /// Speech→speech total p50 target.
    pub total_p50_ms: f64,
    /// Hard watchdog speech→speech p95 limit.
    pub watchdog_p95_ms: f64,
    /// Barge-in onset→flush limit.
    pub barge_in_ms: f64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            vad_ms: 250.0,
            asr_ms: 300.0,
            llm_first_token_ms: 500.0,
            tts_first_byte_ms: 400.0,
            tts_network_ms: 200.0,
            total_p50_ms: 1_500.0,
            watchdog_p95_ms: 3_000.0,
            barge_in_ms: 150.0,
        }
    }
}

/// Deterministic provider latency profile for the simulated doubles (ms).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// Simulated ASR finalization delay after the endpoint event.
    pub asr_final_ms: u64,
    /// Simulated LLM first-token delay.
    pub llm_first_token_ms: u64,
    /// Interval between subsequent LLM token chunks.
    pub llm_token_interval_ms: u64,
    /// Simulated TTS first-byte delay after a sentence is dispatched.
    pub tts_first_byte_ms: u64,
    /// Interval between subsequent TTS audio chunks.
    pub tts_chunk_interval_ms: u64,
    /// TTS chunks per sentence (at least 1).
    pub tts_chunks: usize,
    /// Barge-in suite repetitions (at least 1).
    pub barge_in_runs: usize,
    /// Silence suite repetitions (at least 1).
    pub silence_runs: usize,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            asr_final_ms: DEFAULT_ASR_FINAL_MS,
            llm_first_token_ms: DEFAULT_LLM_FIRST_TOKEN_MS,
            llm_token_interval_ms: DEFAULT_LLM_TOKEN_INTERVAL_MS,
            tts_first_byte_ms: DEFAULT_TTS_FIRST_BYTE_MS,
            tts_chunk_interval_ms: DEFAULT_TTS_CHUNK_INTERVAL_MS,
            tts_chunks: DEFAULT_TTS_CHUNKS,
            barge_in_runs: DEFAULT_BARGE_IN_RUNS,
            silence_runs: DEFAULT_SILENCE_RUNS,
        }
    }
}

/// Harness suites (ticket T-032).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Suite {
    /// Full speech→speech stage timing only.
    Full,
    /// Barge-in detection + queue flush timing only.
    BargeIn,
    /// Silence prompt + filler bank run only.
    Silence,
    /// Fixture suite: full + barge-in + silence (default).
    Fixtures,
}

impl Suite {
    /// Parses a CLI suite name (`full`, `barge-in`, `silence`, `fixtures`, `all`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full" => Some(Self::Full),
            "barge-in" | "barge_in" | "bargein" => Some(Self::BargeIn),
            "silence" => Some(Self::Silence),
            "fixtures" | "all" => Some(Self::Fixtures),
            _ => None,
        }
    }

    /// Stable suite label used in the report.
    pub fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::BargeIn => "barge-in",
            Self::Silence => "silence",
            Self::Fixtures => "fixtures",
        }
    }

    fn runs_full(self) -> bool {
        matches!(self, Self::Full | Self::Fixtures)
    }

    fn runs_barge_in(self) -> bool {
        matches!(self, Self::BargeIn | Self::Fixtures)
    }

    fn runs_silence(self) -> bool {
        matches!(self, Self::Silence | Self::Fixtures)
    }
}

/// Harness settings (CLI flags map onto these fields).
#[derive(Debug, Clone)]
pub struct Settings {
    /// Suite to run.
    pub suite: Suite,
    /// Optional explicit fixture directory; default is the T-026 audio dir.
    pub fixtures_dir: Option<PathBuf>,
    /// Force synthetic clips instead of reading local fixtures.
    pub synthetic_only: bool,
    /// Synthetic clip count when local fixtures are unavailable.
    pub synthetic_clips: usize,
    /// Simulated provider latency profile.
    pub profile: Profile,
    /// Budget table values.
    pub budget: Budget,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            suite: Suite::Fixtures,
            fixtures_dir: None,
            synthetic_only: false,
            synthetic_clips: DEFAULT_SYNTHETIC_CLIPS,
            profile: Profile::default(),
            budget: Budget::default(),
        }
    }
}

/// Typed failures from the latency harness.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Silero VAD model loading or inference failed.
    #[error("vad error: {0}")]
    Vad(#[from] SileroError),
    /// ASR port returned an error.
    #[error("asr error: {0}")]
    Asr(#[from] ports::asr::Error),
    /// Brain port returned an error.
    #[error("brain error: {0}")]
    Brain(#[from] ports::brain::Error),
    /// Pipelined turn returned an error.
    #[error("pipeline error: {0}")]
    Pipeline(#[from] crate::pipelining::PipelineError),
    /// A fixture clip contained no detectable speech.
    #[error("fixture clip has no detectable speech: {0}")]
    NoSpeech(String),
    /// The barge-in monitor did not emit a barge-in event.
    #[error("barge-in was not detected")]
    NoBargeIn,
    /// A timing hook or pipeline output was missing.
    #[error("missing harness timing: {0}")]
    MissingTiming(&'static str),
    /// Fixture directory IO failed for an explicitly configured path.
    #[error("fixture io error: {0}")]
    FixtureIo(#[from] std::io::Error),
    /// Explicit fixture directory contained no PCM clips.
    #[error("no PCM fixture clips in {0}")]
    NoFixtures(String),
}

/// One 16 kHz mono PCM16 fixture clip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixtureClip {
    /// File name or synthetic clip label.
    pub name: String,
    /// Signed 16-bit mono samples at [`SAMPLE_RATE_HZ`].
    pub samples: Vec<i16>,
}

/// Loads sorted `.pcm` fixture clips (16 kHz mono PCM16) from `dir`.
pub fn load_fixture_clips(dir: &Path) -> Result<Vec<FixtureClip>, std::io::Error> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "pcm") {
            paths.push(path);
        }
    }
    paths.sort();
    let mut clips = Vec::new();
    for path in paths {
        let bytes = std::fs::read(&path)?;
        let (pairs, _) = bytes.as_chunks::<2>();
        if pairs.is_empty() {
            continue;
        }
        let samples: Vec<i16> = pairs.iter().map(|pair| i16::from_le_bytes(*pair)).collect();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("clip.pcm")
            .to_owned();
        clips.push(FixtureClip { name, samples });
    }
    Ok(clips)
}

/// Generates deterministic voiced-speech-like 16 kHz PCM clips for CI when
/// the local T-026 TTS fixtures are absent. Each clip has 192 ms lead silence,
/// 512 ms voiced vowels and 320 ms trailing silence (32 × 32 ms VAD frames).
pub fn synthetic_clips(count: usize) -> Vec<FixtureClip> {
    let mut clips = Vec::with_capacity(count);
    let lead_samples = 6 * 512usize;
    let speech_samples = 16 * 512usize;
    let trail_samples = 10 * 512usize;
    for index in 0..count {
        let step = u32::try_from(index % 5).unwrap_or(0);
        let f0 = 110.0 + 7.0 * f64::from(step);
        let sr = f64::from(SAMPLE_RATE_HZ);
        let mut samples = Vec::with_capacity(lead_samples + speech_samples + trail_samples);
        samples.extend(std::iter::repeat_n(0i16, lead_samples));
        for sample_index in 0..speech_samples {
            let position = u32::try_from(sample_index).unwrap_or(0);
            let t = f64::from(position) / sr;
            let vibrato = 4.0 * (2.0 * std::f64::consts::PI * 4.5 * t).sin();
            let mut voiced = 0.0;
            for harmonic in 1..=10u32 {
                let h = f64::from(harmonic);
                let amplitude = 1.0 / h.powf(1.1);
                voiced += amplitude * (2.0 * std::f64::consts::PI * (f0 + vibrato) * h * t).sin();
            }
            let edge_ms = (sample_index.min(speech_samples - 1 - sample_index) * 1000)
                / usize::try_from(SAMPLE_RATE_HZ).unwrap_or(1);
            let fade = if edge_ms >= 20 {
                1.0
            } else {
                f64::from(u32::try_from(edge_ms).unwrap_or(0)) / 20.0
            };
            samples.push(quantize_s16(voiced * fade * 2_200.0));
        }
        samples.extend(std::iter::repeat_n(0i16, trail_samples));
        clips.push(FixtureClip {
            name: format!("synthetic-{:02}", index.saturating_add(1)),
            samples,
        });
    }
    clips
}

#[allow(clippy::as_conversions)] // T-032 — bounded f64 → i16 PCM quantization
fn quantize_s16(value: f64) -> i16 {
    value.clamp(-32767.0, 32767.0) as i16
}

/// Aggregated p50/p95 in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stats {
    /// 50th percentile.
    pub p50_ms: f64,
    /// 95th percentile.
    pub p95_ms: f64,
}

impl Stats {
    /// Computes p50/p95 from raw millisecond samples (empty → zeroes).
    pub fn from_samples(mut samples: Vec<f64>) -> Self {
        if samples.is_empty() {
            return Self {
                p50_ms: 0.0,
                p95_ms: 0.0,
            };
        }
        samples.sort_by(|left, right| left.partial_cmp(right).unwrap_or(Ordering::Equal));
        let p50 = samples[percentile_index(samples.len(), 50)];
        let p95 = samples[percentile_index(samples.len(), 95)];
        Self {
            p50_ms: p50,
            p95_ms: p95,
        }
    }
}

fn percentile_index(len: usize, percentile: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let rank = (len.saturating_mul(percentile).saturating_add(99)) / 100;
    rank.saturating_sub(1).min(len - 1)
}

#[derive(Debug, Clone, Copy)]
struct StageSample {
    vad_ms: f64,
    asr_ms: f64,
    llm_first_token_ms: f64,
    sentence_to_tts_first_byte_ms: f64,
    tts_network_ms: f64,
    total_ms: f64,
}

#[derive(Debug, Clone, Copy)]
struct BargeInSample {
    detect_ms: f64,
    flush_ms: f64,
    total_ms: f64,
    flushed_frames: usize,
    flushed_samples: usize,
}

#[derive(Debug, Clone, Copy)]
struct SilenceSample {
    prompt_ms: f64,
    rearm_prompt_ms: f64,
    filler_count: usize,
    rotation_ok: bool,
}

/// Result of a harness run.
#[derive(Debug, Clone)]
pub struct Outcome {
    suite: Suite,
    fixture_source: String,
    profile: Profile,
    budget: Budget,
    stage_samples: Vec<StageSample>,
    barge_in_samples: Vec<BargeInSample>,
    silence_samples: Vec<SilenceSample>,
    silence_threshold_ms: f64,
}

impl Outcome {
    /// Renders the markdown report with budget deltas and PASS/FAIL status.
    pub fn render(&self) -> String {
        let mut report = String::new();
        let _ = writeln!(report, "# Latency harness report");
        let _ = writeln!(report);
        let _ = writeln!(report, "- Suite: `{}`", self.suite.name());
        let _ = writeln!(report, "- Fixture source: {}", self.fixture_source);
        let _ = writeln!(
            report,
            "- Provider profile: ASR final {} ms, LLM first token {} ms (token interval {} ms), TTS first byte {} ms ({} chunks)",
            self.profile.asr_final_ms,
            self.profile.llm_first_token_ms,
            self.profile.llm_token_interval_ms,
            self.profile.tts_first_byte_ms,
            self.profile.tts_chunks.max(1)
        );
        let _ = writeln!(
            report,
            "- Measurement hygiene: VAD endpoint latency is audio-time frame-in delta from the real Silero model; downstream stages are wall-clock at token-in / byte-out boundaries; provider stages use deterministic in-process doubles (no network/API calls)."
        );

        if !self.stage_samples.is_empty() {
            let rows = self.stage_rows();
            let _ = writeln!(report, "\n## Stage timings (ms)\n");
            let _ = writeln!(
                report,
                "| Stage | Budget p50 | Measured p50 | Measured p95 | Delta p50 | Status |"
            );
            let _ = writeln!(report, "|---|---:|---:|---:|---:|---|");
            for row in &rows {
                let _ = writeln!(
                    report,
                    "| {} | {:.1} | {:.1} | {:.1} | {:+} | {} |",
                    row.name,
                    row.budget_ms,
                    row.stats.p50_ms,
                    row.stats.p95_ms,
                    signed_delta(row.stats.p50_ms - row.budget_ms),
                    status(row.stats.p50_ms, row.budget_ms)
                );
            }
            let total = stats_for(&self.stage_samples, |sample| sample.total_ms);
            let _ = writeln!(
                report,
                "\n- Speech→speech p95 watchdog (≤ {:.1} ms): {:.1} ms — {}",
                self.budget.watchdog_p95_ms,
                total.p95_ms,
                status(total.p95_ms, self.budget.watchdog_p95_ms)
            );
            let _ = writeln!(
                report,
                "- Turns measured: {}; total p50 target ≤ {:.1} ms → {}",
                self.stage_samples.len(),
                self.budget.total_p50_ms,
                status(total.p50_ms, self.budget.total_p50_ms)
            );
        }

        if !self.barge_in_samples.is_empty() {
            let total = stats_for(&self.barge_in_samples, |sample| sample.total_ms);
            let detect = stats_for(&self.barge_in_samples, |sample| sample.detect_ms);
            let flush = stats_for(&self.barge_in_samples, |sample| sample.flush_ms);
            let _ = writeln!(report, "\n## Barge-in (ms)\n");
            let _ = writeln!(
                report,
                "| Metric | Budget | Measured p50 | Measured p95 | Delta p50 | Status |"
            );
            let _ = writeln!(report, "|---|---:|---:|---:|---:|---|");
            let _ = writeln!(
                report,
                "| Barge-in onset → queue flushed | {:.1} | {:.1} | {:.1} | {:+} | {} |",
                self.budget.barge_in_ms,
                total.p50_ms,
                total.p95_ms,
                signed_delta(total.p50_ms - self.budget.barge_in_ms),
                status(total.p50_ms, self.budget.barge_in_ms)
            );
            let first = self.barge_in_samples[0];
            let _ = writeln!(
                report,
                "\n- Audio-time detection latency p50={:.1} ms p95={:.1} ms; synchronous queue flush p50={:.1} ms p95={:.1} ms",
                detect.p50_ms, detect.p95_ms, flush.p50_ms, flush.p95_ms
            );
            let _ = writeln!(
                report,
                "- Runs: {}; flushed {} frames / {} samples per barge-in",
                self.barge_in_samples.len(),
                first.flushed_frames,
                first.flushed_samples
            );
        }

        if !self.silence_samples.is_empty() {
            let prompt = stats_for(&self.silence_samples, |sample| sample.prompt_ms);
            let rearm = stats_for(&self.silence_samples, |sample| sample.rearm_prompt_ms);
            let first = self.silence_samples[0];
            let _ = writeln!(report, "\n## Silence handler (ms)\n");
            let _ = writeln!(
                report,
                "| Metric | Target | Measured p50 | Measured p95 | Delta p50 | Status |"
            );
            let _ = writeln!(report, "|---|---:|---:|---:|---:|---|");
            let _ = writeln!(
                report,
                "| Silence prompt latency | {:.1} | {:.1} | {:.1} | {:+} | {} |",
                self.silence_threshold_ms,
                prompt.p50_ms,
                prompt.p95_ms,
                signed_delta(prompt.p50_ms - self.silence_threshold_ms),
                status(prompt.p50_ms, self.silence_threshold_ms)
            );
            let _ = writeln!(
                report,
                "\n- Speech re-arm prompt p50={:.1} ms p95={:.1} ms; filler bank {} phrases (rotation_ok={})",
                rearm.p50_ms, rearm.p95_ms, first.filler_count, first.rotation_ok
            );
        }

        let _ = writeln!(
            report,
            "\n_Regression rule (ci/quality-gates.md G-nightly): >10% stage regression vs previous baseline opens a ticket against the owning crate._"
        );
        report
    }

    fn stage_rows(&self) -> Vec<StageRow> {
        vec![
            StageRow {
                name: "VAD end-of-speech detect",
                budget_ms: self.budget.vad_ms,
                stats: stats_for(&self.stage_samples, |sample| sample.vad_ms),
            },
            StageRow {
                name: "ASR partial→final",
                budget_ms: self.budget.asr_ms,
                stats: stats_for(&self.stage_samples, |sample| sample.asr_ms),
            },
            StageRow {
                name: "LLM first token",
                budget_ms: self.budget.llm_first_token_ms,
                stats: stats_for(&self.stage_samples, |sample| sample.llm_first_token_ms),
            },
            StageRow {
                name: "Sentence → TTS first byte",
                budget_ms: self.budget.tts_first_byte_ms,
                stats: stats_for(&self.stage_samples, |sample| {
                    sample.sentence_to_tts_first_byte_ms
                }),
            },
            StageRow {
                name: "TTS network",
                budget_ms: self.budget.tts_network_ms,
                stats: stats_for(&self.stage_samples, |sample| sample.tts_network_ms),
            },
            StageRow {
                name: "Speech → speech total",
                budget_ms: self.budget.total_p50_ms,
                stats: stats_for(&self.stage_samples, |sample| sample.total_ms),
            },
        ]
    }
}

struct StageRow {
    name: &'static str,
    budget_ms: f64,
    stats: Stats,
}

fn stats_for<T: Copy>(samples: &[T], extract: impl Fn(T) -> f64) -> Stats {
    Stats::from_samples(samples.iter().copied().map(extract).collect())
}

fn status(measured: f64, budget: f64) -> &'static str {
    if measured <= budget {
        "PASS"
    } else {
        "FAIL"
    }
}

fn signed_delta(delta: f64) -> String {
    format!("{delta:+.1}")
}

fn ms_from_u64(milliseconds: u64) -> f64 {
    Duration::from_millis(milliseconds).as_secs_f64() * 1000.0
}

fn elapsed_ms(start: Instant, end: Instant) -> f64 {
    end.saturating_duration_since(start).as_secs_f64() * 1000.0
}

#[derive(Debug, Clone)]
struct VadAnalysis {
    endpoint_latency_ms: f64,
    probabilities: Vec<f32>,
}

fn analyze_vad(
    silero: &mut Silero,
    config: EndpointingConfig,
    clip: &FixtureClip,
) -> Result<VadAnalysis, Error> {
    silero.reset();
    // Local T-026 clips are trimmed to speech bounds; append 512 ms of
    // trailing silence so the aggressive endpoint (224 ms) has frames to
    // confirm SpeechEnd (same replay rule as tests/live_vad.rs).
    let mut samples = clip.samples.clone();
    samples.extend(std::iter::repeat_n(0i16, 8_192usize));
    let probabilities = silero.push_samples(&samples)?;
    let mut detector = EndpointDetector::new(config);
    let mut events = Vec::new();
    for &probability in &probabilities {
        if let Some(event) = detector.push(probability) {
            events.push(event);
        }
    }
    let has_start = events
        .iter()
        .any(|event| matches!(event, EndpointEvent::SpeechStart { .. }));
    let last_end = events.iter().rev().find_map(|event| match event {
        EndpointEvent::SpeechEnd {
            detected_ms,
            endpoint_latency_ms,
        } => Some((*detected_ms, *endpoint_latency_ms)),
        _ => None,
    });
    let Some((detected_ms, detector_latency_ms)) = last_end else {
        return Err(Error::NoSpeech(clip.name.clone()));
    };
    if !has_start {
        return Err(Error::NoSpeech(clip.name.clone()));
    }
    let last_high_frame = probabilities
        .iter()
        .enumerate()
        .rev()
        .find(|(_, &probability)| probability >= config.speech_threshold())
        .map(|(index, _)| index);
    let gap_ms = match last_high_frame {
        Some(frame) => {
            let frame_end_ms = u64::try_from(frame.saturating_add(1))
                .unwrap_or(u64::MAX)
                .saturating_mul(FRAME_MS);
            detected_ms.saturating_sub(frame_end_ms)
        }
        None => detector_latency_ms,
    };
    Ok(VadAnalysis {
        endpoint_latency_ms: ms_from_u64(gap_ms),
        probabilities,
    })
}

fn asr_stream_from_clip(clip: &FixtureClip) -> AsrAudioStream {
    let chunk_samples = 1_600usize;
    let chunks: Vec<AsrAudioChunk> = clip
        .samples
        .chunks(chunk_samples)
        .map(|samples| AsrAudioChunk::new(samples.to_vec(), ports::asr::SAMPLE_RATE_HZ))
        .collect();
    Box::pin(futures_util::stream::iter(chunks))
}

struct SimAsr {
    final_ms: u64,
    caller_text: String,
    consumed_samples: Arc<AtomicUsize>,
}

impl SimAsr {
    fn new(final_ms: u64, caller_text: impl Into<String>) -> Self {
        Self {
            final_ms,
            caller_text: caller_text.into(),
            consumed_samples: Arc::new(AtomicUsize::new(0)),
        }
    }
}

#[async_trait]
impl Asr for SimAsr {
    async fn stream(&self, mut audio: AsrAudioStream) -> ports::asr::Result<TranscriptStream> {
        let consumed = Arc::clone(&self.consumed_samples);
        tokio::spawn(async move {
            while let Some(chunk) = audio.next().await {
                consumed.fetch_add(chunk.samples().len(), AtomicOrdering::SeqCst);
            }
        });
        let delay = Duration::from_millis(self.final_ms);
        let text = self.caller_text.clone();
        let stream =
            futures_util::stream::unfold(AsrPhase::Partial(text), move |phase| async move {
                match phase {
                    AsrPhase::Partial(text) => Some((
                        Ok::<AsrEvent, ports::asr::Error>(AsrEvent::Partial { text: text.clone() }),
                        AsrPhase::Final(text),
                    )),
                    AsrPhase::Final(text) => {
                        tokio::time::sleep(delay).await;
                        Some((
                            Ok::<AsrEvent, ports::asr::Error>(AsrEvent::Final {
                                text: text.clone(),
                            }),
                            AsrPhase::Done,
                        ))
                    }
                    AsrPhase::Done => None,
                }
            });
        Ok(Box::pin(stream))
    }
}

#[derive(Debug, Clone)]
enum AsrPhase {
    Partial(String),
    Final(String),
    Done,
}

struct SimBrain {
    tokens: Vec<String>,
    first_token_ms: u64,
    interval_ms: u64,
}

#[async_trait]
impl Brain for SimBrain {
    async fn stream(&self, _req: &BrainRequest<'_>) -> ports::brain::Result<TokenStream> {
        let tokens = self.tokens.clone();
        let first = Duration::from_millis(self.first_token_ms);
        let interval = Duration::from_millis(self.interval_ms);
        let stream =
            futures_util::stream::unfold((tokens, 0usize), move |(tokens, index)| async move {
                let token = tokens.get(index)?.clone();
                let delay = if index == 0 { first } else { interval };
                tokio::time::sleep(delay).await;
                let item = Ok::<TokenChunk, ports::brain::Error>(TokenChunk { text: token });
                Some((item, (tokens, index.saturating_add(1))))
            });
        Ok(Box::pin(stream))
    }
}

fn reply_tokens() -> Vec<String> {
    ["नमस्ते! ", "मैं आपकी ", "कैसे ", "मदद ", "कर ", "सकता ", "हूँ।"]
        .iter()
        .map(|token| (*token).to_owned())
        .collect()
}

#[derive(Debug, Clone, Default)]
struct TimingHooks {
    request_at: Arc<Mutex<Option<Instant>>>,
    first_byte_at: Arc<Mutex<Option<Instant>>>,
}

impl TimingHooks {
    fn mark(slot: &Mutex<Option<Instant>>) {
        if let Ok(mut guard) = slot.lock() {
            if guard.is_none() {
                *guard = Some(Instant::now());
            }
        }
    }

    fn get(slot: &Mutex<Option<Instant>>) -> Option<Instant> {
        slot.lock().ok().and_then(|guard| *guard)
    }
}

struct SimTts {
    first_byte_ms: u64,
    chunk_interval_ms: u64,
    chunks: usize,
    hooks: TimingHooks,
}

#[async_trait]
impl Tts for SimTts {
    async fn stream(&self, req: &TtsRequest<'_>) -> ports::tts::Result<TtsAudioStream> {
        req.params.validate()?;
        if req.text.trim().is_empty() {
            return Err(ports::tts::Error::InvalidParams("text must not be empty"));
        }
        TimingHooks::mark(&self.hooks.request_at);
        let first = Duration::from_millis(self.first_byte_ms);
        let interval = Duration::from_millis(self.chunk_interval_ms);
        let chunks = self.chunks.max(1);
        let hooks = self.hooks.clone();
        let stream = futures_util::stream::unfold(0usize, move |index| {
            let hooks = hooks.clone();
            async move {
                if index >= chunks {
                    return None;
                }
                let delay = if index == 0 { first } else { interval };
                tokio::time::sleep(delay).await;
                if index == 0 {
                    TimingHooks::mark(&hooks.first_byte_at);
                }
                let chunk = TtsAudioChunk::new(vec![0i16; 320], TELEPHONY_SAMPLE_RATE_HZ);
                let item = Ok::<TtsAudioChunk, ports::tts::Error>(chunk);
                Some((item, index.saturating_add(1)))
            }
        });
        Ok(Box::pin(stream))
    }
}

async fn run_stage_turn(
    clip: &FixtureClip,
    profile: &Profile,
    config: &Config,
    silero: &mut Silero,
) -> Result<StageSample, Error> {
    let endpoint = EndpointingConfig::from_config(config);
    let vad = analyze_vad(silero, endpoint, clip)?;

    let asr_start = Instant::now();
    let sim_asr = SimAsr::new(profile.asr_final_ms, "नमस्ते, मैं ठीक हूँ।");
    let mut transcript = sim_asr.stream(asr_stream_from_clip(clip)).await?;
    let mut partial_at = None;
    let mut final_at = None;
    while let Some(item) = transcript.next().await {
        match item? {
            AsrEvent::Partial { .. } => {
                if partial_at.is_none() {
                    partial_at = Some(Instant::now());
                }
            }
            AsrEvent::Final { .. } => {
                final_at = Some(Instant::now());
                break;
            }
        }
    }
    let final_at = final_at.ok_or(Error::MissingTiming("asr final"))?;
    let partial_at = partial_at.unwrap_or(asr_start);
    let asr_ms = elapsed_ms(partial_at, final_at);

    let brain = SimBrain {
        tokens: reply_tokens(),
        first_token_ms: profile.llm_first_token_ms,
        interval_ms: profile.llm_token_interval_ms,
    };
    let request = BrainRequest {
        model: "harness-sim",
        temperature: None,
        messages: &[],
    };
    let raw_tokens = brain.stream(&request).await?;
    let first_token_slot = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&first_token_slot);
    let tracked_tokens = raw_tokens.map(move |item| {
        if let Ok(mut guard) = slot.lock() {
            if guard.is_none() {
                *guard = Some(Instant::now());
            }
        }
        item
    });
    let hooks = TimingHooks::default();
    let tts = Arc::new(SimTts {
        first_byte_ms: profile.tts_first_byte_ms,
        chunk_interval_ms: profile.tts_chunk_interval_ms,
        chunks: profile.tts_chunks.max(1),
        hooks: hooks.clone(),
    });
    let params = VoiceParams::new("shubh_enhi_ads", Language::Hinglish, 1.0);
    let mut turn = start_turn(
        Box::pin(tracked_tokens),
        SentenceSplitter::with_max_chars(config.sentence_max_chars),
        tts,
        params,
    )?;
    let mut first_audio_at = None;
    while turn.audio.recv().await.is_some() {
        if first_audio_at.is_none() {
            first_audio_at = Some(Instant::now());
        }
    }
    let summary = turn.finish().await?;
    if summary.sentences == 0 {
        return Err(Error::MissingTiming("tts sentence"));
    }
    let first_token_at =
        TimingHooks::get(&first_token_slot).ok_or(Error::MissingTiming("llm first token"))?;
    let tts_request_at =
        TimingHooks::get(&hooks.request_at).ok_or(Error::MissingTiming("tts request"))?;
    let tts_first_byte_at =
        TimingHooks::get(&hooks.first_byte_at).ok_or(Error::MissingTiming("tts first byte"))?;
    let first_audio_at = first_audio_at.ok_or(Error::MissingTiming("first outbound audio"))?;

    Ok(StageSample {
        vad_ms: vad.endpoint_latency_ms,
        asr_ms,
        llm_first_token_ms: elapsed_ms(final_at, first_token_at),
        // reply_tokens() starts with a complete sentence ("नमस्ते!"), so the
        // first sentence is ready at the first LLM token (T-030 rule 2).
        sentence_to_tts_first_byte_ms: elapsed_ms(first_token_at, tts_first_byte_at),
        tts_network_ms: elapsed_ms(tts_request_at, tts_first_byte_at),
        total_ms: vad.endpoint_latency_ms + elapsed_ms(asr_start, first_audio_at),
    })
}

async fn run_barge_in(
    clip: &FixtureClip,
    profile: &Profile,
    config: &Config,
    silero: &mut Silero,
) -> Result<Vec<BargeInSample>, Error> {
    let endpoint = EndpointingConfig::from_config(config);
    let analysis = analyze_vad(silero, endpoint, clip)?;
    let probabilities = analysis.probabilities;
    let threshold = endpoint.speech_threshold();
    let onset = probabilities
        .windows(2)
        .position(|window| window[0] >= threshold && window[1] >= threshold)
        .ok_or_else(|| Error::NoSpeech(clip.name.clone()))?;
    let confirming = onset + 1;
    let runs = profile.barge_in_runs.max(1);
    let mut samples = Vec::with_capacity(runs);
    for _ in 0..runs {
        let (tx, mut rx) = mpsc::channel(64);
        for _ in 0..50 {
            tx.send(Outbound::Audio(vec![0i16; 160]))
                .await
                .map_err(|_| Error::MissingTiming("barge-in queue"))?;
        }
        let mut monitor = BargeInMonitor::new(endpoint);
        monitor.set_tts_active(true);
        let started = Instant::now();
        let mut emitted = None;
        for probability in &probabilities[onset..=confirming] {
            tokio::time::sleep(Duration::from_millis(FRAME_MS)).await;
            if let Some(event) = monitor.push(*probability) {
                emitted = Some(event);
            }
        }
        let Some(event) = emitted else {
            return Err(Error::NoBargeIn);
        };
        let detect_ms = match event {
            EndpointEvent::BargeIn { latency_ms, .. } => ms_from_u64(latency_ms),
            _ => return Err(Error::NoBargeIn),
        };
        let flush_start = Instant::now();
        let flushed = flush_outbound(&mut rx);
        let flush_ms = elapsed_ms(flush_start, Instant::now());
        let total_ms = elapsed_ms(started, Instant::now());
        if !monitor.mic_open() || monitor.tts_active() {
            return Err(Error::NoBargeIn);
        }
        samples.push(BargeInSample {
            detect_ms,
            flush_ms,
            total_ms,
            flushed_frames: flushed.frames,
            flushed_samples: flushed.samples,
        });
    }
    Ok(samples)
}

fn run_silence(config: &Config, profile: &Profile) -> Vec<SilenceSample> {
    let copy = config.copy_for(None);
    let frame = Duration::from_millis(20);
    let runs = profile.silence_runs.max(1);
    let mut samples = Vec::with_capacity(runs);
    for _ in 0..runs {
        let mut detector = SilenceDetector::from_copy(&copy);
        let mut prompt_ms = None;
        for tick in 1..=1000u64 {
            if let Some(SilenceEvent::Prompt(_)) = detector.observe(frame, false) {
                if prompt_ms.is_none() {
                    prompt_ms = Some(ms_from_u64(tick.saturating_mul(20)));
                }
            }
        }
        let mut rearm = SilenceDetector::from_copy(&copy);
        let mut rearm_ms = None;
        for tick in 1..=1000u64 {
            let caller_speech = (150..=159).contains(&tick);
            if let Some(SilenceEvent::Prompt(_)) = rearm.observe(frame, caller_speech) {
                if rearm_ms.is_none() {
                    rearm_ms = Some(ms_from_u64(tick.saturating_mul(20)));
                }
            }
        }
        let mut bank = FillerBank::from_copy(&copy);
        let filler_count = bank.len();
        let first = bank.next_phrase().to_owned();
        let second = bank.next_phrase().to_owned();
        let rotation_ok = !first.is_empty() && first != second;
        samples.push(SilenceSample {
            prompt_ms: prompt_ms.unwrap_or(0.0),
            rearm_prompt_ms: rearm_ms.unwrap_or(0.0),
            filler_count,
            rotation_ok,
        });
    }
    samples
}

fn resolve_clips(settings: &Settings) -> Result<(Vec<FixtureClip>, String), Error> {
    if settings.synthetic_only {
        let clips = synthetic_clips(settings.synthetic_clips.max(1));
        let source = format!("synthetic ({} clips generated)", clips.len());
        return Ok((clips, source));
    }
    let default_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.fixtures/benchmarks/t026/audio16k");
    let (directory, explicit) = match &settings.fixtures_dir {
        Some(path) => (path.clone(), true),
        None => (default_dir, false),
    };
    match load_fixture_clips(&directory) {
        Ok(clips) if !clips.is_empty() => {
            let label = if explicit {
                directory.display().to_string()
            } else {
                ".fixtures/benchmarks/t026/audio16k".to_owned()
            };
            let source = format!("local {label} ({} clips)", clips.len());
            Ok((clips, source))
        }
        Ok(_) => {
            if explicit {
                return Err(Error::NoFixtures(directory.display().to_string()));
            }
            let clips = synthetic_clips(settings.synthetic_clips.max(1));
            let source = format!("synthetic ({} clips generated)", clips.len());
            Ok((clips, source))
        }
        Err(error) => {
            if explicit {
                return Err(Error::FixtureIo(error));
            }
            let clips = synthetic_clips(settings.synthetic_clips.max(1));
            let source = format!(
                "synthetic ({} clips generated; local fixtures unavailable)",
                clips.len()
            );
            Ok((clips, source))
        }
    }
}

/// Runs the configured suite and returns aggregate p50/p95 samples.
pub async fn run(settings: &Settings) -> Result<Outcome, Error> {
    let config = Config::code_defaults();
    let needs_clips = settings.suite.runs_full() || settings.suite.runs_barge_in();
    let (clips, fixture_source) = if needs_clips {
        resolve_clips(settings)?
    } else {
        (Vec::new(), "none (silence suite)".to_owned())
    };
    let mut silero = if needs_clips {
        Some(Silero::from_configured(
            config.vad_model_path.as_deref(),
            SAMPLE_RATE_HZ,
        )?)
    } else {
        None
    };
    let mut outcome = Outcome {
        suite: settings.suite,
        fixture_source,
        profile: settings.profile.clone(),
        budget: settings.budget,
        stage_samples: Vec::new(),
        barge_in_samples: Vec::new(),
        silence_samples: Vec::new(),
        silence_threshold_ms: ms_from_u64(config.silence_prompt_secs.saturating_mul(1000)),
    };

    if settings.suite.runs_full() {
        let silero = silero.as_mut().ok_or(Error::MissingTiming("vad model"))?;
        for clip in &clips {
            let sample = run_stage_turn(clip, &settings.profile, &config, silero).await?;
            outcome.stage_samples.push(sample);
        }
    }
    if settings.suite.runs_barge_in() {
        let silero = silero.as_mut().ok_or(Error::MissingTiming("vad model"))?;
        let clip = clips
            .first()
            .ok_or_else(|| Error::NoFixtures("fixtures".to_owned()))?;
        outcome.barge_in_samples = run_barge_in(clip, &settings.profile, &config, silero).await?;
    }
    if settings.suite.runs_silence() {
        outcome.silence_samples = run_silence(&config, &settings.profile);
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_percentiles_and_empty() {
        assert_eq!(
            Stats::from_samples(Vec::new()),
            Stats {
                p50_ms: 0.0,
                p95_ms: 0.0
            }
        );
        let stats = Stats::from_samples(vec![100.0, 300.0, 200.0, 400.0, 500.0]);
        assert!((stats.p50_ms - 300.0).abs() < 0.001);
        assert!((stats.p95_ms - 500.0).abs() < 0.001);
    }

    #[test]
    fn suite_parse_accepts_documented_names() {
        assert_eq!(Suite::parse("full"), Some(Suite::Full));
        assert_eq!(Suite::parse("barge-in"), Some(Suite::BargeIn));
        assert_eq!(Suite::parse("silence"), Some(Suite::Silence));
        assert_eq!(Suite::parse("fixtures"), Some(Suite::Fixtures));
        assert_eq!(Suite::parse("all"), Some(Suite::Fixtures));
        assert_eq!(Suite::parse("nope"), None);
    }

    #[test]
    fn synthetic_clip_triggers_silero_endpoint() {
        let clips = synthetic_clips(1);
        assert_eq!(clips.len(), 1);
        let clip = &clips[0];
        let endpoint = EndpointingConfig::from_config(&Config::code_defaults());
        let loaded = Silero::from_embedded(SAMPLE_RATE_HZ);
        assert!(loaded.is_ok(), "embedded silero model must load");
        let Ok(mut silero) = loaded else {
            return;
        };
        let analysis = analyze_vad(&mut silero, endpoint, clip);
        assert!(
            analysis.is_ok(),
            "synthetic clip must trigger endpoint: {analysis:?}"
        );
        if let Ok(analysis) = analysis {
            assert!(analysis.endpoint_latency_ms > 0.0);
            assert!(analysis.endpoint_latency_ms <= 320.0);
        }
    }

    #[tokio::test]
    async fn fast_profile_runs_all_suites_and_renders_budget_rows() {
        let settings = Settings {
            suite: Suite::Fixtures,
            fixtures_dir: None,
            synthetic_only: true,
            synthetic_clips: 1,
            profile: Profile {
                asr_final_ms: 2,
                llm_first_token_ms: 2,
                llm_token_interval_ms: 1,
                tts_first_byte_ms: 2,
                tts_chunk_interval_ms: 1,
                tts_chunks: 1,
                barge_in_runs: 1,
                silence_runs: 1,
            },
            budget: Budget::default(),
        };
        let outcome = run(&settings).await;
        assert!(outcome.is_ok(), "harness run failed: {outcome:?}");
        let Ok(outcome) = outcome else {
            return;
        };
        assert_eq!(outcome.stage_samples.len(), 1);
        assert_eq!(outcome.barge_in_samples.len(), 1);
        assert_eq!(outcome.silence_samples.len(), 1);
        let report = outcome.render();
        for needle in [
            "VAD end-of-speech detect",
            "ASR partial→final",
            "LLM first token",
            "Sentence → TTS first byte",
            "TTS network",
            "Speech → speech total",
            "Barge-in onset → queue flushed",
            "Silence prompt latency",
            "PASS",
        ] {
            assert!(
                report.contains(needle),
                "report missing {needle:?}:\n{report}"
            );
        }
    }

    #[tokio::test]
    async fn report_flags_budget_exceeded_with_positive_delta() {
        let outcome = Outcome {
            suite: Suite::Full,
            fixture_source: "test".to_owned(),
            profile: Profile::default(),
            budget: Budget::default(),
            stage_samples: vec![StageSample {
                vad_ms: 224.0,
                asr_ms: 185.0,
                llm_first_token_ms: 500.0,
                sentence_to_tts_first_byte_ms: 130.0,
                tts_network_ms: 130.0,
                total_ms: 2_000.0,
            }],
            barge_in_samples: Vec::new(),
            silence_samples: Vec::new(),
            silence_threshold_ms: 5_000.0,
        };
        let report = outcome.render();
        assert!(report.contains("FAIL"), "expected FAIL row:\n{report}");
        assert!(
            report.contains("+500.0"),
            "expected positive delta:\n{report}"
        );
    }

    #[tokio::test]
    async fn explicit_missing_fixture_dir_returns_error() {
        let settings = Settings {
            suite: Suite::Full,
            fixtures_dir: Some(PathBuf::from("/nonexistent/drusty-fixtures")),
            synthetic_only: false,
            synthetic_clips: 1,
            profile: Profile::default(),
            budget: Budget::default(),
        };
        assert!(matches!(run(&settings).await, Err(Error::FixtureIo(_))));
    }
}
