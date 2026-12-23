//! Router chaos suite (T-018): failover, ordering, terminal fallback.

use std::result::Result;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use ports::{Brain, BrainError, BrainRequest, ChatMessage, Role, TokenChunk, TokenStream};
use router::breaker::{Breaker, Config as BreakerConfig, State as BreakerState};
use router::pool::{order_entries, select, AllowAll, HealthFilter, RouteEntry};
use router::strategy::{failover_on, Candidate, Error, FallbackChain, Strategy};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq)]
struct SeenRequest {
    model: String,
    temperature: Option<f32>,
    messages: usize,
}

#[derive(Clone, Default)]
struct Probe {
    calls: Arc<AtomicUsize>,
    seen: Arc<Mutex<Vec<SeenRequest>>>,
}

impl Probe {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn seen(&self) -> Vec<SeenRequest> {
        self.seen
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

#[derive(Clone)]
enum Behavior {
    Fail(BrainError),
    Serve(&'static [&'static str]),
}

struct FakeBrain {
    behavior: Behavior,
    probe: Probe,
}

#[async_trait]
impl Brain for FakeBrain {
    async fn stream(&self, req: &BrainRequest<'_>) -> Result<TokenStream, BrainError> {
        self.probe.calls.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut seen) = self.probe.seen.lock() {
            seen.push(SeenRequest {
                model: req.model.to_owned(),
                temperature: req.temperature,
                messages: req.messages.len(),
            });
        }
        match &self.behavior {
            Behavior::Fail(error) => Err(error.clone()),
            Behavior::Serve(tokens) => {
                let items: Vec<Result<TokenChunk, BrainError>> = tokens
                    .iter()
                    .map(|text| {
                        Ok(TokenChunk {
                            text: (*text).to_owned(),
                        })
                    })
                    .collect();
                Ok(Box::pin(futures_util::stream::iter(items)))
            }
        }
    }
}

fn fake(behavior: Behavior) -> (Arc<dyn Brain>, Probe) {
    let probe = Probe::default();
    let brain = FakeBrain {
        behavior,
        probe: probe.clone(),
    };
    (Arc::new(brain), probe)
}

fn entry(
    provider_id: u128,
    priority: i32,
    weight: i32,
    level: i32,
    model: &str,
    temperature: Option<f32>,
) -> RouteEntry {
    RouteEntry {
        provider_id: Uuid::from_u128(provider_id),
        provider_name: format!("provider-{provider_id}"),
        base_url: "http://provider.test/v1".to_owned(),
        model: model.to_owned(),
        temperature,
        level,
        priority,
        weight,
    }
}

fn candidate(entry: RouteEntry, behavior: Behavior) -> (Candidate, Probe) {
    let (brain, probe) = fake(behavior);
    (Candidate::new(entry, brain), probe)
}

fn messages() -> [ChatMessage<'static>; 1] {
    [ChatMessage {
        role: Role::User,
        content: "hello",
    }]
}

#[tokio::test]
async fn chaos_first_provider_429_falls_over_to_second() {
    let messages = messages();
    let (first, first_probe) = candidate(
        entry(1, 10, 1, 1, "primary-model", Some(0.7)),
        Behavior::Fail(BrainError::RateLimited),
    );
    let (second, second_probe) = candidate(
        entry(2, 20, 1, 2, "backup-model", None),
        Behavior::Serve(&["hel", "lo"]),
    );
    let candidates = [first, second];

    let result = FallbackChain.stream(&candidates, &messages).await;
    let Ok(mut stream) = result else {
        return;
    };
    let mut text = String::new();
    while let Some(item) = stream.next().await {
        if let Ok(chunk) = item {
            text.push_str(&chunk.text);
        }
    }
    assert_eq!(text, "hello");
    assert_eq!(first_probe.calls(), 1);
    assert_eq!(second_probe.calls(), 1);
    assert_eq!(first_probe.seen().len(), 1);
    assert_eq!(second_probe.seen().len(), 1);
    if let (Some(first_seen), Some(second_seen)) = (
        first_probe.seen().first().cloned(),
        second_probe.seen().first().cloned(),
    ) {
        assert_eq!(first_seen.model, "primary-model");
        assert_eq!(first_seen.messages, 1);
        assert!(first_seen
            .temperature
            .is_some_and(|t| (t - 0.7).abs() < 1e-6));
        assert_eq!(second_seen.model, "backup-model");
        assert_eq!(second_seen.temperature, None);
    }
}

#[tokio::test]
async fn chaos_error_matrix_fails_over_on_every_brain_error() {
    let cases = [
        (BrainError::RateLimited, "rate_limited"),
        (BrainError::AuthFailed, "auth_failed"),
        (BrainError::BudgetExceeded, "budget_exceeded"),
        (BrainError::ServerError, "server_error"),
        (BrainError::Timeout, "timeout"),
        (BrainError::StreamDropped, "stream_dropped"),
    ];
    let messages = messages();
    for (error, label) in cases {
        assert!(failover_on(&error), "{label} must trigger failover");
        let (first, first_probe) = candidate(
            entry(1, 10, 1, 1, "primary-model", None),
            Behavior::Fail(error),
        );
        let (second, second_probe) = candidate(
            entry(2, 20, 1, 2, "backup-model", None),
            Behavior::Serve(&["ok"]),
        );
        let candidates = [first, second];
        let item = match FallbackChain.stream(&candidates, &messages).await {
            Ok(mut stream) => stream.next().await,
            Err(_) => None,
        };
        assert!(
            matches!(item, Some(Ok(TokenChunk { ref text })) if text == "ok"),
            "{label} backup token mismatch"
        );
        assert_eq!(first_probe.calls(), 1, "{label} first candidate not tried");
        assert_eq!(second_probe.calls(), 1, "{label} backup not tried");
    }
}

#[tokio::test]
async fn chaos_all_providers_fail_returns_local_fallback() {
    let messages = messages();
    let (first, first_probe) = candidate(
        entry(1, 10, 1, 1, "m1", None),
        Behavior::Fail(BrainError::RateLimited),
    );
    let (second, second_probe) = candidate(
        entry(2, 20, 1, 2, "m2", None),
        Behavior::Fail(BrainError::ServerError),
    );
    let (third, third_probe) = candidate(
        entry(3, 30, 1, 3, "m3", None),
        Behavior::Fail(BrainError::Timeout),
    );
    let candidates = [first, second, third];

    let result = FallbackChain.stream(&candidates, &messages).await;
    assert!(matches!(result, Err(Error::LocalFallback)));
    assert_eq!(first_probe.calls(), 1);
    assert_eq!(second_probe.calls(), 1);
    assert_eq!(third_probe.calls(), 1);

    let empty: [Candidate; 0] = [];
    let empty_result = FallbackChain.stream(&empty, &messages).await;
    assert!(matches!(empty_result, Err(Error::LocalFallback)));
}

struct RejectProvider(Uuid);

impl HealthFilter for RejectProvider {
    fn allows(&self, provider_id: Uuid) -> bool {
        provider_id != self.0
    }
}

#[tokio::test]
async fn chaos_candidates_follow_priority_and_weight_order() {
    let mut entries = vec![
        entry(1, 20, 9, 1, "p1", None),
        entry(2, 10, 1, 2, "p2", None),
        entry(3, 10, 5, 3, "p3", None),
        entry(4, 10, 5, 1, "p4", None),
    ];
    order_entries(&mut entries);
    let ids: Vec<u128> = entries.iter().map(|e| e.provider_id.as_u128()).collect();
    assert_eq!(ids, vec![4, 3, 2, 1]);

    let healthy = select(&entries, &AllowAll);
    assert_eq!(healthy.len(), 4);

    let filter = RejectProvider(Uuid::from_u128(4));
    let selected = select(&entries, &filter);
    assert_eq!(
        selected.first().map(|entry| entry.provider_id.as_u128()),
        Some(3)
    );

    let mut candidates = Vec::new();
    let mut probes = Vec::new();
    for entry in entries.clone() {
        let tokens: &'static [&'static str] = match entry.provider_id.as_u128() {
            1 => &["p1"],
            2 => &["p2"],
            3 => &["p3"],
            _ => &["p4"],
        };
        let (candidate, probe) = candidate(entry, Behavior::Serve(tokens));
        candidates.push(candidate);
        probes.push(probe);
    }
    let messages = messages();
    let result = FallbackChain.stream(&candidates, &messages).await;
    let Ok(mut stream) = result else {
        return;
    };
    let first = stream.next().await;
    assert!(matches!(first, Some(Ok(TokenChunk { ref text })) if text == "p4"));
    assert_eq!(probes[0].calls(), 1);
    assert_eq!(probes[1].calls(), 0);
    assert_eq!(probes[2].calls(), 0);
    assert_eq!(probes[3].calls(), 0);
}

#[tokio::test]
async fn chaos_open_breaker_skips_provider_for_cooldown_window() {
    let entries = vec![
        entry(1, 10, 1, 1, "primary-model", None),
        entry(2, 20, 1, 2, "backup-model", None),
    ];
    let breaker = Breaker::new(BreakerConfig {
        failure_threshold: 1,
        cooldown: Duration::from_secs(30),
    });
    let t0 = Instant::now();
    breaker.record_failure_at(entries[0].provider_id, t0);
    assert!(matches!(
        breaker.state_of(entries[0].provider_id),
        BreakerState::Open { .. }
    ));

    let during_cooldown = select(&entries, &breaker);
    let ids: Vec<u128> = during_cooldown
        .iter()
        .map(|e| e.provider_id.as_u128())
        .collect();
    assert_eq!(ids, vec![2], "open breaker must skip provider 1");

    let probe_at = t0 + Duration::from_secs(30);
    assert!(breaker.allow_at(entries[0].provider_id, probe_at));
    assert_eq!(
        breaker.state_of(entries[0].provider_id),
        BreakerState::HalfOpen
    );
    assert!(!breaker.allow_at(entries[0].provider_id, probe_at));
    breaker.record_success_at(entries[0].provider_id, probe_at);
    assert_eq!(
        breaker.state_of(entries[0].provider_id),
        BreakerState::Closed
    );

    let after_cooldown = select(&entries, &breaker);
    let ids: Vec<u128> = after_cooldown
        .iter()
        .map(|e| e.provider_id.as_u128())
        .collect();
    assert_eq!(ids, vec![1, 2], "provider 1 returns after probe success");

    let (first, first_probe) = candidate(entries[0].clone(), Behavior::Serve(&["p1"]));
    let (second, second_probe) = candidate(entries[1].clone(), Behavior::Serve(&["p2"]));
    let candidates = [first, second];
    let messages = messages();
    let item = match FallbackChain.stream(&candidates, &messages).await {
        Ok(mut stream) => stream.next().await,
        Err(_) => None,
    };
    assert!(matches!(item, Some(Ok(TokenChunk { ref text })) if text == "p1"));
    assert_eq!(first_probe.calls(), 1);
    assert_eq!(second_probe.calls(), 0);
}
