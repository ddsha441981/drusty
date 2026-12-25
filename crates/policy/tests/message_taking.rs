//! Scripted urgency fixtures for message taking (T-053): per-turn cheap-tier
//! scoring, threshold alarms mapped to the ALARMS-channel push through the
//! FakeFcm mock, structured capture completion and zero auto-transfer. No
//! database required.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use domain_core::{CallSession, CallState, Decision, DomainEvent, Mode, Trigger, Urgency};
use fcm::FakeFcm;
use futures_util::stream;
use policy::{
    AlarmThreshold, CallContext, CallEvent, MessageConfig, MessageError, MessageTaking,
    NotificationDispatcher, OutboxEvent, UrgencyScorer, URGENCY_SYSTEM_PROMPT,
};
use ports::notify::Notification;
use ports::pii_vault::TenantId;
use ports::{Brain, BrainError, BrainRequest, Role, TokenChunk, TokenStream};
use uuid::Uuid;

const CALL_SID: &str = "CA-053";
const MODEL: &str = "qwen/qwen3.7-flash";

#[derive(Debug, Clone, PartialEq)]
struct SeenRequest {
    model: String,
    temperature: Option<f32>,
    system: String,
    user: String,
}

struct ScriptedBrain {
    replies: Mutex<VecDeque<Result<String, BrainError>>>,
    seen: Mutex<Vec<SeenRequest>>,
}

impl ScriptedBrain {
    fn new(replies: Vec<Result<String, BrainError>>) -> Self {
        Self {
            replies: Mutex::new(VecDeque::from(replies)),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn seen(&self) -> Vec<SeenRequest> {
        match self.seen.lock() {
            Ok(list) => list.clone(),
            Err(_) => Vec::new(),
        }
    }
}

#[async_trait]
impl Brain for ScriptedBrain {
    async fn stream(&self, req: &BrainRequest<'_>) -> Result<TokenStream, BrainError> {
        let system = req
            .messages
            .iter()
            .find(|message| message.role == Role::System)
            .map(|message| message.content.to_owned())
            .unwrap_or_default();
        let user = req
            .messages
            .iter()
            .find(|message| message.role == Role::User)
            .map(|message| message.content.to_owned())
            .unwrap_or_default();
        match self.seen.lock() {
            Ok(mut seen) => seen.push(SeenRequest {
                model: req.model.to_owned(),
                temperature: req.temperature,
                system,
                user,
            }),
            Err(_) => return Err(BrainError::ServerError),
        }
        let reply = match self.replies.lock() {
            Ok(mut replies) => replies
                .pop_front()
                .unwrap_or(Err(BrainError::StreamDropped)),
            Err(_) => return Err(BrainError::ServerError),
        };
        match reply {
            Ok(text) => Ok(Box::pin(stream::iter(vec![Ok(TokenChunk { text })]))),
            Err(err) => Err(err),
        }
    }
}

fn context() -> Option<CallContext> {
    CallContext::new(
        CALL_SID,
        "CALLER-4",
        Some("Family".to_owned()),
        "97xxxx3435",
    )
    .ok()
}

fn taking_session() -> Option<CallSession> {
    let (mut session, _) = CallSession::start();
    session.apply(Trigger::GreetingComplete).ok()?;
    session.apply(Trigger::ModeClassified(Mode::Normal)).ok()?;
    session.apply(Trigger::Decide(Decision::TakeMessage)).ok()?;
    Some(session)
}

fn write_line(line: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

async fn dispatch(
    ctx: &CallContext,
    events: &[DomainEvent],
    fake: &Arc<FakeFcm>,
) -> Result<Vec<Notification>, policy::EventError> {
    let dispatcher = NotificationDispatcher::new(fake.clone());
    for event in events {
        let item = OutboxEvent {
            tenant_id: TenantId::new(Uuid::from_u128(1)),
            event: CallEvent::from_domain(ctx, *event),
        };
        let sent = dispatcher.dispatch(&item).await?;
        write_line(&format!(
            "urgency fixture event: domain={event:?} kind={} push_sent={sent}",
            item.event.kind.as_str()
        ));
    }
    Ok(fake.sent())
}

#[tokio::test]
async fn high_urgency_turn_fires_alarm_push_dedupes_and_completes_message(
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(ctx) = context() else {
        return Ok(());
    };
    let Some(mut session) = taking_session() else {
        return Ok(());
    };
    let brain = Arc::new(ScriptedBrain::new(vec![
        Ok(r#"{"urgency":"high"}"#.to_owned()),
        Ok(r#"{"urgency":"high"}"#.to_owned()),
        Ok(r#"{"urgency":"low"}"#.to_owned()),
    ]));
    let config = MessageConfig::default();
    let scorer = UrgencyScorer::new(brain.clone(), MODEL, config.clone())?;
    assert_eq!(scorer.config().alarm_threshold, AlarmThreshold::High);
    let mut flow = MessageTaking::new(ctx.clone(), config)?;
    let fake = Arc::new(FakeFcm::new());

    flow.capture_reason("Payment deadline missed today")?;
    flow.capture_callback_pref("Call back immediately")?;

    let first = flow
        .score_turn(
            &scorer,
            &mut session,
            "Bhai payment aaj miss ho gaya, urgent call karo",
        )
        .await?;
    assert_eq!(first, vec![DomainEvent::UrgencyAlarm(Urgency::High)]);
    assert_eq!(session.state(), CallState::TakingMessage);
    let sent = dispatch(&ctx, &first, &fake).await?;
    assert_eq!(sent.len(), 1);
    if let [alarm] = sent.as_slice() {
        assert_eq!(alarm.call_sid, CALL_SID);
        assert_eq!(alarm.title, "Urgency alarm — High");
        assert_eq!(alarm.body, "Family · CALLER-4 · 97xxxx3435");
        assert_eq!(
            alarm.data.get("event").map(String::as_str),
            Some("urgency_alarm")
        );
        assert_eq!(
            alarm.data.get("channel").map(String::as_str),
            Some("alarms")
        );
        assert_eq!(alarm.data.get("urgency").map(String::as_str), Some("high"));
        assert_eq!(alarm.data.get("update").map(String::as_str), Some("false"));
        write_line(&format!(
            "alarm notification: call_sid={} title={:?} data={:?}",
            alarm.call_sid, alarm.title, alarm.data
        ));
    }

    // Repeated high score is below escalation: no duplicate alarm push.
    let second = flow
        .score_turn(&scorer, &mut session, "Haan urgent hai, please call karo")
        .await?;
    assert!(second.is_empty());
    assert_eq!(fake.sent().len(), 1);
    // Lower follow-up updates nothing alarm-related; max urgency stays High.
    let third = flow
        .score_turn(&scorer, &mut session, "Cashback bhi check kar lena")
        .await?;
    assert!(third.is_empty());
    assert_eq!(flow.urgency_max(), Some(Urgency::High));

    let outcome = flow.complete(&mut session)?;
    assert_eq!(
        outcome.events,
        vec![DomainEvent::MessageTaken, DomainEvent::CallEnded]
    );
    assert_eq!(session.state(), CallState::Ended);
    assert!(outcome
        .events
        .iter()
        .all(|event| !matches!(event, DomainEvent::TransferRequested)));
    assert_eq!(outcome.message.call_sid, CALL_SID);
    assert_eq!(outcome.message.alias, "CALLER-4");
    assert_eq!(outcome.message.label.as_deref(), Some("Family"));
    assert_eq!(outcome.message.masked, "97xxxx3435");
    assert_eq!(outcome.message.reason, "Payment deadline missed today");
    assert_eq!(outcome.message.callback_pref, "Call back immediately");
    assert_eq!(outcome.message.urgency, Some(Urgency::High));
    write_line(&format!(
        "captured message: call_sid={} alias={} reason={:?} callback_pref={:?} urgency={:?}",
        outcome.message.call_sid,
        outcome.message.alias,
        outcome.message.reason,
        outcome.message.callback_pref,
        outcome.message.urgency
    ));

    let seen = brain.seen();
    assert_eq!(seen.len(), 3);
    assert!(seen.iter().all(|req| req.model == MODEL
        && req.temperature == Some(0.0)
        && req.system == URGENCY_SYSTEM_PROMPT
        && !req.user.contains("9876543210")));
    if let [first_req, _, _] = seen.as_slice() {
        assert_eq!(
            first_req.user,
            "Bhai payment aaj miss ho gaya, urgent call karo"
        );
    }
    Ok(())
}

#[tokio::test]
async fn threshold_controls_alarms_and_medium_escalates_to_high(
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(ctx) = context() else {
        return Ok(());
    };
    // High threshold: low/medium/none never alarm, max urgency still tracked.
    let Some(mut quiet_session) = taking_session() else {
        return Ok(());
    };
    let quiet_brain = Arc::new(ScriptedBrain::new(vec![
        Ok(r#"{"urgency":"low"}"#.to_owned()),
        Ok(r#"{"urgency":"medium"}"#.to_owned()),
        Ok(r#"{"urgency":"none"}"#.to_owned()),
    ]));
    let high_config = MessageConfig::default();
    let quiet_scorer = UrgencyScorer::new(quiet_brain, MODEL, high_config.clone())?;
    let mut quiet_flow = MessageTaking::new(ctx.clone(), high_config)?;
    let fake = Arc::new(FakeFcm::new());
    for turn in ["routine please", "time sensitive", "thanks"] {
        let events = quiet_flow
            .score_turn(&quiet_scorer, &mut quiet_session, turn)
            .await?;
        assert!(events.is_empty(), "high threshold alarmed on {turn}");
        let _ = dispatch(&ctx, &events, &fake).await?;
    }
    assert!(fake.sent().is_empty());
    assert_eq!(quiet_flow.urgency_max(), Some(Urgency::Medium));
    quiet_flow.capture_reason("Time-sensitive delivery question")?;
    quiet_flow.capture_callback_pref("Evening")?;
    let completed = quiet_flow.complete(&mut quiet_session)?;
    assert_eq!(completed.message.urgency, Some(Urgency::Medium));

    // Medium threshold: medium fires, then high escalates; repeat high dedupes.
    let Some(mut session) = taking_session() else {
        return Ok(());
    };
    let brain = Arc::new(ScriptedBrain::new(vec![
        Ok(r#"{"urgency":"medium"}"#.to_owned()),
        Ok(r#"{"urgency":"high"}"#.to_owned()),
        Ok(r#"{"urgency":"high"}"#.to_owned()),
    ]));
    let config = MessageConfig::from_json(&serde_json::json!({
        "alarm_threshold": "medium"
    }))?;
    let scorer = UrgencyScorer::new(brain, MODEL, config.clone())?;
    let mut flow = MessageTaking::new(ctx.clone(), config)?;
    let fake = Arc::new(FakeFcm::new());
    let first = flow
        .score_turn(&scorer, &mut session, "Delivery tomorrow")
        .await?;
    assert_eq!(first, vec![DomainEvent::UrgencyAlarm(Urgency::Medium)]);
    let _ = dispatch(&ctx, &first, &fake).await?;
    let second = flow
        .score_turn(&scorer, &mut session, "Actually it is an emergency")
        .await?;
    assert_eq!(second, vec![DomainEvent::UrgencyAlarm(Urgency::High)]);
    let _ = dispatch(&ctx, &second, &fake).await?;
    let third = flow
        .score_turn(&scorer, &mut session, "Still emergency")
        .await?;
    assert!(third.is_empty());
    let sent = fake.sent();
    assert_eq!(sent.len(), 2);
    let titles: Vec<&str> = sent.iter().map(|n| n.title.as_str()).collect();
    assert_eq!(
        titles,
        vec!["Urgency alarm — Medium", "Urgency alarm — High"]
    );
    assert!(sent.iter().all(|n| n
        .data
        .get("channel")
        .is_some_and(|channel| channel == "alarms")));
    Ok(())
}

#[tokio::test]
async fn invalid_score_brain_error_and_raw_turn_fail_without_events(
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(ctx) = context() else {
        return Ok(());
    };
    let Some(mut session) = taking_session() else {
        return Ok(());
    };
    let brain = Arc::new(ScriptedBrain::new(vec![
        Ok("not json".to_owned()),
        Err(BrainError::Timeout),
        Ok(r#"{"urgency":"high"}"#.to_owned()),
    ]));
    let config = MessageConfig::default();
    let scorer = UrgencyScorer::new(brain.clone(), MODEL, config.clone())?;
    let mut flow = MessageTaking::new(ctx, config)?;
    let fake = Arc::new(FakeFcm::new());

    let bad = flow.score_turn(&scorer, &mut session, "hello").await;
    assert!(matches!(bad, Err(MessageError::InvalidResponse(_))));
    let failed = flow.score_turn(&scorer, &mut session, "hello again").await;
    assert_eq!(failed, Err(MessageError::Brain(BrainError::Timeout)));
    let raw = flow
        .score_turn(&scorer, &mut session, "call me on 9876543210")
        .await;
    assert!(matches!(raw, Err(MessageError::InvalidTurn(_))));
    assert_eq!(brain.seen().len(), 2, "raw turn must not reach the model");
    assert!(fake.sent().is_empty());
    assert_eq!(session.state(), CallState::TakingMessage);
    assert_eq!(flow.urgency_max(), None);
    Ok(())
}

#[tokio::test]
async fn message_flow_never_emits_transfer_events() -> Result<(), Box<dyn std::error::Error>> {
    let Some(ctx) = context() else {
        return Ok(());
    };
    let Some(mut session) = taking_session() else {
        return Ok(());
    };
    let brain = Arc::new(ScriptedBrain::new(vec![
        Ok(r#"{"urgency":"high"}"#.to_owned()),
        Ok(r#"{"urgency":"medium"}"#.to_owned()),
    ]));
    let config = MessageConfig::from_json(&serde_json::json!({
        "alarm_threshold": "low"
    }))?;
    let scorer = UrgencyScorer::new(brain, MODEL, config.clone())?;
    let mut flow = MessageTaking::new(ctx, config)?;
    flow.capture_reason("Message only")?;
    flow.capture_callback_pref("Tomorrow")?;
    let mut all = Vec::new();
    for turn in ["urgent", "medium"] {
        all.extend(flow.score_turn(&scorer, &mut session, turn).await?);
    }
    let outcome = flow.complete(&mut session)?;
    all.extend(outcome.events);
    assert!(!all.contains(&DomainEvent::TransferRequested));
    assert!(all
        .iter()
        .all(|event| !matches!(event, DomainEvent::TransferRequested)));
    assert_eq!(session.state(), CallState::Ended);
    Ok(())
}
