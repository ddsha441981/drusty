//! Predictive drain simulation (T-078; AC "no 429 storm in simulation").
//!
//! Three keys behind one provider, each capped at `rpm = 5` (reset midnight
//! UTC). The simulated provider answers 429 if a call ever lands on a key
//! that already served its cap. Calls route through `drain::pick` +
//! `Tracker::record`; once every key is draining/exhausted the simulated
//! router skips the provider instead of sending, so no 429 lands. After the
//! daily reset the keys serve again. Run with `--nocapture` to see the
//! printed selection timeline.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use router::drain::{pick, Config, EventKind, KeyRule, KeyStatus, Pick, Tracker};
use router::vault::MaskedKey;
use uuid::Uuid;

/// Per-key request cap; 80% = 4 calls (drain), 100% = 5 calls (exhausted).
const RPM_CAP: u32 = 5;
/// Tokens reported per simulated call (no tpm cap configured).
const TOKENS_PER_CALL: u64 = 120;
/// 2026-03-10T18:00:00Z.
const T0: u64 = 1_773_165_600;
/// Seconds from T0 (18:00 UTC) to the next 00:00 UTC reset.
const UNTIL_RESET: u64 = 6 * 3_600;

fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

/// Mock provider enforcing the same rpm cap reactively (429 on overflow).
struct SimProvider {
    cap: u32,
    served: HashMap<Uuid, u32>,
    rejected: u32,
}

impl SimProvider {
    fn send(&mut self, key: &MaskedKey) -> bool {
        let count = self.served.entry(key.id).or_insert(0);
        if *count >= self.cap {
            self.rejected += 1;
            return false;
        }
        *count += 1;
        true
    }
}

fn describe(tracker: &Tracker, key_id: Uuid, now: SystemTime) -> String {
    match tracker.status(key_id, now) {
        Some(KeyStatus {
            calls,
            tokens,
            level,
            ..
        }) => format!(
            "calls {calls}/{RPM_CAP} tokens {tokens} level {}",
            level.as_str()
        ),
        None => "status unavailable".to_owned(),
    }
}

#[test]
fn drain_simulation_has_no_429_storm() -> Result<(), Box<dyn std::error::Error>> {
    let provider_id = Uuid::from_u128(7);
    let ids = [
        Uuid::from_u128(101),
        Uuid::from_u128(102),
        Uuid::from_u128(103),
    ];
    let labels = ["key-a", "key-b", "key-c"];
    let keys: Vec<MaskedKey> = ids
        .iter()
        .zip(labels)
        .map(|(id, label)| MaskedKey {
            id: *id,
            tenant_id: Uuid::from_u128(1),
            provider_id,
            label: label.to_owned(),
            masked: "****1111".to_owned(),
            enabled: true,
        })
        .collect();
    let rule = KeyRule {
        rpm: RPM_CAP,
        tpm: 0,
        hour: 0,
        tz: "UTC".to_owned(),
    };
    let tracker = Tracker::new(Config {
        default: KeyRule::default(),
        keys: ids.iter().map(|id| (*id, rule.clone())).collect(),
    })?;
    let mut provider = SimProvider {
        cap: RPM_CAP,
        served: HashMap::new(),
        rejected: 0,
    };
    let mut timeline: Vec<String> = Vec::new();
    let mut now = at(T0);
    let mut served = 0u32;
    let mut skipped = 0u32;

    // 16 calls: 12 fit (3 keys x 4 calls up to the 80% drain line), the next
    // 4 find every key draining and are skipped — never sent, never 429.
    for call in 1..=16u32 {
        match pick(&keys, provider_id, &tracker, now) {
            Pick::Key(key) => {
                let accepted = provider.send(key);
                assert!(accepted, "drain-aware pick landed on an exhausted key");
                let level = tracker.record(key.id, TOKENS_PER_CALL, now);
                served += 1;
                timeline.push(format!(
                    "call {call:02} -> {} ({}) [recorded {}]",
                    key.label,
                    describe(&tracker, key.id, now),
                    level.as_str()
                ));
            }
            Pick::AllDraining => {
                skipped += 1;
                timeline.push(format!(
                    "call {call:02} -> skipped (all keys draining; no request sent)"
                ));
            }
            Pick::Keyless => return Err("simulation keys vanished".into()),
        }
    }
    assert_eq!(served, 12, "each key serves up to the 80% drain line");
    assert_eq!(skipped, 4, "drained keys never receive a request");
    assert_eq!(provider.rejected, 0, "reactive 429 storm would happen here");

    // Daily quota reset: advance past 00:00 UTC and sweep.
    now = at(T0 + UNTIL_RESET + 300);
    let rolled = tracker.reset_due(now);
    assert_eq!(
        rolled.len(),
        3,
        "scheduler sweep re-enables every drained key"
    );
    provider.served.clear();
    timeline.push(format!(
        "reset sweep +06:05 UTC -> {} keys re-enabled",
        rolled.len()
    ));

    // Three more calls fit after the reset.
    for call in 17..=19u32 {
        match pick(&keys, provider_id, &tracker, now) {
            Pick::Key(key) => {
                let accepted = provider.send(key);
                assert!(accepted, "post-reset call hit an exhausted key");
                let level = tracker.record(key.id, TOKENS_PER_CALL, now);
                served += 1;
                timeline.push(format!(
                    "call {call:02} -> {} ({}) [recorded {}]",
                    key.label,
                    describe(&tracker, key.id, now),
                    level.as_str()
                ));
            }
            other => return Err(format!("expected healthy key after reset, got {other:?}").into()),
        }
    }
    assert_eq!(served, 15);
    assert_eq!(provider.rejected, 0);

    // Drain/reset events were logged for every key.
    let events = tracker.events();
    let drain_events = events
        .iter()
        .filter(|event| event.kind == EventKind::DrainStarted)
        .count();
    let reset_events = events
        .iter()
        .filter(|event| event.kind == EventKind::Reset)
        .count();
    assert_eq!(drain_events, 3, "three keys reached the 80% drain line");
    assert_eq!(reset_events, 3, "three keys rolled over at reset");

    let mut text = String::from("drain simulation timeline (rpm cap 5/key):\n");
    for line in &timeline {
        let _ = writeln!(text, "  {line}");
    }
    let _ = writeln!(
        text,
        "served={served} skipped={skipped} provider_429s={}",
        provider.rejected
    );
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(text.as_bytes());
    let _ = stdout.flush();
    assert_eq!(provider.rejected, 0, "no 429 storm in simulation");
    Ok(())
}
