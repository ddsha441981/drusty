//! Async post-call summary job (T-055; ADR-011, ADR-017).
//!
//! Subscribes to the call event bus and reacts to `call_ended` outbox events
//! by summarizing the persisted scrubbed transcript on the Summary task
//! route (cheap flash-class model, fallback chain with retries), storing
//! `{summary, action_items}` on the `calls` row and mirroring the summary
//! into `caller_history` for T-046 caller memory. Every completion is
//! metered into `usage_log` under task `summary` (T-021). The job runs on
//! its own task so call end is never blocked by model latency; each run logs
//! `summary_stored` / `summary_failed` with `latency_ms` and attempt count.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use futures_util::StreamExt;
use policy::{CallEventKind, OutboxEvent};
use ports::pii_vault::TenantId;
use ports::{Brain, BrainRequest, ChatMessage, Role, Task};
use router::degrade::{BudgetFlags, LadderConfig};
use router::drain::{self, Pick};
use router::metering::{Completion, Meter, PriceConfig};
use router::openai::Client as OpenAiClient;
use router::vault::SecretKey;
use tokio::sync::{broadcast, Semaphore};
use uuid::Uuid;

use crate::AppState;

/// Maximum attempts per call (first try + provider-error retries).
pub const MAX_ATTEMPTS: u32 = 3;
/// Base retry backoff; retry `n` waits `n * RETRY_BACKOFF`.
pub const RETRY_BACKOFF: Duration = Duration::from_millis(100);
/// Per-request provider timeout (connect + read).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum summary jobs running concurrently.
const MAX_CONCURRENT_JOBS: usize = 4;

/// Typed summary-job errors (never carry summary text or PII).
#[derive(Debug, thiserror::Error)]
pub enum JobError {
    /// Memory persistence or summary-output validation error.
    #[error("memory error")]
    Memory(#[from] memory::Error),
    /// Metering write failed.
    #[error("metering error")]
    Meter(#[from] router::metering::Error),
    /// Key vault access failed.
    #[error("vault error")]
    Vault(#[from] router::vault::Error),
    /// No Summary task routes are configured for the tenant.
    #[error("no summary routes configured")]
    NoRoutes,
    /// Every candidate and retry failed at the provider.
    #[error("summary provider failed: {0}")]
    Provider(ports::BrainError),
    /// Budget enforcement assessment failed.
    #[error("budget enforcement error")]
    Budget(#[from] router::enforce::Error),
}

/// Outcome of one summary job run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Summary stored on the call row and in `caller_history`.
    Stored {
        /// Attempts used (1 = first try succeeded).
        attempts: u32,
        /// Number of stored action items.
        action_items: usize,
    },
    /// Call already had a summary; nothing was changed.
    AlreadySummarized,
    /// No `calls` row matched the event's `call_sid`.
    CallNotFound,
    /// Call has no scrubbed transcripts; nothing to summarize.
    NoTranscripts,
    /// Budget message-only mode is active; long summary generation skipped.
    MessageOnlySkipped,
}

/// Consumes the call event bus until it closes, summarizing every call on
/// `call_ended`. Other event kinds are ignored. Work is spawned on detached
/// tasks (bounded by [`MAX_CONCURRENT_JOBS`]) so the bus loop never waits on
/// model latency.
pub async fn run(state: Arc<AppState>, mut rx: broadcast::Receiver<OutboxEvent>) {
    let gate = Arc::new(Semaphore::new(MAX_CONCURRENT_JOBS));
    loop {
        match rx.recv().await {
            Ok(item) => {
                if !matches!(item.event.kind, CallEventKind::CallEnded) {
                    continue;
                }
                let Ok(permit) = gate.clone().acquire_owned().await else {
                    return;
                };
                let call_sid = item.event.context.call_sid.clone();
                let state = state.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let started = Instant::now();
                    match process_call(&state, &call_sid).await {
                        Ok(Outcome::Stored {
                            attempts,
                            action_items,
                        }) => {
                            let latency_ms =
                                u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                            tracing::info!(
                                call_sid = %call_sid,
                                attempts,
                                action_items,
                                latency_ms,
                                event = "summary_stored",
                                "post-call summary stored"
                            );
                        }
                        Ok(other) => {
                            tracing::debug!(
                                call_sid = %call_sid,
                                outcome = ?other,
                                event = "summary_skipped",
                                "summary job skipped"
                            );
                        }
                        Err(err) => {
                            let latency_ms =
                                u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                            tracing::warn!(
                                call_sid = %call_sid,
                                error = %err,
                                latency_ms,
                                event = "summary_failed",
                                "post-call summary failed"
                            );
                        }
                    }
                });
            }
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                tracing::warn!(
                    skipped,
                    event = "summary_bus_lagged",
                    "summary job subscriber lagged"
                );
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

/// Runs the summary job for one call: loads the call + scrubbed transcript,
/// calls the Summary route with retries on provider errors, validates the
/// output and stores it. Idempotent per call.
pub async fn process_call(state: &AppState, call_sid: &str) -> Result<Outcome, JobError> {
    let tenant = TenantId::new(state.tenant_id());
    let Some(call) = memory::call_by_sid(state.pool(), tenant, call_sid).await? else {
        return Ok(Outcome::CallNotFound);
    };
    if call.summary.is_some() {
        return Ok(Outcome::AlreadySummarized);
    }
    let transcripts = memory::call_transcripts(state.pool(), tenant, call.id).await?;
    if transcripts.is_empty() {
        return Ok(Outcome::NoTranscripts);
    }
    let prompt = memory::build_prompt(&call.mode, &transcripts);
    let messages = [
        ChatMessage {
            role: Role::System,
            content: memory::SUMMARY_SYSTEM_PROMPT,
        },
        ChatMessage {
            role: Role::User,
            content: &prompt,
        },
    ];
    // T-077: enforce the tenant budget before generating a long summary.
    let decision = state
        .budget_tracker()
        .check(tenant, &state.current_budget(), SystemTime::now())
        .await?;
    let budget = decision.budget_flags(Task::Summary.as_str());
    if decision.flags_for(Task::Summary.as_str()).message_only {
        tracing::info!(
            call_sid = %call_sid,
            event = "summary_skipped_message_only",
            "budget message-only mode active; summary generation skipped"
        );
        return Ok(Outcome::MessageOnlySkipped);
    }
    let mut last_error: Option<JobError> = None;
    for attempt in 1..=MAX_ATTEMPTS {
        if attempt > 1 {
            tokio::time::sleep(RETRY_BACKOFF * (attempt - 1)).await;
        }
        let text = match complete_summary(state, call.id, &messages, budget).await {
            Ok(text) => text,
            Err(err) => {
                tracing::warn!(
                    call_sid = %call_sid,
                    attempt,
                    error = %err,
                    event = "summary_attempt_failed",
                    "summary provider attempt failed"
                );
                last_error = Some(err);
                continue;
            }
        };
        match memory::parse_summary(&text) {
            Ok(summary) => {
                let action_items = summary.action_items.len();
                let stored = memory::save_summary(state.pool(), tenant, call.id, &summary).await?;
                if !stored {
                    return Ok(Outcome::AlreadySummarized);
                }
                if let Some(notify) = state.notify() {
                    if let Err(err) =
                        crate::digests::send_call_digest(notify.as_ref(), tenant, &call, &summary)
                            .await
                    {
                        tracing::warn!(
                            call_sid = %call_sid,
                            error = %err,
                            event = "call_digest_failed",
                            "per-call digest push failed"
                        );
                    }
                }
                return Ok(Outcome::Stored {
                    attempts: attempt,
                    action_items,
                });
            }
            Err(err) => {
                tracing::warn!(
                    call_sid = %call_sid,
                    attempt,
                    error = %err,
                    event = "summary_parse_failed",
                    "summary output invalid"
                );
                last_error = Some(JobError::Memory(err));
            }
        }
    }
    Err(last_error.unwrap_or(JobError::NoRoutes))
}

/// One pass over the ordered Summary-task candidates: every `BrainError`
/// class fails over to the next candidate (mid-stream drops included, with
/// attribution for metering). The first candidate that completes is metered
/// and its concatenated text returned.
async fn complete_summary(
    state: &AppState,
    call_id: Uuid,
    messages: &[ChatMessage<'_>],
    budget: BudgetFlags,
) -> Result<String, JobError> {
    let entries = state.current_routes(Task::Summary).unwrap_or_default();
    if entries.is_empty() {
        return Err(JobError::NoRoutes);
    }
    // T-077: the degradation ladder skips paid tiers once the budget
    // degraded (`allow_paid = false`); without a free tier the summary waits.
    let ladder = LadderConfig::default();
    let allowed: Vec<_> = entries
        .iter()
        .filter(|entry| {
            ladder
                .for_task(Task::Summary)
                .allows_level(entry.level, budget)
        })
        .cloned()
        .collect();
    if allowed.is_empty() {
        tracing::warn!(
            allow_paid = budget.allow_paid,
            event = "summary_budget_no_routes",
            "no budget-allowed summary route; skipping completion"
        );
        return Err(JobError::NoRoutes);
    }
    let tenant = state.tenant_id();
    let keys = state.keys().list(tenant).await?;
    let meter = Meter::new(state.pool().clone(), PriceConfig::default());
    let mut last_error: Option<ports::BrainError> = None;
    for entry in &allowed {
        // T-066: skip providers whose circuit breaker is open; the next
        // candidate gets the request instead.
        if !state.breaker().allow_at(entry.provider_id, Instant::now()) {
            tracing::info!(
                provider = %entry.provider_name,
                provider_id = %entry.provider_id,
                event = "summary_breaker_open",
                "circuit breaker open; skipping candidate"
            );
            last_error = Some(ports::BrainError::RateLimited);
            continue;
        }
        // T-078: predictive drain skips keys past 80% of their cap; a
        // draining provider fails over to the next candidate instead of
        // sending a doomed request.
        let picked = drain::pick(
            &keys,
            entry.provider_id,
            state.drain_tracker(),
            SystemTime::now(),
        );
        let (key_id, secret) = match picked {
            Pick::Key(masked) => match state.keys().reveal(tenant, masked.id).await {
                Ok(secret) => (Some(masked.id), secret),
                Err(err) => {
                    tracing::warn!(
                        provider_id = %entry.provider_id,
                        error = %err,
                        event = "summary_key_reveal_failed",
                        "provider key reveal failed; skipping candidate"
                    );
                    continue;
                }
            },
            // Local/keyless providers (e.g. Ollama) ignore the auth header.
            Pick::Keyless => (None, SecretKey::new(String::new())),
            Pick::AllDraining => {
                tracing::info!(
                    provider_id = %entry.provider_id,
                    event = "summary_keys_draining",
                    "all provider keys draining; trying next candidate"
                );
                last_error = Some(ports::BrainError::RateLimited);
                continue;
            }
        };
        let client = match OpenAiClient::new(entry.base_url.clone(), secret, REQUEST_TIMEOUT) {
            Ok(client) => client,
            Err(err) => {
                tracing::warn!(
                    provider = %entry.provider_name,
                    error = %err,
                    event = "summary_client_failed",
                    "provider client setup failed; skipping candidate"
                );
                last_error = Some(err);
                continue;
            }
        };
        let request = BrainRequest {
            model: &entry.model,
            temperature: entry.temperature,
            messages,
        };
        let started = Instant::now();
        let mut stream = match client.stream(&request).await {
            Ok(stream) => stream,
            Err(err) => {
                tracing::warn!(
                    provider = %entry.provider_name,
                    error = %err,
                    event = "summary_provider_failed",
                    "provider open failed; trying next candidate"
                );
                state
                    .breaker()
                    .record_failure_at(entry.provider_id, Instant::now());
                record_key_error(state, tenant, key_id, &err).await;
                last_error = Some(err);
                continue;
            }
        };
        let mut text = String::new();
        let mut output_tokens = 0u32;
        let mut stream_error: Option<ports::BrainError> = None;
        while let Some(item) = stream.next().await {
            match item {
                Ok(chunk) => {
                    text.push_str(&chunk.text);
                    output_tokens = output_tokens.saturating_add(1);
                }
                Err(err) => {
                    stream_error = Some(err);
                    break;
                }
            }
        }
        if let Some(err) = stream_error {
            tracing::warn!(
                provider = %entry.provider_name,
                error = %err,
                event = "summary_stream_failed",
                "provider stream failed; trying next candidate"
            );
            state
                .breaker()
                .record_failure_at(entry.provider_id, Instant::now());
            record_key_error(state, tenant, key_id, &err).await;
            last_error = Some(err);
            continue;
        }
        state
            .breaker()
            .record_success_at(entry.provider_id, Instant::now());
        record_key_success(state, tenant, key_id).await;
        let latency_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
        let input_tokens = estimate_tokens(messages);
        if let Some(key_id) = key_id {
            let tokens = u64::from(input_tokens).saturating_add(u64::from(output_tokens));
            let level = state
                .drain_tracker()
                .record(key_id, tokens, SystemTime::now());
            tracing::debug!(
                key_id = %key_id,
                tokens,
                level = level.as_str(),
                event = "summary_key_quota_recorded",
                "key quota usage recorded"
            );
        }
        meter
            .record(&Completion {
                tenant_id: tenant,
                call_id: Some(call_id),
                provider_id: Some(entry.provider_id),
                key_id,
                task: Task::Summary,
                model: entry.model.clone(),
                input_tokens,
                output_tokens,
                latency_ms,
            })
            .await?;
        tracing::info!(
            provider = %entry.provider_name,
            model = %entry.model,
            input_tokens,
            output_tokens,
            latency_ms,
            event = "summary_completion",
            "summary completion metered"
        );
        return Ok(text);
    }
    Err(JobError::Provider(
        last_error.unwrap_or(ports::BrainError::ServerError),
    ))
}

/// Rate-limited keys are parked for this long before being tried again.
const RATE_LIMIT_COOLDOWN_SECS: i64 = 60;

async fn record_key_success(state: &AppState, tenant: Uuid, key_id: Option<Uuid>) {
    let Some(key_id) = key_id else {
        return;
    };
    if let Err(err) = state.keys().record_request(tenant, key_id).await {
        tracing::warn!(key_id = %key_id, error = %err, event = "summary_key_health_failed");
    }
}

async fn record_key_error(
    state: &AppState,
    tenant: Uuid,
    key_id: Option<Uuid>,
    error: &ports::BrainError,
) {
    let Some(key_id) = key_id else {
        return;
    };
    let cooldown =
        matches!(error, ports::BrainError::RateLimited).then_some(RATE_LIMIT_COOLDOWN_SECS);
    if let Err(err) = state.keys().record_error(tenant, key_id, cooldown).await {
        tracing::warn!(key_id = %key_id, error = %err, event = "summary_key_health_failed");
    }
}

/// Rough prompt-token estimate (4 characters per token, min 1) for metering.
fn estimate_tokens(messages: &[ChatMessage<'_>]) -> u32 {
    let chars: usize = messages.iter().map(|m| m.content.chars().count()).sum();
    let estimate = chars.div_ceil(4).max(1);
    u32::try_from(estimate).unwrap_or(u32::MAX)
}
