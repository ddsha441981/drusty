//! Scrubber corpus + latency benchmark (T-035). Every Hinglish/English fixture
//! must come out with zero raw 10-digit sequences and zero raw fixture
//! numbers; the owner's number is masked wherever it appears; the regex path
//! p95 must stay under the 20 ms budget and logs its latency line.

use std::io::Write;
use std::time::Instant;

use pii_guard::Scrubber;

const OWNER: &str = "+919876543210";

struct Fixture {
    text: &'static str,
    raw_numbers: &'static [&'static str],
}

const CORPUS: &[Fixture] = &[
    Fixture {
        text: "Mera number 9876543210 hai, kal call karna.",
        raw_numbers: &["9876543210"],
    },
    Fixture {
        text: "Call me on +91 98765 43210 after 5 pm.",
        raw_numbers: &["98765 43210"],
    },
    Fixture {
        text: "Aap 98765-43210 pe reach kar sakte ho.",
        raw_numbers: &["98765-43210"],
    },
    Fixture {
        text: "Number hai 98765.43210 ya 9123456789.",
        raw_numbers: &["98765.43210", "9123456789"],
    },
    Fixture {
        text: "WhatsApp pe 09876543210 se message kiya.",
        raw_numbers: &["09876543210"],
    },
    Fixture {
        text: "Owner ka number +91-9876543210 hai, isko kabhi share mat karna.",
        raw_numbers: &["9876543210"],
    },
    Fixture {
        text: "Sir ji 87654 32109 par ring kijiye.",
        raw_numbers: &["87654 32109"],
    },
    Fixture {
        text: "Do numbers hain: 9988776655 aur 7766554433.",
        raw_numbers: &["9988776655", "7766554433"],
    },
    Fixture {
        text: "Mera number likh lo: 98765 43210, office: 022-12345678.",
        raw_numbers: &["98765 43210", "022-12345678"],
    },
    Fixture {
        text: "Call 9876543210, repeat 9876543210.",
        raw_numbers: &["9876543210"],
    },
    Fixture {
        text: "Email me at test@example.com, phone 91234 56789.",
        raw_numbers: &["91234 56789"],
    },
    Fixture {
        text: "Nahi, 12345 sirf OTP hai, phone mat samjho.",
        raw_numbers: &[],
    },
    Fixture {
        text: "iPhone 15 ka price 79999 hai, number 7012345678 pe baat karte hain.",
        raw_numbers: &["7012345678"],
    },
    Fixture {
        text: "Owner: 919876543210 / 98765 43210 dono pe try karo.",
        raw_numbers: &["919876543210", "98765 43210"],
    },
];

fn max_digit_run(text: &str) -> usize {
    let mut max = 0usize;
    let mut run = 0usize;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            run += 1;
            max = max.max(run);
        } else {
            run = 0;
        }
    }
    max
}

#[test]
fn corpus_fixtures_are_fully_masked_and_owner_number_never_survives() {
    let scrubber = Scrubber::new().with_owner(Some(OWNER));
    for fixture in CORPUS {
        let scrubbed = scrubber.scrub(fixture.text);
        assert!(
            max_digit_run(&scrubbed) < 10,
            "raw 10-digit run survived: {:?} -> {:?}",
            fixture.text,
            scrubbed
        );
        for raw in fixture.raw_numbers {
            assert!(
                !scrubbed.contains(raw),
                "raw number {raw:?} survived: {:?} -> {:?}",
                fixture.text,
                scrubbed
            );
        }
        // Owner's number (any common formatting) must never survive.
        for owner_form in [
            "9876543210",
            "98765 43210",
            "98765-43210",
            "98765.43210",
            "919876543210",
            "91-9876543210",
            "91 98765 43210",
        ] {
            assert!(
                !scrubbed.contains(owner_form),
                "owner number {owner_form:?} survived: {:?} -> {:?}",
                fixture.text,
                scrubbed
            );
        }
        if !fixture.raw_numbers.is_empty() {
            assert!(
                scrubbed.contains("xxxx"),
                "expected masked token in {:?} -> {:?}",
                fixture.text,
                scrubbed
            );
        }
    }
}

#[test]
fn synthetic_mobile_numbers_are_all_masked() {
    let scrubber = Scrubber::new();
    for first in ['6', '7', '8', '9'] {
        for tail in 0..250u32 {
            let number = format!("{first}{tail:09}");
            for variant in [
                number.clone(),
                format!("{first}{} {}", &number[1..6], &number[6..]),
                format!("+91-{first}{}", &number[1..]),
            ] {
                let scrubbed = scrubber.scrub(&format!("number {variant} hai"));
                assert!(
                    max_digit_run(&scrubbed) < 10,
                    "raw survived: {variant} -> {scrubbed}"
                );
                assert!(!scrubbed.contains(&number), "{variant} -> {scrubbed}");
                assert!(scrubbed.contains("xxxx"), "{variant} -> {scrubbed}");
            }
        }
    }
}

#[test]
fn short_digits_are_preserved() {
    let scrubber = Scrubber::new();
    let text = "otp 12345, price 9999, year 2026, 8 digits 12345678";
    assert_eq!(scrubber.scrub(text), text);
}

#[test]
fn regex_path_p95_under_20ms_and_logged() {
    let scrubber = Scrubber::new().with_owner(Some(OWNER));
    // Warm up the compiled regexes.
    for fixture in CORPUS {
        let _ = scrubber.scrub(fixture.text);
    }
    let iterations = 200usize;
    let mut samples: Vec<u128> = Vec::with_capacity(iterations * CORPUS.len());
    for _ in 0..iterations {
        for fixture in CORPUS {
            let start = Instant::now();
            let out = scrubber.scrub(fixture.text);
            let elapsed = start.elapsed();
            assert!(max_digit_run(&out) < 10 || fixture.raw_numbers.is_empty());
            samples.push(elapsed.as_micros());
        }
    }
    samples.sort_unstable();
    let p50 = samples[samples.len() / 2];
    let p95_index = (samples.len() - 1) * 95 / 100;
    let p95 = samples[p95_index];
    let max = samples[samples.len() - 1];
    let _ = writeln!(
        std::io::stderr().lock(),
        "scrubber_regex_latency: fixtures={} iterations={} samples={} p50_us={} p95_us={} max_us={} budget_ms=20",
        CORPUS.len(),
        iterations,
        samples.len(),
        p50,
        p95,
        max
    );
    assert!(p95 < 20_000, "regex scrub p95 {p95}us exceeds 20ms budget");
}
