//! Live Silero VAD fixture suite (T-029) — ignored by default.
//!
//! Replays the 20 T-026 Hinglish PCM fixtures (16 kHz) plus a constructed
//! barge-in clip through the production Silero model + endpoint/barge-in
//! state machines. Run with:
//! `cargo test -p gateway --release --test live_vad -- --ignored --nocapture`
//! Fixtures live in the local-only `.fixtures/` directory; when absent the
//! test logs a skip line and returns.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use gateway::config::Config;
use gateway::media::Outbound;
use gateway::tts_pump::flush_outbound;
use gateway::vad::{
    BargeInMonitor, EndpointDetector, EndpointEvent, EndpointingConfig, Silero, FRAME_MS,
    FRAME_SAMPLES_16K, SAMPLE_RATE_HZ,
};
use tokio::sync::mpsc;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn load_pcm(path: &PathBuf) -> Vec<i16> {
    let bytes = std::fs::read(path).unwrap_or_default();
    let (pairs, _) = bytes.as_chunks::<2>();
    pairs.iter().map(|pair| i16::from_le_bytes(*pair)).collect()
}

fn fixture_paths() -> Vec<PathBuf> {
    let dir = workspace_root().join(".fixtures/benchmarks/t026/audio16k");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "pcm"))
        .collect();
    paths.sort();
    paths
}

fn percentile(sorted: &[u64], percent: u32) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = sorted
        .len()
        .saturating_sub(1)
        .saturating_mul(usize::try_from(percent).unwrap_or(100))
        / 100;
    sorted[idx.min(sorted.len() - 1)]
}

#[test]
#[ignore = "local fixture suite: needs .fixtures/benchmarks/t026/audio16k"]
fn replays_fixture_suite_with_endpoint_timings() {
    let paths = fixture_paths();
    if paths.is_empty() {
        let _ = writeln!(
            std::io::stderr().lock(),
            "live_vad_skipped: no local fixtures"
        );
        return;
    }
    let config = EndpointingConfig::from_config(&Config::code_defaults());
    let mut silero = match Silero::from_embedded(SAMPLE_RATE_HZ) {
        Ok(vad) => vad,
        Err(err) => {
            let _ = writeln!(std::io::stderr().lock(), "live_vad_model_error: {err:?}");
            return;
        }
    };
    let tail_samples = 8_192usize; // 512 ms trailing silence (16 frames)
    let mut gaps = Vec::new();
    let mut detector_latencies = Vec::new();
    let mut detected_clips = 0usize;
    let mut false_triggers = 0usize;
    let mut lines: Vec<String> = Vec::new();
    for path in &paths {
        let mut samples = load_pcm(path);
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("clip");
        samples.extend(std::iter::repeat_n(0i16, tail_samples));
        silero.reset();
        let probs = silero.push_samples(&samples).unwrap_or_default();
        let mut detector = EndpointDetector::new(config);
        let mut events = Vec::new();
        for &prob in &probs {
            if let Some(event) = detector.push(prob) {
                events.push(event);
            }
        }
        let last_speech_frame = probs
            .iter()
            .enumerate()
            .rev()
            .find(|(_, &prob)| prob >= config.speech_threshold())
            .map(|(idx, _)| idx);
        let last_end = events.iter().rev().find_map(|event| match event {
            EndpointEvent::SpeechEnd {
                detected_ms,
                endpoint_latency_ms,
            } => Some((*detected_ms, *endpoint_latency_ms)),
            _ => None,
        });
        let has_start = events
            .iter()
            .any(|event| matches!(event, EndpointEvent::SpeechStart { .. }));
        match (last_speech_frame, last_end) {
            (Some(frame), Some((detected_ms, detector_latency))) if has_start => {
                detected_clips += 1;
                let last_high_end = u64::try_from(frame + 1)
                    .unwrap_or(u64::MAX)
                    .saturating_mul(FRAME_MS);
                let gap = detected_ms.saturating_sub(last_high_end);
                gaps.push(gap);
                detector_latencies.push(detector_latency);
                // Any extra SpeechStart after the last SpeechEnd is a false trigger.
                let last_end_idx = events
                    .iter()
                    .rposition(|event| matches!(event, EndpointEvent::SpeechEnd { .. }))
                    .unwrap_or(events.len());
                let trailing_starts = events[last_end_idx + 1..]
                    .iter()
                    .filter(|event| matches!(event, EndpointEvent::SpeechStart { .. }))
                    .count();
                false_triggers += trailing_starts;
                if lines.len() < 5 {
                    lines.push(format!(
                        "  clip={name} frames={} starts={} gap_ms={gap} detector_endpoint_ms={detector_latency}",
                        probs.len(),
                        events
                            .iter()
                            .filter(|event| matches!(event, EndpointEvent::SpeechStart { .. }))
                            .count()
                    ));
                }
            }
            _ => {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "  clip={name} missing speech start/end (has_start={has_start})"
                );
            }
        }
    }
    // Silence-only control: 5 s of zeros must not trigger speech.
    silero.reset();
    let silence_len = usize::try_from(5 * SAMPLE_RATE_HZ).unwrap_or(0);
    let silence_probs = silero.push_samples(&vec![0i16; silence_len]);
    let mut silence_detector = EndpointDetector::new(config);
    let mut silence_starts = 0usize;
    for prob in silence_probs.unwrap_or_default() {
        if matches!(
            silence_detector.push(prob),
            Some(EndpointEvent::SpeechStart { .. })
        ) {
            silence_starts += 1;
        }
    }

    gaps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    detector_latencies.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p50 = percentile(&gaps, 50);
    let p95 = percentile(&gaps, 95);
    let detector_p50 = percentile(&detector_latencies, 50);
    let mut report = String::new();
    let _ = writeln!(
        report,
        "live_vad_fixture_timing: clips={} detected={} endpoint_gap_ms_p50={p50} endpoint_gap_ms_p95={p95} detector_endpoint_ms_p50={detector_p50} false_triggers={} silence_starts={silence_starts}",
        paths.len(),
        detected_clips,
        false_triggers
    );
    for line in &lines {
        let _ = writeln!(report, "{line}");
    }
    let _ = write!(std::io::stderr().lock(), "{report}");

    assert_eq!(
        detected_clips,
        paths.len(),
        "all fixture clips must detect speech"
    );
    assert_eq!(
        false_triggers, 0,
        "trailing-silence false triggers: {report}"
    );
    assert_eq!(silence_starts, 0, "silence-only false triggers: {report}");
    assert!(p50 <= 250, "endpoint p50 {p50} exceeds 250 ms budget");
    assert!(detector_p50 <= 250, "detector endpoint p50 exceeds budget");
    assert!(false_triggers * 100 / paths.len().max(1) <= 5);
}

#[tokio::test]
#[ignore = "local fixture suite: needs .fixtures/benchmarks/t026/audio16k"]
async fn barge_in_fixture_flushes_tts_queue_under_150ms() {
    let paths = fixture_paths();
    let first = paths.first().cloned();
    let Some(first) = first else {
        let _ = writeln!(
            std::io::stderr().lock(),
            "live_vad_skipped: no local fixtures"
        );
        return;
    };
    let config = EndpointingConfig::from_config(&Config::code_defaults());
    let mut silero = match Silero::from_embedded(SAMPLE_RATE_HZ) {
        Ok(vad) => vad,
        Err(err) => {
            let _ = writeln!(std::io::stderr().lock(), "live_vad_model_error: {err:?}");
            return;
        }
    };
    let clip = load_pcm(&first);
    // Locate true speech onset (first frame whose Silero probability passes the
    // threshold) so the barge-in latency is measured from speech, not from the
    // TTS clip's leading pad silence.
    let clip_probs = silero.push_samples(&clip).unwrap_or_default();
    let onset_frame = clip_probs
        .iter()
        .position(|&prob| prob >= config.speech_threshold())
        .unwrap_or(0);
    let onset_sample = onset_frame.saturating_mul(FRAME_SAMPLES_16K);
    let mut barge_in_samples = vec![0i16; 8_192]; // 512 ms of agent speech context (16 frames)
    let end = (onset_sample + 2 * FRAME_SAMPLES_16K).min(clip.len());
    if onset_sample < end {
        barge_in_samples.extend_from_slice(&clip[onset_sample..end]);
    }
    silero.reset();
    let mut monitor = BargeInMonitor::new(config);
    monitor.set_tts_active(true);

    // Preload the bounded outbound TTS queue with 1 s of queued 20 ms frames.
    let (outbound_tx, mut outbound_rx) = mpsc::channel(64);
    for _ in 0..50 {
        if outbound_tx
            .send(Outbound::Audio(vec![0i16; 160]))
            .await
            .is_err()
        {
            break;
        }
    }
    let mut onset_instant: Option<tokio::time::Instant> = None;
    let mut detected: Option<(u64, u64, u64, usize, usize, f64)> = None;
    let (frames, _) = barge_in_samples.as_chunks::<FRAME_SAMPLES_16K>();
    for (idx, frame) in frames.iter().enumerate() {
        tokio::time::sleep(Duration::from_millis(FRAME_MS)).await;
        if idx == 16 {
            // Frame 16 covers [now - 32 ms, now]: true speech onset at its start.
            onset_instant = Some(tokio::time::Instant::now() - Duration::from_millis(FRAME_MS));
        }
        let Ok(prob) = silero.process_frame(frame) else {
            continue;
        };
        if let Some(EndpointEvent::BargeIn {
            onset_ms,
            detected_ms,
            latency_ms,
        }) = monitor.push(prob)
        {
            let flush = flush_outbound(&mut outbound_rx);
            let elapsed_ms = onset_instant
                .map(|instant| instant.elapsed().as_secs_f64() * 1000.0)
                .unwrap_or(0.0);
            detected = Some((
                onset_ms,
                detected_ms,
                latency_ms,
                flush.frames,
                flush.samples,
                elapsed_ms,
            ));
            break;
        }
    }
    drop(outbound_tx);
    assert!(detected.is_some(), "barge-in clip did not trigger");
    let Some((onset_ms, detected_ms, latency_ms, frames_flushed, samples, elapsed_ms)) = detected
    else {
        return;
    };
    let _ = writeln!(
        std::io::stderr().lock(),
        "live_vad_barge_in_timing: onset_ms={onset_ms} detected_ms={detected_ms} detection_latency_ms={latency_ms} flush_wall_ms={elapsed_ms:.1} queued_frames_flushed={frames_flushed} queued_samples_flushed={samples} mic_open={} tts_active={}",
        monitor.mic_open(),
        monitor.tts_active()
    );
    assert_eq!(frames_flushed, 50);
    assert_eq!(samples, 50 * 160);
    assert!(monitor.mic_open());
    assert!(!monitor.tts_active());
    assert_eq!(monitor.barge_ins(), 1);
    assert!(
        latency_ms < 150,
        "detection latency {latency_ms} ms exceeds 150 ms"
    );
    assert!(
        elapsed_ms < 150.0,
        "wall onset-to-flush {elapsed_ms:.1} ms exceeds 150 ms"
    );
}
