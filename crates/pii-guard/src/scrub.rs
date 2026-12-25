//! Outbound scrubber (T-035; ADR-015): masks raw phone numbers in LLM-bound,
//! logged and stored text before they leave the action layer.
//!
//! Regex pass handles contiguous 10+ digit sequences, IN mobile numbers and
//! written variants (spaces, dashes, dots, `+91` / `0` prefixes); the owner's
//! own number is masked via a separator-tolerant literal pattern. An optional
//! cheap-model pass (`ResidueScan`, wired to the Classify route via
//! [`BrainResidueScanner`]) is gated by `with_model_scan(true)` and only runs
//! on low-confidence lines (spoken digit words or partial digit runs).

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use futures_util::StreamExt;
use regex::{Captures, Regex};

use ports::{Brain, BrainError, BrainRequest, ChatMessage, Role};

/// Candidate phone-number pattern: optional `+`/prefix digits, then 10+ ASCII
/// digits with optional single separators (space, tab, `.`, `-`) between them.
const PHONE_PATTERN: &str = r"(?:\+?[0-9]{1,4}[ \t.-]?)?[0-9](?:[ \t.-]?[0-9]){9,}";

/// System prompt for the optional Classify-route spoken-number scan.
const SCAN_PROMPT: &str = "Rewrite the single line so every spoken-out or partially \
formatted phone number becomes [MASKED]. Keep all other words unchanged. Output only the \
rewritten line.";

/// Spoken digit words (English + Hindi transliteration) used by the heuristic.
const DIGIT_WORDS: &[&str] = &[
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "oh", "shunya",
    "ek", "do", "teen", "char", "chaar", "paanch", "panch", "chhe", "che", "chhah", "saat", "aath",
    "nau", "das",
];

pub(crate) fn phone_regex() -> Option<&'static Regex> {
    static PHONE: OnceLock<Option<Regex>> = OnceLock::new();
    PHONE
        .get_or_init(|| Regex::new(PHONE_PATTERN).ok())
        .as_ref()
}

fn owner_regex(owner: &str) -> Option<Regex> {
    let digits: String = owner.chars().filter(char::is_ascii_digit).collect();
    if digits.len() < 10 {
        return None;
    }
    let separated = |slice: &str| -> String {
        slice
            .chars()
            .map(|digit| regex::escape(digit.encode_utf8(&mut [0u8; 4])))
            .collect::<Vec<_>>()
            .join("[ \t.-]?")
    };
    let full = format!("\\+?{}", separated(&digits));
    let pattern = if digits.len() > 10 {
        let tail = &digits[digits.len() - 10..];
        format!("(?:{full}|{})", separated(tail))
    } else {
        full
    };
    Regex::new(&pattern).ok()
}

fn digits_of(text: &str) -> String {
    text.chars().filter(char::is_ascii_digit).collect()
}

/// Masks a digit run: keeps the first two and last four digits, x-fills the
/// middle (`9876543210` → `98xxxx3210`). Runs shorter than 10 digits → `****`.
fn mask_digits(digits: &str) -> String {
    let len = digits.len();
    if len < 10 {
        return "****".to_owned();
    }
    let mut out = String::with_capacity(len);
    out.extend(digits.chars().take(2));
    out.push_str(&"x".repeat(len - 6));
    out.extend(digits.chars().skip(len - 4));
    out
}

fn mask_match(matched: &str) -> String {
    mask_digits(&digits_of(matched))
}

fn fallback_scrub(text: &str) -> String {
    // Fail-safe used only if the static regex failed to compile (impossible in
    // practice): old digit-run masker masking any run of 10+ ASCII digits.
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            run.push(ch);
        } else {
            if !run.is_empty() {
                out.push_str(&mask_digits(&run));
                run.clear();
            }
            out.push(ch);
        }
    }
    if !run.is_empty() {
        out.push_str(&mask_digits(&run));
    }
    out
}

/// Optional cheap-model hook for spoken-number residue on low-confidence
/// lines. The gateway/router wires a Classify-route `Brain` through
/// [`BrainResidueScanner`]; tests use a fake implementation.
#[async_trait]
pub trait ResidueScan: Send + Sync {
    /// Rewrites the line with spoken/formatted number residue masked.
    async fn scan_line(&self, line: &str) -> Result<String, BrainError>;
}

/// [`ResidueScan`] backed by a `ports::Brain` (Classify route model).
pub struct BrainResidueScanner {
    brain: Arc<dyn Brain>,
    model: String,
}

impl BrainResidueScanner {
    /// Creates a scanner calling `model` through the given brain.
    pub fn new(brain: Arc<dyn Brain>, model: impl Into<String>) -> Self {
        Self {
            brain,
            model: model.into(),
        }
    }
}

#[async_trait]
impl ResidueScan for BrainResidueScanner {
    async fn scan_line(&self, line: &str) -> Result<String, BrainError> {
        let messages = [
            ChatMessage {
                role: Role::System,
                content: SCAN_PROMPT,
            },
            ChatMessage {
                role: Role::User,
                content: line,
            },
        ];
        let request = BrainRequest {
            model: &self.model,
            temperature: Some(0.0),
            messages: &messages,
        };
        let mut stream = self.brain.stream(&request).await?;
        let mut out = String::new();
        while let Some(item) = stream.next().await {
            let chunk = item?;
            if out.len() < 4096 {
                out.push_str(&chunk.text);
            }
        }
        let trimmed = out.trim();
        if trimmed.is_empty() {
            return Ok(line.to_owned());
        }
        Ok(trimmed.to_owned())
    }
}

/// True when a line likely carries spoken or partially formatted number
/// residue: ≥4 spoken digit words, or a contiguous digit run of 6+ digits.
///
/// ponytail: word-count heuristic; replace with classifier confidence when the
/// T-043 speech classifier lands.
pub fn is_low_confidence(line: &str) -> bool {
    let mut digit_words = 0usize;
    let mut digit_run = 0usize;
    let mut word = String::new();
    for ch in line.chars() {
        if ch.is_ascii_alphabetic() {
            word.push(ch.to_ascii_lowercase());
        } else {
            if !word.is_empty() {
                if DIGIT_WORDS.contains(&word.as_str()) {
                    digit_words += 1;
                }
                word.clear();
            }
        }
        if ch.is_ascii_digit() {
            digit_run += 1;
            if digit_run >= 6 {
                return true;
            }
        } else {
            digit_run = 0;
        }
    }
    if !word.is_empty() && DIGIT_WORDS.contains(&word.as_str()) {
        digit_words += 1;
    }
    digit_words >= 4
}

/// Regex-based phone-number scrubber with optional owner self-number masking
/// and an opt-in model-scan pass.
#[derive(Clone)]
pub struct Scrubber {
    phone: Option<Regex>,
    owner: Option<Regex>,
    model_scan: bool,
}

impl Default for Scrubber {
    fn default() -> Self {
        Self::new()
    }
}

impl Scrubber {
    /// Creates a scrubber with the regex pass only (model scan disabled).
    pub fn new() -> Self {
        Self {
            phone: phone_regex().cloned(),
            owner: None,
            model_scan: false,
        }
    }

    /// Masks the owner's own number as well (separator- and prefix-tolerant).
    pub fn with_owner(mut self, owner: Option<&str>) -> Self {
        self.owner = owner.and_then(owner_regex);
        self
    }

    /// Enables or disables the optional cheap-model pass in
    /// [`Scrubber::scrub_with_scan`].
    pub fn with_model_scan(mut self, enabled: bool) -> Self {
        self.model_scan = enabled;
        self
    }

    /// Synchronous regex path (< 20 ms p95): owner pattern first, then all
    /// phone-number candidates. No raw sequence survives the output.
    pub fn scrub(&self, text: &str) -> String {
        let after_owner = match &self.owner {
            Some(re) => re
                .replace_all(text, |caps: &Captures<'_>| mask_match(&caps[0]))
                .into_owned(),
            None => text.to_owned(),
        };
        match &self.phone {
            Some(re) => re
                .replace_all(&after_owner, |caps: &Captures<'_>| mask_match(&caps[0]))
                .into_owned(),
            None => fallback_scrub(&after_owner),
        }
    }

    /// Async variant: when model scan is enabled, low-confidence lines go
    /// through `scanner` after the regex pass; scanner failures keep the
    /// regex-scrubbed line, and scanner output is regex-scrubbed again.
    pub async fn scrub_with_scan(&self, text: &str, scanner: &dyn ResidueScan) -> String {
        if !self.model_scan {
            return self.scrub(text);
        }
        let mut out = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            let (body, newline) = match line.strip_suffix('\n') {
                Some(body) => (body, "\n"),
                None => (line, ""),
            };
            let scrubbed = self.scrub(body);
            let final_line = if is_low_confidence(&scrubbed) {
                match scanner.scan_line(&scrubbed).await {
                    Ok(rewritten) => self.scrub(&rewritten),
                    Err(err) => {
                        tracing::warn!(
                            %err,
                            event = "scrub_model_scan_failed",
                            "model scan failed; keeping regex-scrubbed line"
                        );
                        scrubbed
                    }
                }
            } else {
                scrubbed
            };
            out.push_str(&final_line);
            out.push_str(newline);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use ports::TokenStream;

    use super::*;

    #[test]
    fn masks_ten_digit_number_as_two_four_x_four() {
        assert_eq!(
            Scrubber::new().scrub("call 9876543210 now"),
            "call 98xxxx3210 now"
        );
        assert_eq!(
            Scrubber::new().scrub("+91 9123456789 and 7766554433."),
            "91xxxxxx6789 and 77xxxx4433."
        );
    }

    #[test]
    fn masks_written_variants_and_keeps_short_digits() {
        let scrubber = Scrubber::new();
        assert_eq!(scrubber.scrub("98765 43210"), "98xxxx3210");
        assert_eq!(scrubber.scrub("98765-43210"), "98xxxx3210");
        assert_eq!(scrubber.scrub("98765.43210"), "98xxxx3210");
        assert_eq!(scrubber.scrub("+91-98765-43210"), "91xxxxxx3210");
        assert_eq!(scrubber.scrub("09876543210"), "09xxxxx3210");
        assert_eq!(
            scrubber.scrub("otp 12345 price 9999"),
            "otp 12345 price 9999"
        );
        assert_eq!(scrubber.scrub("no digits here"), "no digits here");
    }

    #[test]
    fn scrubbed_text_never_contains_the_original_run() {
        let raw = "9876543210";
        let out = Scrubber::new().scrub(&format!("number {raw} please"));
        assert!(!out.contains(raw));
        assert!(out.contains("98xxxx3210"));
    }

    #[test]
    fn owner_number_is_masked_in_every_format() {
        let scrubber = Scrubber::new().with_owner(Some("+919876543210"));
        for variant in [
            "9876543210",
            "98765 43210",
            "98765-43210",
            "+91 98765 43210",
            "+91-9876543210",
            "919876543210",
        ] {
            let out = scrubber.scrub(&format!("owner {variant} end"));
            assert!(out.contains("98xxxx3210") || out.contains("91xxxxxx3210"));
            assert!(
                !out.contains("9876543210"),
                "raw leaked for {variant}: {out}"
            );
            assert!(!out.contains("98765 43210"), "written leaked: {out}");
        }
        // Non-owner numbers still masked by the regex pass.
        assert_eq!(scrubber.scrub("8765432109"), "87xxxx2109");
    }

    #[test]
    fn low_confidence_heuristic_flags_spoken_digits_and_partial_runs() {
        assert!(is_low_confidence(
            "nine eight seven six five four three two one zero"
        ));
        assert!(is_low_confidence(
            "mera number nau aath saat chhe paanch char"
        ));
        assert!(is_low_confidence("code 987654 hai"));
        assert!(!is_low_confidence("mujhe ek minute do"));
        assert!(!is_low_confidence("Hello, kaise ho?"));
        assert!(!is_low_confidence("price 1234 rupees"));
    }

    struct CountingScanner {
        calls: Arc<AtomicUsize>,
        reply: Result<&'static str, BrainError>,
    }

    #[async_trait]
    impl ResidueScan for CountingScanner {
        async fn scan_line(&self, _line: &str) -> Result<String, BrainError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.reply.clone().map(str::to_owned)
        }
    }

    #[tokio::test]
    async fn model_scan_flag_off_skips_scanner() {
        let calls = Arc::new(AtomicUsize::new(0));
        let scanner = CountingScanner {
            calls: Arc::clone(&calls),
            reply: Ok("should not be used"),
        };
        let scrubber = Scrubber::new();
        let text = "nine eight seven six five four three two one zero";
        let out = scrubber.scrub_with_scan(text, &scanner).await;
        assert_eq!(out, text);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn model_scan_rewrites_only_low_confidence_lines_and_rescrubs() {
        let calls = Arc::new(AtomicUsize::new(0));
        let scanner = CountingScanner {
            calls: Arc::clone(&calls),
            reply: Ok("call [MASKED] now"),
        };
        let scrubber = Scrubber::new().with_model_scan(true);
        let text =
            "Hello there.\nnine eight seven six five four three two one zero\nnumber 9876543210";
        let out = scrubber.scrub_with_scan(text, &scanner).await;
        assert_eq!(out, "Hello there.\ncall [MASKED] now\nnumber 98xxxx3210");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // No raw 10-digit run survives anywhere.
        assert!(!out.contains("9876543210"));
    }

    #[tokio::test]
    async fn failing_model_scan_keeps_regex_scrubbed_line() {
        let calls = Arc::new(AtomicUsize::new(0));
        let scanner = CountingScanner {
            calls: Arc::clone(&calls),
            reply: Err(BrainError::ServerError),
        };
        let scrubber = Scrubber::new().with_model_scan(true);
        let line = "nine eight seven six five four three two one zero 9876543210";
        let out = scrubber.scrub_with_scan(line, &scanner).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(out.contains("98xxxx3210"), "out: {out}");
        assert!(!out.contains("9876543210"), "out: {out}");
    }

    struct FakeBrain {
        reply: Vec<&'static str>,
    }

    #[async_trait]
    impl Brain for FakeBrain {
        async fn stream(&self, _req: &BrainRequest<'_>) -> Result<TokenStream, BrainError> {
            let chunks: Vec<Result<ports::TokenChunk, BrainError>> = self
                .reply
                .iter()
                .map(|text| {
                    Ok(ports::TokenChunk {
                        text: (*text).to_owned(),
                    })
                })
                .collect();
            Ok(Box::pin(futures_util::stream::iter(chunks)))
        }
    }

    #[tokio::test]
    async fn brain_residue_scanner_collects_stream_and_handles_empty() {
        let brain = Arc::new(FakeBrain {
            reply: vec!["call ", "98xxxx3210"],
        });
        let scanner = BrainResidueScanner::new(brain, "qwen/qwen3.7-flash");
        let out = scanner.scan_line("nine eight seven").await;
        assert_eq!(out, Ok("call 98xxxx3210".to_owned()));

        let empty = Arc::new(FakeBrain { reply: vec![] });
        let scanner = BrainResidueScanner::new(empty, "qwen/qwen3.7-flash");
        assert_eq!(
            scanner.scan_line("line stays").await,
            Ok("line stays".to_owned())
        );
    }
}
