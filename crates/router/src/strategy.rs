//! Routing strategies over ordered pool candidates (T-018).

use std::sync::Arc;

use async_trait::async_trait;
use ports::{Brain, BrainError, BrainRequest, ChatMessage, TokenStream};

use crate::pool::RouteEntry;

/// Route entry paired with the live adapter that serves it.
pub struct Candidate {
    /// Route + provider metadata used to shape the request.
    pub entry: RouteEntry,
    /// Provider adapter implementing the brain port.
    pub brain: Arc<dyn Brain>,
}

impl Candidate {
    /// Pairs a route entry with its brain adapter.
    pub fn new(entry: RouteEntry, brain: Arc<dyn Brain>) -> Self {
        Self { entry, brain }
    }
}

/// Terminal failover errors.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Every candidate failed; the router must degrade to the local model.
    #[error("all route candidates failed; local fallback required")]
    LocalFallback,
}

/// Failover trigger matrix: every brain error class moves to the next
/// candidate. Returns `true` when the strategy should try the next route.
pub fn failover_on(error: &BrainError) -> bool {
    match error {
        BrainError::RateLimited
        | BrainError::AuthFailed
        | BrainError::BudgetExceeded
        | BrainError::ServerError
        | BrainError::Timeout
        | BrainError::StreamDropped => true,
    }
}

/// Routing strategy: opens a token stream from ordered candidates.
#[async_trait]
pub trait Strategy: Send + Sync {
    /// Tries candidates in order until one returns a token stream.
    async fn stream(
        &self,
        candidates: &[Candidate],
        messages: &[ChatMessage<'_>],
    ) -> Result<TokenStream, Error>;
}

/// Ordered failover strategy: first healthy candidate that opens a stream wins.
#[derive(Debug, Clone, Copy, Default)]
pub struct FallbackChain;

#[async_trait]
impl Strategy for FallbackChain {
    async fn stream(
        &self,
        candidates: &[Candidate],
        messages: &[ChatMessage<'_>],
    ) -> Result<TokenStream, Error> {
        for candidate in candidates {
            let request = BrainRequest {
                model: &candidate.entry.model,
                temperature: candidate.entry.temperature,
                messages,
            };
            match candidate.brain.stream(&request).await {
                Ok(stream) => return Ok(stream),
                Err(error) if failover_on(&error) => {}
                Err(_) => return Err(Error::LocalFallback),
            }
        }
        Err(Error::LocalFallback)
    }
}
