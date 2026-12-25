//! Deterministic silence fixture replay (T-031).
//!
//! Run with:
//! `cargo test -p gateway --test silence_fixture -- --nocapture`
//! Prints a behavior log: continuous 20 s silence prompts exactly once at
//! 5000 ms; a second scenario confirms caller speech resets and re-arms.

use std::io::Write as _;
use std::time::Duration;

use gateway::config::Config;
use gateway::silence::{Detector, Event, FillerBank};

#[test]
fn replays_scripted_silence_prompts_once() {
    let copy = Config::code_defaults().copy_for(Some("normal"));
    let frame = Duration::from_millis(20);
    let mut lines = Vec::new();

    let mut detector = Detector::from_copy(&copy);
    let mut prompts = Vec::new();
    for tick in 1..=1000u64 {
        if let Some(Event::Prompt(text)) = detector.observe(frame, false) {
            let at_ms = tick * 20;
            prompts.push(at_ms);
            lines.push(format!(
                "silence_fixture: scenario=continuous_silence t_ms={at_ms} event=prompt text={text:?}"
            ));
        }
    }

    let mut rearm = Detector::from_copy(&copy);
    let mut rearm_prompts = Vec::new();
    for tick in 1..=1000u64 {
        let caller_speech = (150..=159).contains(&tick); // 200 ms caller speech around 3000 ms
        if let Some(Event::Prompt(text)) = rearm.observe(frame, caller_speech) {
            let at_ms = tick * 20;
            rearm_prompts.push(at_ms);
            lines.push(format!(
                "silence_fixture: scenario=speech_rearm t_ms={at_ms} event=prompt text={text:?}"
            ));
        }
    }

    let mut bank = FillerBank::from_copy(&copy);
    let filler_one = bank.next_phrase().to_owned();
    let filler_two = bank.next_phrase().to_owned();
    lines.push(format!(
        "silence_fixture: fillers={:?} first={filler_one:?} second={filler_two:?}",
        bank.phrases()
    ));
    lines.push(format!(
        "silence_fixture: continuous_prompts={} rearm_prompted={}",
        prompts.len(),
        rearm.has_prompted()
    ));
    let _ = writeln!(std::io::stderr().lock(), "{}", lines.join("\n"));

    assert_eq!(prompts, vec![5_000]);
    assert_eq!(rearm_prompts, vec![8_180]);
    assert!(rearm.has_prompted());
    assert_ne!(filler_one, filler_two);
}
