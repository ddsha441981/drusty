//! Live Sarvam Bulbul streaming smoke/timing test (T-028) — ignored by default.
//!
//! Run with `SARVAM_API_KEY` exported:
//! `cargo test -p sarvam --features client --test live_tts -- --ignored --nocapture`
//! Uses the three T-025 fixture sentences, warms the connection once, then
//! measures first-chunk and total timings and exercises a hot param change.

use std::fmt::Write as _;
use std::io::Write as _;
use std::time::Duration;

use futures_util::StreamExt;
use ports::tts::{Language, Request, Tts, VoiceParams};
use sarvam::{Config, TtsClient};
use tokio::time::{sleep, timeout, Instant};

const FIXTURES: [(&str, Language, &str, f64); 3] = [
    (
        "नमस्ते, मैं HR से बोल रही हूँ। DevOps role के लिए आपका interview कल शाम 4 बजे fix है।",
        Language::Hinglish,
        "shubh_enhi_ads",
        1.0,
    ),
    (
        "आपका resume मिल गया है, पर notice period और expected CTC एक बार confirm कर दीजिए।",
        Language::Hinglish,
        "shubh_enhi_ads",
        1.0,
    ),
    (
        "Interview दो rounds में होगा, पहला technical और दूसरा manager discussion।",
        Language::Hindi,
        "aayan_hi_conversational",
        1.15,
    ),
];

async fn synth_stats(
    client: &TtsClient,
    text: &str,
    params: &VoiceParams,
) -> Result<(u128, u128, usize, usize), ()> {
    let started = Instant::now();
    let mut stream = client
        .stream(&Request { text, params })
        .await
        .map_err(|_| ())?;
    let mut first_us: Option<u128> = None;
    let mut chunks = 0usize;
    let mut samples = 0usize;
    while let Some(item) = stream.next().await {
        let chunk = item.map_err(|_| ())?;
        if first_us.is_none() {
            first_us = Some(started.elapsed().as_micros());
        }
        chunks += 1;
        samples += chunk.samples().len();
    }
    let total_us = started.elapsed().as_micros();
    Ok((first_us.unwrap_or(0), total_us, chunks, samples))
}

fn format_ms(micros: u128) -> String {
    format!("{}.{:03}", micros / 1000, micros % 1000)
}

fn p50(values: &mut [u128]) -> u128 {
    values.sort_unstable();
    values.get(values.len() / 2).copied().unwrap_or(0)
}

#[tokio::test]
#[ignore = "requires SARVAM_API_KEY env and network access"]
async fn streams_hinglish_sentences_and_applies_param_change() {
    let Ok(config) = Config::from_env() else {
        return;
    };
    let client = TtsClient::new(config);
    let warm_params = VoiceParams::new("shubh_enhi_ads", Language::Hinglish, 1.0);

    // Warm the WS connection; this also validates handshake/auth on real API.
    let warm = timeout(
        Duration::from_secs(20),
        synth_stats(&client, "नमस्ते।", &warm_params),
    )
    .await;
    assert!(
        matches!(warm, Ok(Ok(_))),
        "warm-up synthesis failed: {warm:?}"
    );
    sleep(Duration::from_millis(50)).await;

    let mut first_ms = Vec::new();
    let mut line = String::new();
    for (index, (text, language, voice, rate)) in FIXTURES.into_iter().enumerate() {
        let params = VoiceParams::new(voice, language, rate);
        let stats = timeout(Duration::from_secs(30), synth_stats(&client, text, &params)).await;
        assert!(
            matches!(stats, Ok(Ok(_))),
            "sentence {index} failed: {stats:?}"
        );
        if let Ok(Ok((first_us, total_us, chunks, samples))) = stats {
            assert!(chunks > 0, "sentence {index} produced no chunks");
            assert!(samples > 0, "sentence {index} produced no samples");
            first_ms.push(first_us / 1000);
            let _ = writeln!(
                line,
                "  sentence={index} first_chunk_ms={} total_ms={} chunks={chunks} samples={samples} voice={voice} rate={rate}",
                format_ms(first_us),
                format_ms(total_us)
            );
        }
    }
    let p50_first = p50(&mut first_ms);
    let _ = writeln!(
        std::io::stderr().lock(),
        "live_tts_chunk_timing: warm_p50_first={p50_first}ms sentences=3 sample_rate=8000\n{line}"
    );
}
