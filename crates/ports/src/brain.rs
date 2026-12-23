//! Brain port: normalized streaming chat completions (T-017, ADR-010/011).
//!
//! Providers expose their own HTTP APIs; the router talks only to [`Brain`].
//! A stream yields text deltas as they arrive — the LLM first-token budget
//! is 500 ms (references/latency-budget.md) — and the first token is
//! dispatched the moment it lands.

use std::pin::Pin;

use async_trait::async_trait;
use futures_core::Stream;

/// Task kind (ADR-011): each task has its own route chain and ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Task {
    /// Conversational reply generation.
    Brain,
    /// Mode/urgency classification (cheap fast models).
    Classify,
    /// Call summary / digest.
    Summary,
    /// Embeddings for memory search.
    Embed,
}

impl Task {
    /// Stable wire/storage name (matches the `routes.task` column).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Brain => "brain",
            Self::Classify => "classify",
            Self::Summary => "summary",
            Self::Embed => "embed",
        }
    }

    /// Parses a stable wire/storage name back into a task.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "brain" => Some(Self::Brain),
            "classify" => Some(Self::Classify),
            "summary" => Some(Self::Summary),
            "embed" => Some(Self::Embed),
            _ => None,
        }
    }
}

/// Chat role of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// System instruction.
    System,
    /// User-side turn (caller / agent prompt).
    User,
    /// Prior assistant turn.
    Assistant,
}

impl Role {
    /// Wire name used by OpenAI-compatible providers.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

/// One chat message in a [`Request`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChatMessage<'a> {
    /// Who said it.
    pub role: Role,
    /// Text content — already PII-scrubbed by the caller.
    pub content: &'a str,
}

/// Streaming chat request; model and temperature come from route-entry params.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Request<'a> {
    /// Provider model id from the route entry.
    pub model: &'a str,
    /// Optional sampling temperature from the route entry params.
    pub temperature: Option<f32>,
    /// Conversation messages in order.
    pub messages: &'a [ChatMessage<'a>],
}

/// One streamed text delta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenChunk {
    /// Delta text for this chunk.
    pub text: String,
}

/// Stream of token chunks; an item error is terminal for the stream.
pub type TokenStream = Pin<Box<dyn Stream<Item = std::result::Result<TokenChunk, Error>> + Send>>;

/// Errors a brain provider can return; the router maps these to failover.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Provider throttled the request (HTTP 429).
    #[error("brain provider rate limited")]
    RateLimited,
    /// Provider rejected the credentials (HTTP 401/403).
    #[error("brain provider authentication failed")]
    AuthFailed,
    /// Provider quota or local budget exhausted (HTTP 402 or budget guard).
    #[error("brain provider budget exceeded")]
    BudgetExceeded,
    /// Provider returned a server-side error.
    #[error("brain provider server error")]
    ServerError,
    /// Provider did not respond within the timeout.
    #[error("brain provider timed out")]
    Timeout,
    /// The stream dropped or became invalid mid-response.
    #[error("brain provider stream dropped")]
    StreamDropped,
}

/// Result alias for brain operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Provider-agnostic streaming brain (architecture-spec §2).
#[async_trait]
pub trait Brain: Send + Sync {
    /// Starts a streaming chat completion; chunks arrive as tokens are produced.
    async fn stream(&self, req: &Request<'_>) -> Result<TokenStream>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_and_role_wire_names() {
        assert_eq!(Task::Brain.as_str(), "brain");
        assert_eq!(Task::Classify.as_str(), "classify");
        assert_eq!(Task::Summary.as_str(), "summary");
        assert_eq!(Task::Embed.as_str(), "embed");
        assert_eq!(Role::System.as_str(), "system");
        assert_eq!(Role::User.as_str(), "user");
        assert_eq!(Role::Assistant.as_str(), "assistant");
    }

    #[test]
    fn error_variants_have_distinct_messages() {
        let messages = [
            Error::RateLimited.to_string(),
            Error::AuthFailed.to_string(),
            Error::BudgetExceeded.to_string(),
            Error::ServerError.to_string(),
            Error::Timeout.to_string(),
            Error::StreamDropped.to_string(),
        ];
        let mut unique: Vec<String> = messages.to_vec();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), messages.len());
        assert!(messages.iter().all(|m| m.starts_with("brain provider")));
    }
}
