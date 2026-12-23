//! PII guard: tokenization vault (AES-GCM), `CallerAlias` tokens and text
//! scrubbing (T-033; ADR-015).
//!
//! The raw phone number type [`RawNumber`] is `pub(crate)` — brain-facing
//! crates cannot name or construct it. This doctest is the visibility gate:
//!
//! ```compile_fail
//! use pii_guard::RawNumber;
//!
//! fn main() {
//!     let _ = RawNumber::parse("9876543210");
//! }
//! ```

mod crypto;
pub mod memory_vault;
mod raw;
pub mod vault;

pub use crypto::MasterKey;
pub use memory_vault::MemoryVault;
pub use ports::pii_vault::{CallerAlias, Error, Label, PiiVault, TenantId};
pub use vault::Vault;

pub(crate) use raw::RawNumber;

/// Masks a run of ASCII digits: keeps the first two and last four, x-fills
/// the middle (`9876543210` → `98xxxx3210`). Shorter runs are left alone.
fn mask_digits(digits: &str) -> String {
    let len = digits.len();
    if len < 10 {
        return digits.to_owned();
    }
    let mut out = String::with_capacity(len);
    out.extend(digits.chars().take(2));
    out.push_str(&"x".repeat(len - 6));
    out.extend(digits.chars().skip(len - 4));
    out
}

/// Scrubs every run of 10+ ASCII digits (regex-free hot path, <20 ms budget).
fn scrub_text_impl(text: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::{mask_digits, scrub_text_impl};

    #[test]
    fn masks_ten_digit_number_as_two_four_x_four() {
        assert_eq!(
            scrub_text_impl("call 9876543210 now"),
            "call 98xxxx3210 now"
        );
        assert_eq!(
            scrub_text_impl("+91 9123456789 and 7766554433."),
            "+91 91xxxx6789 and 77xxxx4433."
        );
    }

    #[test]
    fn masks_longer_runs_and_keeps_short_digits() {
        assert_eq!(mask_digits("919876543210"), "91xxxxxx3210");
        assert_eq!(
            scrub_text_impl("otp 12345 price 9999"),
            "otp 12345 price 9999"
        );
        assert_eq!(scrub_text_impl("no digits here"), "no digits here");
    }

    #[test]
    fn scrubbed_text_never_contains_the_original_run() {
        let raw = "9876543210";
        let out = scrub_text_impl(&format!("number {raw} please"));
        assert!(!out.contains(raw));
        assert!(out.contains("98xxxx3210"));
    }
}
