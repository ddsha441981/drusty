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
pub mod resume;
pub mod scrub;
pub mod vault;

pub use crypto::MasterKey;
pub use memory_vault::MemoryVault;
pub use ports::pii_vault::{CallerAlias, Error, Label, PiiVault, TenantId};
pub use resume::{contains_contact_details, CandidateCard, MAX_RESUME_CARD_CHARS};
pub use scrub::{BrainResidueScanner, ResidueScan, Scrubber};
pub use vault::Vault;

pub(crate) use raw::RawNumber;
