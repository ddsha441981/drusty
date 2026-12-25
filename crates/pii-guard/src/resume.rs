//! Redacted resume card generator (T-041; ADR-015,
//! `references/security-privacy.md` §3).
//!
//! Raw resume text may contain phone numbers, email addresses and profile
//! links. This module drops every line carrying a contact field (reusing the
//! scrubber's phone-number regex) and keeps only professional content, capped
//! for prompt safety. The card is the only resume data that can reach the
//! LLM, and only after the classifier verified-intent flag unlocks it.

use std::fmt;
use std::sync::OnceLock;

use regex::Regex;

/// Maximum character length of a redacted resume card.
pub const MAX_RESUME_CARD_CHARS: usize = 2000;

fn email_regex() -> Option<&'static Regex> {
    static EMAIL: OnceLock<Option<Regex>> = OnceLock::new();
    EMAIL
        .get_or_init(|| Regex::new(r"(?i)[a-z0-9._%+\-]+@[a-z0-9.\-]+\.[a-z]{2,}").ok())
        .as_ref()
}

fn contact_url_regex() -> Option<&'static Regex> {
    static URL: OnceLock<Option<Regex>> = OnceLock::new();
    URL.get_or_init(|| Regex::new(r"(?i)(https?://|www\.|linkedin\.com/)").ok())
        .as_ref()
}

fn has_long_digit_run(text: &str) -> bool {
    let mut run = 0usize;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            run += 1;
            if run >= 10 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

fn has_phone(text: &str) -> bool {
    match crate::scrub::phone_regex() {
        Some(re) => re.is_match(text),
        None => has_long_digit_run(text),
    }
}

fn line_has_contact(line: &str) -> bool {
    has_phone(line)
        || email_regex().is_some_and(|re| re.is_match(line))
        || contact_url_regex().is_some_and(|re| re.is_match(line))
}

/// True when `text` contains any phone number, email address or contact URL.
pub fn contains_contact_details(text: &str) -> bool {
    text.lines().any(line_has_contact)
}

/// Redacted resume card: contact lines removed, safe for a mode context card.
#[derive(Clone, PartialEq, Eq)]
pub struct CandidateCard(String);

impl CandidateCard {
    /// Builds a redacted resume card from raw resume text. Lines containing a
    /// phone number, email address or contact URL are dropped entirely (so
    /// labels like `Email:` cannot survive); blank lines are removed and the
    /// result is capped to [`MAX_RESUME_CARD_CHARS`] characters.
    pub fn from_raw(raw: &str) -> Self {
        let mut kept: Vec<&str> = Vec::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || line_has_contact(trimmed) {
                continue;
            }
            kept.push(trimmed);
        }
        let joined = kept.join("\n");
        let capped: String = joined.chars().take(MAX_RESUME_CARD_CHARS).collect();
        Self(capped.trim_end().to_owned())
    }

    /// Borrows the redacted card text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// True when no professional content survived redaction.
    pub fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl fmt::Debug for CandidateCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CandidateCard(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: &str = "Ravi Sharma\nEmail: ravi.sharma@example.com\nPhone: +91 98765 43210\nLinkedIn: linkedin.com/in/ravisharma\nSkills: Kubernetes, Terraform\nExperience: 5 years DevOps\n";

    #[test]
    fn drops_phone_email_and_contact_url_lines() {
        let card = CandidateCard::from_raw(RAW);
        let text = card.as_str();
        assert!(!text.contains('@'), "card: {text}");
        assert!(!text.contains("98765"), "card: {text}");
        assert!(!text.contains("9876543210"), "card: {text}");
        assert!(!text.contains("linkedin.com"), "card: {text}");
        assert!(!text.contains("Email:"), "card: {text}");
        assert!(!text.contains("Phone:"), "card: {text}");
        assert!(!contains_contact_details(text));
    }

    #[test]
    fn keeps_professional_content() {
        let card = CandidateCard::from_raw(RAW);
        let text = card.as_str();
        assert!(text.contains("Ravi Sharma"));
        assert!(text.contains("Skills: Kubernetes, Terraform"));
        assert!(text.contains("Experience: 5 years DevOps"));
        assert_eq!(
            text,
            "Ravi Sharma\nSkills: Kubernetes, Terraform\nExperience: 5 years DevOps"
        );
    }

    #[test]
    fn empty_or_contact_only_resume_is_empty() {
        assert!(CandidateCard::from_raw("").is_empty());
        assert!(CandidateCard::from_raw("  \n\n ").is_empty());
        assert!(CandidateCard::from_raw("mail me at a@b.co\n+91-9123456789\n").is_empty());
    }

    #[test]
    fn caps_card_length_on_char_boundary() {
        let long = "क".repeat(MAX_RESUME_CARD_CHARS + 50);
        let card = CandidateCard::from_raw(&long);
        assert_eq!(card.as_str().chars().count(), MAX_RESUME_CARD_CHARS);
        assert!(card.as_str().chars().all(|ch| ch == 'क'));
    }

    #[test]
    fn contains_contact_details_detects_contact_fields() {
        assert!(contains_contact_details("Call 91234 56789 now"));
        assert!(contains_contact_details("email a@b.co"));
        assert!(contains_contact_details("https://example.com/me"));
        assert!(!contains_contact_details("Skills: Rust, 5 years"));
    }

    #[test]
    fn debug_never_prints_card_contents() {
        let card = CandidateCard::from_raw(RAW);
        let rendered = format!("{card:?}");
        assert_eq!(rendered, "CandidateCard(<redacted>)");
        assert!(!rendered.contains("Ravi"));
    }
}
