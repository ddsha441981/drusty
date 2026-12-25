//! Offline fixture classification tests for the T-043 screening classifier.
//!
//! The cheap model is represented by a scripted `Brain` that returns the
//! classifier JSON the model is prompted to produce for each tracked T-026
//! fixture category. These tests verify the classifier request shape, stream
//! collection, strict JSON parsing, confidence gate, verified-intent gate,
//! latency logging path and T-047 notification update wiring; live model
//! accuracy and provider latency are measured separately when credentials are
//! available.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use domain_core::{CallSession, CallState, DomainEvent, Mode, Trigger, Urgency};
use policy::{
    build_notification, CallContext, CallEvent, Classification, Classifier, ClassifierConfig,
    ClassifierError, ModeKind, OutboxEvent, CLASSIFIER_SYSTEM_PROMPT, DEFAULT_LATENCY_BUDGET_MS,
    MAX_TRANSCRIPT_CHARS,
};
use ports::brain::{Brain, Request as BrainRequest, TokenChunk, TokenStream};
use ports::pii_vault::TenantId;
use ports::BrainError;
use serde::Deserialize;
use uuid::Uuid;

const FIXTURES_JSON: &str = include_str!("../../../scripts/spikes/t026-fixtures.json");
const CLASSIFY_MODEL: &str = "qwen/qwen3.7-flash";

#[derive(Debug, Deserialize)]
struct Fixture {
    category: String,
    text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SeenRequest {
    model: String,
    temperature_bits: Option<u32>,
    system: String,
    user: String,
}

struct ScriptedBrain {
    responses: HashMap<String, String>,
    delay: Duration,
    seen: Mutex<Vec<SeenRequest>>,
}

impl ScriptedBrain {
    fn new(responses: HashMap<String, String>, delay: Duration) -> Self {
        Self {
            responses,
            delay,
            seen: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl Brain for ScriptedBrain {
    async fn stream(&self, req: &BrainRequest<'_>) -> Result<TokenStream, BrainError> {
        let system = req.messages.first().map(|m| m.content).unwrap_or("");
        let user = req.messages.last().map(|m| m.content).unwrap_or("");
        if let Ok(mut seen) = self.seen.lock() {
            seen.push(SeenRequest {
                model: req.model.to_owned(),
                temperature_bits: req.temperature.map(f32::to_bits),
                system: system.to_owned(),
                user: user.to_owned(),
            });
        }
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        let Some(reply) = self.responses.get(user) else {
            return Err(BrainError::ServerError);
        };
        let chunks: Vec<Result<TokenChunk, BrainError>> = vec![Ok(TokenChunk {
            text: reply.clone(),
        })];
        Ok(Box::pin(futures_util::stream::iter(chunks)))
    }
}

fn scripted_response(category: &str) -> String {
    let json = match category {
        "hr" => {
            r#"{"mode_hint":"interview","confidence":0.93,"urgency":"low","verified_intent":true}"#
        }
        "family" => {
            r#"{"mode_hint":"family","confidence":0.91,"urgency":"none","verified_intent":false}"#
        }
        "friend" => {
            r#"{"mode_hint":"friend","confidence":0.87,"urgency":"none","verified_intent":false}"#
        }
        "service" => {
            r#"{"mode_hint":"normal","confidence":0.84,"urgency":"none","verified_intent":false}"#
        }
        "spam" => {
            r#"{"mode_hint":"spam","confidence":0.97,"urgency":"high","verified_intent":false}"#
        }
        _ => {
            r#"{"mode_hint":"anonymous","confidence":0.20,"urgency":"none","verified_intent":false}"#
        }
    };
    // Most fixtures return plain JSON; the service category also exercises
    // fenced/prose output tolerance on one category.
    if category == "service" {
        format!("Here is the classification:\n```json\n{json}\n```")
    } else {
        json.to_owned()
    }
}

fn expected_mode(category: &str) -> Option<ModeKind> {
    match category {
        "hr" => Some(ModeKind::Interview),
        "family" => Some(ModeKind::Family),
        "friend" => Some(ModeKind::Friend),
        "service" => Some(ModeKind::Normal),
        "spam" => Some(ModeKind::Spam),
        _ => None,
    }
}

#[tokio::test]
async fn fixture_set_classifies_expected_modes_with_gated_decisions_and_notifications() {
    let parsed = serde_json::from_str::<Vec<Fixture>>(FIXTURES_JSON);
    assert!(parsed.is_ok());
    let Ok(fixtures) = parsed else {
        return;
    };
    assert_eq!(fixtures.len(), 20);

    let mut responses = HashMap::new();
    for fixture in &fixtures {
        responses.insert(fixture.text.clone(), scripted_response(&fixture.category));
    }
    let brain = Arc::new(ScriptedBrain::new(responses, Duration::from_millis(3)));
    let config = ClassifierConfig::default();
    let built = Classifier::new(brain.clone(), CLASSIFY_MODEL, config.clone());
    assert!(built.is_ok());
    let Ok(classifier) = built else {
        return;
    };

    let mut failures: Vec<String> = Vec::new();
    let mut confusion: HashMap<(ModeKind, ModeKind), usize> = HashMap::new();
    let mut latencies: Vec<u64> = Vec::new();
    let mut category_counts: HashMap<String, usize> = HashMap::new();
    let mut hr_total = 0usize;
    let mut hr_verified = 0usize;
    let mut first_hr: Option<Classification> = None;

    for fixture in &fixtures {
        let Some(expected) = expected_mode(&fixture.category) else {
            failures.push(format!("unknown fixture category: {}", fixture.category));
            continue;
        };
        let result = match classifier.classify(&fixture.text).await {
            Ok(result) => result,
            Err(err) => {
                failures.push(format!("{}: {err}", fixture.category));
                continue;
            }
        };
        let gated = result.classification.gated_mode(None, classifier.config());
        *confusion.entry((expected, gated)).or_insert(0) += 1;
        *category_counts.entry(fixture.category.clone()).or_insert(0) += 1;
        if gated != expected {
            failures.push(format!(
                "{} expected {expected:?} got {gated:?}",
                fixture.category
            ));
        }
        let verification = result
            .classification
            .intent_verification(classifier.config());
        if fixture.category == "hr" {
            hr_total += 1;
            assert!(result.classification.verified_intent);
            if verification.is_verified() {
                hr_verified += 1;
            }
            if first_hr.is_none() {
                first_hr = Some(result.classification.clone());
            }
        } else {
            assert!(!verification.is_verified());
        }
        if fixture.category == "spam" {
            assert_eq!(result.classification.urgency, Some(Urgency::High));
        }
        assert!(result.within_budget);
        latencies.push(result.latency_ms);
    }

    assert!(failures.is_empty(), "fixture failures: {failures:?}");
    assert_eq!(
        confusion
            .get(&(ModeKind::Interview, ModeKind::Interview))
            .copied(),
        Some(4)
    );
    assert_eq!(
        confusion
            .get(&(ModeKind::Family, ModeKind::Family))
            .copied(),
        Some(4)
    );
    assert_eq!(
        confusion
            .get(&(ModeKind::Friend, ModeKind::Friend))
            .copied(),
        Some(4)
    );
    assert_eq!(
        confusion
            .get(&(ModeKind::Normal, ModeKind::Normal))
            .copied(),
        Some(4)
    );
    assert_eq!(
        confusion.get(&(ModeKind::Spam, ModeKind::Spam)).copied(),
        Some(4)
    );
    assert_eq!(category_counts.get("hr").copied(), Some(4));
    assert_eq!(category_counts.get("spam").copied(), Some(4));
    assert_eq!(category_counts.get("family").copied(), Some(4));
    assert_eq!(hr_total, 4);
    assert_eq!(hr_verified, hr_total);

    latencies.sort_unstable();
    let p50 = latencies[latencies.len() / 2];
    assert!(
        p50 <= DEFAULT_LATENCY_BUDGET_MS,
        "p50 {p50} ms exceeded budget"
    );
    assert!(latencies.iter().all(|&ms| ms <= 300));

    if let Ok(seen) = brain.seen.lock() {
        assert_eq!(seen.len(), fixtures.len());
        for request in seen.iter() {
            assert_eq!(request.model, CLASSIFY_MODEL);
            assert_eq!(request.temperature_bits, Some(0.0_f32.to_bits()));
            assert_eq!(request.system, CLASSIFIER_SYSTEM_PROMPT);
            assert!(fixtures.iter().any(|fixture| fixture.text == request.user));
        }
    }

    let Some(hr) = first_hr else {
        return;
    };
    let mut session = CallSession::start().0;
    assert!(session.apply(Trigger::GreetingComplete).is_ok());
    let applied = hr.apply_to_session(&mut session, classifier.config());
    assert!(applied.is_ok());
    let Ok(events) = applied else {
        return;
    };
    assert!(events.contains(&DomainEvent::ModeDetected(Mode::Interview)));
    assert!(events.contains(&DomainEvent::UrgencyAlarm(Urgency::Low)));
    assert_eq!(session.mode(), Some(Mode::Interview));

    let Some(mode_event) = events
        .iter()
        .copied()
        .find(|event| matches!(event, DomainEvent::ModeDetected(_)))
    else {
        return;
    };
    let Ok(ctx) = CallContext::new("CA-T043", "CALLER-2", None, "98xxxx3210") else {
        return;
    };
    let item = OutboxEvent {
        tenant_id: TenantId::new(Uuid::from_u128(1)),
        event: CallEvent::from_domain(&ctx, mode_event),
    };
    let Some(notification) = build_notification(&item) else {
        return;
    };
    assert_eq!(notification.call_sid, "CA-T043");
    assert_eq!(
        notification.data.get("event").map(String::as_str),
        Some("mode_detected")
    );
    assert_eq!(
        notification.data.get("update").map(String::as_str),
        Some("true")
    );
    assert_eq!(
        notification.data.get("mode").map(String::as_str),
        Some("interview")
    );
}

#[tokio::test]
async fn low_confidence_result_stays_in_current_or_anonymous_mode() {
    let text = "ambiguous caller speech";
    let mut responses = HashMap::new();
    responses.insert(
        text.to_owned(),
        r#"{"mode_hint":"spam","confidence":0.35,"urgency":"high","verified_intent":true}"#
            .to_owned(),
    );
    let brain = Arc::new(ScriptedBrain::new(responses, Duration::ZERO));
    let config = ClassifierConfig::default();
    let built = Classifier::new(brain, CLASSIFY_MODEL, config.clone());
    assert!(built.is_ok());
    let Ok(classifier) = built else {
        return;
    };
    let result = classifier.classify(text).await;
    assert!(result.is_ok());
    let Ok(result) = result else {
        return;
    };
    let classification = result.classification;
    assert!(!classification.passes_gate(&config));
    assert_eq!(
        classification.gated_mode(None, &config),
        ModeKind::Anonymous
    );
    assert_eq!(
        classification.gated_mode(Some(ModeKind::Interview), &config),
        ModeKind::Interview
    );
    assert_eq!(classification.effective_urgency(&config), None);
    assert!(!classification.intent_verification(&config).is_verified());

    let mut screening = CallSession::start().0;
    assert!(screening.apply(Trigger::GreetingComplete).is_ok());
    assert_eq!(screening.state(), CallState::Screening);
    let applied = classification.apply_to_session(&mut screening, &config);
    assert_eq!(
        applied,
        Ok(vec![DomainEvent::ModeDetected(Mode::Anonymous)])
    );
    assert_eq!(screening.mode(), Some(Mode::Anonymous));
    assert_eq!(screening.state(), CallState::Conversing);

    let mut talking = CallSession::start().0;
    assert!(talking.apply(Trigger::GreetingComplete).is_ok());
    assert!(talking.apply(Trigger::ModeClassified(Mode::Normal)).is_ok());
    let applied = classification.apply_to_session(&mut talking, &config);
    assert_eq!(applied, Ok(vec![DomainEvent::ModeDetected(Mode::Normal)]));
    assert_eq!(talking.mode(), Some(Mode::Normal));
}

#[tokio::test]
async fn classifier_rejects_invalid_input_output_and_config() {
    assert!(Classifier::new(
        Arc::new(ScriptedBrain::new(HashMap::new(), Duration::ZERO)),
        "  ",
        ClassifierConfig::default()
    )
    .is_err());
    let bad_config = ClassifierConfig {
        min_confidence: 0.0,
        ..ClassifierConfig::default()
    };
    assert!(Classifier::new(
        Arc::new(ScriptedBrain::new(HashMap::new(), Duration::ZERO)),
        CLASSIFY_MODEL,
        bad_config
    )
    .is_err());

    let mut responses = HashMap::new();
    responses.insert(
        "invalid json reply".to_owned(),
        "the model rambled without json".to_owned(),
    );
    responses.insert(
        "too long reply".to_owned(),
        "x".repeat(MAX_TRANSCRIPT_CHARS),
    );
    let brain = Arc::new(ScriptedBrain::new(responses, Duration::ZERO));
    let built = Classifier::new(brain, CLASSIFY_MODEL, ClassifierConfig::default());
    assert!(built.is_ok());
    let Ok(classifier) = built else {
        return;
    };
    assert_eq!(
        classifier.classify("   ").await.err(),
        Some(ClassifierError::InvalidTranscript("empty"))
    );
    let long_transcript = "a".repeat(MAX_TRANSCRIPT_CHARS + 1);
    assert_eq!(
        classifier.classify(&long_transcript).await.err(),
        Some(ClassifierError::InvalidTranscript("too long"))
    );
    assert!(matches!(
        classifier.classify("unknown transcript").await,
        Err(ClassifierError::Brain(BrainError::ServerError))
    ));
    assert_eq!(
        classifier.classify("invalid json reply").await.err(),
        Some(ClassifierError::InvalidResponse("json"))
    );
    assert_eq!(
        classifier.classify("too long reply").await.err(),
        Some(ClassifierError::InvalidResponse("too long"))
    );
}
