//! Caller-silence handler and filler phrase bank (T-031).
//!
//! [`Detector`] is a deterministic, frame-driven state machine: it
//! accumulates caller silence and emits one gentle [`Event::Prompt`]
//! per silence episode (5 s by default, configurable). Caller speech resets
//! and re-arms it; agent speech resets pending silence without re-arming an
//! already-emitted prompt. [`FillerBank`] rotates configured Hinglish phrases
//! across swap/gap fillers (T-023).

use std::time::Duration;

use crate::config::{CopyDeck, DEFAULT_FILLERS};

/// Event emitted by [`Detector`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Speak this gentle prompt once for the current silence episode.
    Prompt(String),
}

/// Frame-driven caller-silence detector with once-only prompting (T-031).
#[derive(Debug, Clone)]
pub struct Detector {
    threshold: Duration,
    prompt: String,
    silent: Duration,
    prompted: bool,
}

impl Detector {
    /// Creates a detector with `threshold_secs` (0 disables prompting) and
    /// the gentle prompt text.
    pub fn new(threshold_secs: u64, prompt: impl Into<String>) -> Self {
        Self {
            threshold: Duration::from_secs(threshold_secs),
            prompt: prompt.into(),
            silent: Duration::ZERO,
            prompted: false,
        }
    }

    /// Builds a detector from resolved mode copy ([`CopyDeck`]).
    pub fn from_copy(copy: &CopyDeck) -> Self {
        Self::new(copy.silence_prompt_secs, copy.silence_prompt.clone())
    }

    /// Configured silence threshold.
    pub fn threshold(&self) -> Duration {
        self.threshold
    }

    /// Prompt emitted when the threshold is reached.
    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    /// Silence accumulated in the current episode.
    pub fn silent_for(&self) -> Duration {
        self.silent
    }

    /// Whether the prompt has already fired in the current silence episode.
    pub fn has_prompted(&self) -> bool {
        self.prompted
    }

    /// Whether the detector can fire (non-zero threshold).
    pub fn is_enabled(&self) -> bool {
        !self.threshold.is_zero()
    }

    /// Full reset for a new call or state.
    pub fn reset(&mut self) {
        self.silent = Duration::ZERO;
        self.prompted = false;
    }

    /// Agent speech resets pending silence time without re-arming an already
    /// emitted prompt (so prompt playback does not trigger a second prompt).
    pub fn on_agent_speech(&mut self) {
        self.silent = Duration::ZERO;
    }

    /// Observes one caller activity frame of length `frame` while the agent
    /// is listening. Returns a prompt at most once per silence episode.
    pub fn observe(&mut self, frame: Duration, caller_speech: bool) -> Option<Event> {
        if caller_speech {
            self.silent = Duration::ZERO;
            self.prompted = false;
            return None;
        }
        if !self.is_enabled() || self.prompted {
            return None;
        }
        self.silent = self.silent.saturating_add(frame);
        if self.silent >= self.threshold {
            self.prompted = true;
            return Some(Event::Prompt(self.prompt.clone()));
        }
        None
    }
}

/// Deterministic round-robin bank of Hinglish filler phrases (T-031).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FillerBank {
    phrases: Vec<String>,
    next: usize,
}

impl FillerBank {
    /// Creates a bank, trimming phrases and dropping blanks. Falls back to
    /// [`DEFAULT_FILLERS`] when no usable phrase remains, so the bank is
    /// never empty.
    pub fn new<I, S>(phrases: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let cleaned: Vec<String> = phrases
            .into_iter()
            .map(Into::into)
            .map(|phrase: String| phrase.trim().to_owned())
            .filter(|phrase| !phrase.is_empty())
            .collect();
        let phrases = if cleaned.is_empty() {
            DEFAULT_FILLERS
                .iter()
                .map(|phrase| (*phrase).to_owned())
                .collect()
        } else {
            cleaned
        };
        Self { phrases, next: 0 }
    }

    /// Builds the bank from resolved mode copy ([`CopyDeck`]).
    pub fn from_copy(copy: &CopyDeck) -> Self {
        Self::new(copy.fillers.clone())
    }

    /// Phrases in rotation order; never empty.
    pub fn phrases(&self) -> &[String] {
        &self.phrases
    }

    /// Number of phrases in the bank.
    pub fn len(&self) -> usize {
        self.phrases.len()
    }

    /// Always `false`; a bank falls back to defaults instead of being empty.
    pub fn is_empty(&self) -> bool {
        self.phrases.is_empty()
    }

    /// Returns the next phrase in round-robin order.
    pub fn next_phrase(&mut self) -> &str {
        let index = self.next;
        self.next = if index + 1 >= self.phrases.len() {
            0
        } else {
            index + 1
        };
        &self.phrases[index]
    }
}

impl From<&str> for FillerBank {
    fn from(phrase: &str) -> Self {
        Self::new([phrase])
    }
}

impl From<String> for FillerBank {
    fn from(phrase: String) -> Self {
        Self::new([phrase])
    }
}

impl From<Vec<String>> for FillerBank {
    fn from(phrases: Vec<String>) -> Self {
        Self::new(phrases)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::config::{Config, ModeCopy, Overlay, DEFAULT_SILENCE_PROMPT};

    fn frame() -> Duration {
        Duration::from_millis(20)
    }

    #[test]
    fn scripted_silence_prompts_once_at_threshold() {
        let copy = Config::code_defaults().copy_for(Some("normal"));
        let mut detector = Detector::from_copy(&copy);
        let mut emitted = Vec::new();
        let mut prompt_at_ms = None;
        for tick in 1..=1000u64 {
            if let Some(Event::Prompt(text)) = detector.observe(frame(), false) {
                prompt_at_ms = Some(tick * 20);
                emitted.push(text);
            }
        }
        assert_eq!(emitted, vec![copy.silence_prompt.clone()]);
        assert_eq!(prompt_at_ms, Some(5_000));
        assert!(detector.has_prompted());
    }

    #[test]
    fn caller_speech_resets_and_rearms_next_episode() {
        let mut detector = Detector::new(5, "kya aap wahan hain?");
        let mut emitted = Vec::new();
        assert!(detector.observe(Duration::from_secs(4), false).is_none());
        assert_eq!(detector.silent_for(), Duration::from_secs(4));

        assert!(detector.observe(frame(), true).is_none());
        assert_eq!(detector.silent_for(), Duration::ZERO);
        assert!(!detector.has_prompted());

        assert!(detector.observe(Duration::from_secs(5), false).is_some());
        assert!(detector.has_prompted());
        assert!(detector.observe(Duration::from_secs(2), false).is_none());

        assert!(detector.observe(frame(), true).is_none());
        assert!(!detector.has_prompted());
        emitted.push(detector.observe(Duration::from_secs(5), false));
        assert_eq!(
            emitted,
            vec![Some(Event::Prompt("kya aap wahan hain?".to_owned()))]
        );
    }

    #[test]
    fn agent_speech_preserves_once_only_state() {
        let mut detector = Detector::new(5, "prompt");
        assert!(detector.observe(Duration::from_secs(3), false).is_none());
        detector.on_agent_speech();
        assert_eq!(detector.silent_for(), Duration::ZERO);

        assert_eq!(
            detector.observe(Duration::from_secs(5), false),
            Some(Event::Prompt("prompt".to_owned()))
        );
        detector.on_agent_speech();
        assert!(detector.has_prompted());
        assert!(detector.observe(Duration::from_secs(10), false).is_none());

        assert!(detector.observe(frame(), true).is_none());
        assert!(detector.observe(Duration::from_secs(5), false).is_some());
    }

    #[test]
    fn zero_threshold_disables_prompting() {
        let mut detector = Detector::new(0, "prompt");
        assert!(!detector.is_enabled());
        assert!(detector.observe(Duration::from_secs(60), false).is_none());
        assert!(!detector.has_prompted());
    }

    #[test]
    fn full_reset_clears_prompted_state() {
        let mut detector = Detector::new(1, "prompt");
        assert!(detector.observe(Duration::from_secs(1), false).is_some());
        detector.reset();
        assert!(!detector.has_prompted());
        assert_eq!(detector.silent_for(), Duration::ZERO);
        assert!(detector.observe(Duration::from_secs(1), false).is_some());
    }

    #[test]
    fn from_copy_uses_mode_override() {
        let resolved = crate::config::resolve(&[Overlay {
            mode_copy: BTreeMap::from([(
                "interview".to_owned(),
                ModeCopy {
                    silence_prompt_secs: Some(2),
                    silence_prompt: Some("Interview prompt".to_owned()),
                    ..ModeCopy::default()
                },
            )]),
            ..Overlay::default()
        }]);
        let detector = Detector::from_copy(&resolved.copy_for(Some("interview")));
        assert_eq!(detector.threshold(), Duration::from_secs(2));
        assert_eq!(detector.prompt(), "Interview prompt");
        assert_eq!(
            resolved.copy_for(None).silence_prompt,
            DEFAULT_SILENCE_PROMPT
        );
    }

    #[test]
    fn filler_bank_rotates_and_skips_blanks() {
        let mut bank = FillerBank::new([" ek ", "  ", "do", "teen"]);
        assert_eq!(bank.phrases(), &["ek", "do", "teen"]);
        assert_eq!(bank.next_phrase(), "ek");
        assert_eq!(bank.next_phrase(), "do");
        assert_eq!(bank.next_phrase(), "teen");
        assert_eq!(bank.next_phrase(), "ek");
        assert_eq!(bank.len(), 3);
        assert!(!bank.is_empty());
    }

    #[test]
    fn filler_bank_falls_back_to_defaults_when_empty_or_blank() {
        let expected: Vec<String> = DEFAULT_FILLERS
            .iter()
            .map(|phrase| (*phrase).to_owned())
            .collect();
        let mut blank = FillerBank::new(["", "  "]);
        assert_eq!(blank.phrases(), expected.as_slice());
        assert_eq!(blank.next_phrase(), "ek second…");

        let mut from_vec = FillerBank::from(vec!["a".to_owned(), "b".to_owned()]);
        assert_eq!(from_vec.next_phrase(), "a");
        assert_eq!(from_vec.next_phrase(), "b");

        let mut from_str = FillerBank::from("ek pal");
        assert_eq!(from_str.next_phrase(), "ek pal");
        let mut from_string = FillerBank::from("ek pal".to_owned());
        assert_eq!(from_string.next_phrase(), "ek pal");

        let copy = Config::code_defaults().copy_for(None);
        let mut from_copy = FillerBank::from_copy(&copy);
        assert_eq!(from_copy.phrases(), expected.as_slice());
        assert_eq!(from_copy.next_phrase(), "ek second…");
    }
}
