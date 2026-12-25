//! Port traits for drusty's hexagonal core: Telephony, Asr, Tts, Brain, Storage, Notify, PiiVault, VoiceRoom.
//!
//! Pure trait definitions only — no I/O and no provider names (ADR-014).

pub mod asr;
pub mod brain;
pub mod notify;
pub mod pii_vault;
pub mod telephony;
pub mod tts;
pub mod voice_room;

pub use asr::{
    Asr, AudioChunk as AsrAudioChunk, AudioStream as AsrAudioStream, Error as AsrError,
    Event as AsrEvent, TranscriptStream, SAMPLE_RATE_HZ as ASR_SAMPLE_RATE_HZ,
};

pub use brain::{
    Brain, ChatMessage, Error as BrainError, Request as BrainRequest, Role, Task, TokenChunk,
    TokenStream,
};

pub use notify::{Error as NotifyError, Notification, Notify, ALARM_CHANNEL};

pub use tts::{
    AudioChunk, AudioStream, Error as TtsError, Language as TtsLanguage, Request as TtsRequest,
    Tts, VoiceParams,
};

pub use voice_room::VoiceRoom;
