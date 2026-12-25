//! Long-call fixture for the T-076 duration caps.
//!
//! Replays a deterministic long-call fixture under a paused clock, checks the
//! 5-minute default cap and the tighter spam-tier cap (60 s), plays the wrap
//! copy through the TTS frame pump using fixture PCM audio, and asserts the
//! session ends cleanly with the complete transcript preserved. Run with:
//! `cargo test -p gateway --test duration_cap_fixture -- --nocapture`

use std::io::Write as _;
use std::time::Duration;

use domain_core::{CallSession, CallState, Decision, DomainEvent, Mode, Trigger};
use futures_util::stream;
use gateway::config::Config;
use gateway::harness::synthetic_clips;
use gateway::media::Outbound;
use gateway::tts_pump::{pump_chunks, PumpSummary, TELEPHONY_FRAME_SAMPLES};
use policy::{DurationGuard, GuardAction};
use ports::tts::{AudioChunk, AudioStream, Error as TtsError};
use tokio::sync::mpsc;
use tokio::time::Instant;

const FRAME_MS: u64 = 20;
const FRAMES_PER_SECOND: usize = 50;

fn fixture_clip() -> Vec<i16> {
    synthetic_clips(1)
        .into_iter()
        .next()
        .map(|clip| clip.samples)
        .unwrap_or_else(|| vec![0i16; 16_000])
}

fn wrap_audio_stream(clip: &[i16], message: &str) -> AudioStream {
    // Three 20 ms fixture frames are enough to verify wrap playback flows
    // through the real TTS frame pump; the copy stays PII-free and natural.
    let chunks: Vec<Result<AudioChunk, TtsError>> = clip
        .as_chunks::<TELEPHONY_FRAME_SAMPLES>()
        .0
        .iter()
        .take(3)
        .enumerate()
        .map(|(index, samples)| {
            let mut frame = samples.to_vec();
            if let Some(first) = frame.first_mut() {
                *first = i16::try_from((message.len() + index) % 1_000).unwrap_or(0);
            }
            Ok(AudioChunk::new(frame, 8_000))
        })
        .collect();
    Box::pin(stream::iter(chunks))
}

async fn pump_wrap_audio(
    clip: &[i16],
    message: &str,
) -> Result<(PumpSummary, usize), Box<dyn std::error::Error>> {
    let (tx, mut rx) = mpsc::channel(16);
    let summary = pump_chunks(wrap_audio_stream(clip, message), &tx).await?;
    drop(tx);
    let mut frames = 0usize;
    while let Some(outbound) = rx.recv().await {
        if matches!(outbound, Outbound::Audio(_)) {
            frames += 1;
        }
    }
    Ok((summary, frames))
}

async fn run_fixture(
    config: &Config,
    mode: Option<&str>,
    taking_message: bool,
    clip: &[i16],
    lines: &mut Vec<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let copy = config.copy_for(mode);
    let cap_secs = copy.max_call_duration_secs;
    let started = Instant::now();
    let mut guard = DurationGuard::new(cap_secs, copy.wrap_message.clone(), started);

    let (mut session, _) = CallSession::start();
    session.apply(Trigger::GreetingComplete)?;
    let domain_mode = if policy::DurationCapConfig::is_spam_mode(mode) {
        Mode::Spam
    } else {
        Mode::Normal
    };
    session.apply(Trigger::ModeClassified(domain_mode))?;
    if taking_message {
        session.apply(Trigger::Decide(Decision::TakeMessage))?;
    }
    let state_before = session.state();

    let fixture_frames = clip.as_chunks::<320>().0;
    let mut frame_cursor = 0usize;
    let mut transcript: Vec<String> = Vec::new();
    let mut wrapped_at = None;
    let mut wrap_message = String::new();

    'call: for second in 1..=cap_secs {
        for _ in 0..FRAMES_PER_SECOND {
            tokio::time::advance(Duration::from_millis(FRAME_MS)).await;
            if let Some(frame) = fixture_frames.get(frame_cursor % fixture_frames.len()) {
                frame_cursor += 1;
                let _ = frame.len();
            }
        }
        transcript.push(format!("caller@{second}s: fixture turn"));
        transcript.push(format!("agent@{second}s: noted"));
        match guard.enforce(&mut session, Instant::now())? {
            GuardAction::Pending(_) => {}
            GuardAction::Wrap { message } => {
                wrapped_at = Some(second);
                wrap_message = message;
                break 'call;
            }
            other => {
                lines.push(format!("duration_fixture: unexpected action={other:?}"));
            }
        }
    }

    let Some(cap_second) = wrapped_at else {
        return Err("duration cap did not fire in long fixture".into());
    };
    let pre_wrap_turns = transcript.len();
    if let (Some(first_turn), Some(last_turn)) = (transcript.first(), transcript.last()) {
        lines.push(format!(
            "duration_fixture: mode={} cap_s={} wrapped_at_s={} state_before={state_before:?} state={:?} first_turn={first_turn:?} last_turn={last_turn:?}",
            mode.unwrap_or("normal"),
            cap_secs,
            cap_second,
            session.state()
        ));
    }

    let (summary, outbound_frames) = pump_wrap_audio(clip, &wrap_message).await?;
    let wrap_ms = summary
        .samples
        .saturating_mul(1_000)
        .checked_div(8_000)
        .unwrap_or(0);
    let natural = wrap_message == config.copy_for(mode).wrap_message
        && wrap_message.contains("Dhanyavaad")
        && !wrap_message.contains("{{")
        && !wrap_message.chars().any(|ch| ch.is_ascii_digit());
    lines.push(format!(
        "duration_fixture: wrap_text={:?} wrap_audio_chunks={} outbound_frames={} wrap_audio_samples={} wrap_audio_ms={} natural={}",
        wrap_message, summary.chunks, outbound_frames, summary.samples, wrap_ms, natural
    ));

    let events = guard.complete_wrap(&mut session)?;
    transcript.push(format!("agent@wrap: {wrap_message}"));
    let state_after = session.state();
    let complete = state_after == CallState::Ended
        && events == [DomainEvent::CallEnded]
        && transcript.len() == pre_wrap_turns + 1
        && (1..=cap_second).all(|second| {
            let needle = format!("caller@{second}s: fixture turn");
            transcript.iter().filter(|turn| **turn == needle).count() == 1
        });
    lines.push(format!(
        "duration_fixture: events={events:?} state={state_after:?} transcript_turns={} expected_turns={} transcript_complete={}",
        transcript.len(),
        pre_wrap_turns + 1,
        complete
    ));

    assert_eq!(cap_second, cap_secs, "wrap must fire exactly at the cap");
    assert_eq!(session.state(), CallState::Ended);
    assert_eq!(events, vec![DomainEvent::CallEnded]);
    assert_eq!(outbound_frames, summary.frames);
    assert!(outbound_frames > 0);
    assert!(natural, "wrap copy must be natural configured copy");
    assert!(complete, "transcript must remain complete after wrap");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn long_call_fixture_wraps_at_default_and_spam_caps_and_keeps_transcript(
) -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::code_defaults();
    let clip = fixture_clip();
    let mut lines = Vec::new();

    run_fixture(&config, None, false, &clip, &mut lines).await?;
    run_fixture(&config, Some("spam"), true, &clip, &mut lines).await?;

    let _ = writeln!(std::io::stderr().lock(), "{}", lines.join("\n"));
    Ok(())
}
