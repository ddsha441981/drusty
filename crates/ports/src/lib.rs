//! Port traits for drusty's hexagonal core: Telephony, Asr, Tts, Brain, Storage, Notify, PiiVault, VoiceRoom.
//!
//! Pure trait definitions only — no I/O and no provider names (ADR-014).

pub mod brain;
pub mod notify;
pub mod pii_vault;
pub mod telephony;
pub mod tts;
pub mod voice_room;

pub use brain::{
    Brain, ChatMessage, Error as BrainError, Request as BrainRequest, Role, Task, TokenChunk,
    TokenStream,
};

pub use notify::{Error as NotifyError, Notification, Notify};

pub use tts::{
    AudioChunk, AudioStream, Error as TtsError, Language as TtsLanguage, Request as TtsRequest,
    Tts, VoiceParams,
};

pub use voice_room::VoiceRoom;
