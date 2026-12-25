//! latency-harness — stage timers and p50/p95 report for the voice pipeline (T-032).
//!
//! Usage:
//! `cargo run --bin latency-harness -- [--suite full|barge-in|silence|fixtures] [--report out.md] [--fixtures DIR] [--synthetic] [--synthetic-clips N] [--asr-ms N] [--llm-ms N] [--tts-ms N]`
//!
//! Runs the real VAD, pipelining, TTS pump, barge-in flush and silence
//! detector with deterministic in-process provider doubles; no network or API
//! keys are used. `--report` writes the markdown report (also printed).

use std::io::Write as _;
use std::path::PathBuf;

use gateway::harness::{self, Settings, Suite};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut settings = Settings::default();
    let mut report_path: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--suite" => {
                let Some(value) = args.next() else {
                    return Err("--suite requires a value".into());
                };
                let Some(suite) = Suite::parse(&value) else {
                    return Err(format!("unknown suite: {value}").into());
                };
                settings.suite = suite;
            }
            "--report" => {
                let Some(value) = args.next() else {
                    return Err("--report requires a path".into());
                };
                report_path = Some(PathBuf::from(value));
            }
            "--fixtures" => {
                let Some(value) = args.next() else {
                    return Err("--fixtures requires a directory".into());
                };
                settings.fixtures_dir = Some(PathBuf::from(value));
            }
            "--synthetic" => {
                settings.synthetic_only = true;
            }
            "--synthetic-clips" => {
                let Some(value) = args.next() else {
                    return Err("--synthetic-clips requires a number".into());
                };
                settings.synthetic_clips = value.parse::<usize>()?;
            }
            "--asr-ms" => {
                let Some(value) = args.next() else {
                    return Err("--asr-ms requires a number".into());
                };
                settings.profile.asr_final_ms = value.parse::<u64>()?;
            }
            "--llm-ms" => {
                let Some(value) = args.next() else {
                    return Err("--llm-ms requires a number".into());
                };
                settings.profile.llm_first_token_ms = value.parse::<u64>()?;
            }
            "--tts-ms" => {
                let Some(value) = args.next() else {
                    return Err("--tts-ms requires a number".into());
                };
                settings.profile.tts_first_byte_ms = value.parse::<u64>()?;
            }
            "--help" | "-h" => {
                let mut out = std::io::stdout().lock();
                writeln!(
                    out,
                    "usage: latency-harness [--suite full|barge-in|silence|fixtures] [--report out.md] [--fixtures DIR] [--synthetic] [--synthetic-clips N] [--asr-ms N] [--llm-ms N] [--tts-ms N]"
                )?;
                return Ok(());
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }
    let outcome = harness::run(&settings).await?;
    let report = outcome.render();
    if let Some(path) = report_path {
        std::fs::write(&path, &report)?;
    }
    let mut out = std::io::stdout().lock();
    write!(out, "{report}")?;
    Ok(())
}
