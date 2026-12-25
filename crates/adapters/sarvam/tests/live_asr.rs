//! Live Sarvam Saaras v4 ASR fixture replay (T-027) — ignored by default.
//!
//! Run with `SARVAM_API_KEY` exported:
//! `cargo test -p sarvam --features client --test live_asr -- --ignored --nocapture`
//! Replays the 20 T-025/T-026 Hinglish PCM fixtures (16 kHz, 100 ms real-time
//! chunks) through the production adapter and logs per-clip partial/final
//! stage timings plus a summary.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use ports::asr::{Asr, AudioChunk, AudioStream, Event, SAMPLE_RATE_HZ};
use sarvam::{AsrClient, AsrSettings};
use tokio::time::{sleep, timeout, Instant};

const CHUNK_SAMPLES: usize = 1_600; // 100 ms at 16 kHz

struct Clip {
    id: u64,
    name: String,
    chunks: Vec<AudioChunk>,
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn load_fixtures() -> Vec<(u64, String)> {
    let path = workspace_root().join("scripts/spikes/t026-fixtures.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item.get("id").and_then(serde_json::Value::as_u64)?;
            let text = item
                .get("text")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_owned();
            Some((id, text))
        })
        .collect()
}

fn load_clips() -> Vec<Clip> {
    let dir = workspace_root().join(".fixtures/benchmarks/t026/audio16k");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "pcm"))
        .collect();
    paths.sort();
    let mut clips = Vec::new();
    for path in paths {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(id) = name
            .split('-')
            .next()
            .and_then(|prefix| prefix.parse::<u64>().ok())
        else {
            continue;
        };
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let (pairs, _) = bytes.as_chunks::<2>();
        let samples: Vec<i16> = pairs.iter().map(|pair| i16::from_le_bytes(*pair)).collect();
        let chunks: Vec<AudioChunk> = samples
            .chunks(CHUNK_SAMPLES)
            .map(|part| AudioChunk::new(part.to_vec(), SAMPLE_RATE_HZ))
            .collect();
        clips.push(Clip {
            id,
            name: name.to_owned(),
            chunks,
        });
    }
    clips
}

fn paced_stream(
    chunks: Vec<AudioChunk>,
    first_chunk_at: Arc<Mutex<Option<Instant>>>,
    speech_end_at: Arc<Mutex<Option<Instant>>>,
) -> AudioStream {
    let state = (VecDeque::from(chunks), false, first_chunk_at, speech_end_at);
    Box::pin(futures_util::stream::unfold(
        state,
        |(mut chunks, yielded_any, first_chunk_at, speech_end_at)| async move {
            if let Some(chunk) = chunks.pop_front() {
                if yielded_any {
                    sleep(Duration::from_millis(100)).await;
                }
                if let Ok(mut slot) = first_chunk_at.lock() {
                    if slot.is_none() {
                        *slot = Some(Instant::now());
                    }
                }
                Some((chunk, (chunks, true, first_chunk_at, speech_end_at)))
            } else {
                sleep(Duration::from_millis(100)).await;
                if let Ok(mut slot) = speech_end_at.lock() {
                    if slot.is_none() {
                        *slot = Some(Instant::now());
                    }
                }
                None
            }
        },
    ))
}

fn ms_between(start: Option<Instant>, end: Option<Instant>) -> Option<f64> {
    let start = start?;
    let end = end?;
    Some(end.duration_since(start).as_secs_f64() * 1000.0)
}

fn p50(values: &mut [f64]) -> f64 {
    values.sort_by(|a, b| a.total_cmp(b));
    if values.is_empty() {
        return 0.0;
    }
    values.get(values.len() / 2).copied().unwrap_or(0.0)
}

#[tokio::test]
#[ignore = "requires SARVAM_API_KEY env, network access and local T-026 PCM fixtures"]
async fn replays_fixture_suite_with_stage_timings() {
    let Ok(config) = AsrSettings::from_env() else {
        return;
    };
    let clips = load_clips();
    assert!(
        !clips.is_empty(),
        "no PCM fixtures found under .fixtures/benchmarks/t026/audio16k"
    );
    let fixtures = load_fixtures();
    let client = AsrClient::new(config);

    let mut first_partial_ms = Vec::new();
    let mut final_after_speech_ms = Vec::new();
    let mut line = String::new();
    let mut failures = Vec::new();

    for clip in clips {
        let first_chunk_at = Arc::new(Mutex::new(None::<Instant>));
        let speech_end_at = Arc::new(Mutex::new(None::<Instant>));
        let audio = paced_stream(
            clip.chunks.clone(),
            first_chunk_at.clone(),
            speech_end_at.clone(),
        );
        let stream = timeout(Duration::from_secs(15), client.stream(audio)).await;
        let stream = match stream {
            Ok(Ok(stream)) => stream,
            Ok(Err(err)) => {
                failures.push(format!("{}: connect {err:?}", clip.name));
                continue;
            }
            Err(_) => {
                failures.push(format!("{}: connect timeout", clip.name));
                continue;
            }
        };
        let mut stream = stream;
        let mut first_partial_at: Option<Instant> = None;
        let mut final_at: Option<Instant> = None;
        let mut partials = 0usize;
        let mut final_text = String::new();
        let mut error: Option<String> = None;
        loop {
            let next = timeout(Duration::from_secs(15), stream.next()).await;
            match next {
                Ok(Some(Ok(Event::Partial { .. }))) => {
                    partials += 1;
                    if first_partial_at.is_none() {
                        first_partial_at = Some(Instant::now());
                    }
                }
                Ok(Some(Ok(Event::Final { text }))) => {
                    final_at = Some(Instant::now());
                    if !final_text.is_empty() {
                        final_text.push(' ');
                    }
                    final_text.push_str(&text);
                }
                Ok(Some(Err(err))) => {
                    error = Some(format!("{err:?}"));
                    break;
                }
                Ok(None) => break,
                Err(_) => {
                    error = Some("event timeout".to_owned());
                    break;
                }
            }
        }
        if let Some(err) = error {
            failures.push(format!("{}: {err}", clip.name));
            continue;
        }
        assert!(
            !final_text.trim().is_empty(),
            "{} produced empty transcript",
            clip.name
        );
        let first_ms = ms_between(
            first_chunk_at.lock().ok().and_then(|slot| *slot),
            first_partial_at,
        );
        let final_ms = ms_between(speech_end_at.lock().ok().and_then(|slot| *slot), final_at);
        if let Some(value) = first_ms {
            first_partial_ms.push(value);
        }
        if let Some(value) = final_ms {
            final_after_speech_ms.push(value);
        }
        let reference = fixtures
            .iter()
            .find(|(id, _)| *id == clip.id)
            .map(|(_, text)| text.as_str())
            .unwrap_or("");
        let _ = writeln!(
            line,
            "  clip={} first_partial_ms={} final_ms={} partials={partials} chars={} transcript={}",
            clip.name,
            first_ms.map_or_else(|| "none".to_owned(), |v| format!("{v:.1}")),
            final_ms.map_or_else(|| "none".to_owned(), |v| format!("{v:.1}")),
            final_text.chars().count(),
            final_text
        );
        let _ = writeln!(line, "    ref={reference}");
    }

    let first_p50 = p50(&mut first_partial_ms);
    let final_p50 = p50(&mut final_after_speech_ms);
    assert!(failures.is_empty(), "fixture replay failures: {failures:?}");
    let _ = writeln!(
        std::io::stderr().lock(),
        "live_asr_fixture_timing: clips={} first_partial_ms_p50={first_p50:.1} final_after_speech_ms_p50={final_p50:.1} sample_rate={SAMPLE_RATE_HZ}\n{line}",
        first_partial_ms.len()
    );
}
