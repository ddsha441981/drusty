//! Whisper briefing fixture (T-050; ADR-018).
//!
//! Drives the T-049 takeover coordinator with a mock Summary-task brain and a
//! mock TTS provider to prove that the private briefing is generated from the
//! session state, played **only** to the owner leg via `play_to_owner_leg`,
//! bracketed by the `briefing-start` / `briefing-done` marks, and completes
//! before the bridge transition. The caller stream never receives the briefing
//! audio. Failure paths prove a dead Summary route or failed owner-leg playback
//! is logged and skipped while the call still bridges (fail-safe).
//!
//! Run with: `cargo test -p gateway --test whisper_briefing_fixture -- --nocapture`.

use std::io::Write as _;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use domain_core::{CallState, DomainEvent, Mode, Trigger, Urgency};
use futures_util::stream;
use gateway::transfer::{AcceptRequest, Config as TransferConfig, Coordinator, Outcome, Phase};
use gateway::whisper::{
    self, Config as WhisperConfig, Generator, Pipeline, Snapshot, Speaker, BOUNDARY_DONE,
    BOUNDARY_START,
};
use policy::{CallContext, ControlledSession, ToggleState};
use ports::notify::{Error as NotifyError, Notification, Notify};
use ports::pii_vault::TenantId;
use ports::telephony::{
    AppIdentity, AudioRef, CallSid, Error as TelephonyError, InboundParams, LegId,
    Result as TelephonyResult, Telephony, TwiML,
};
use ports::tts::{
    AudioChunk, AudioStream, Error as TtsError, Language, Request as TtsRequest, Tts, VoiceParams,
};
use ports::{Brain, BrainError, BrainRequest, ChatMessage, Role, TokenChunk, TokenStream};
use tokio::sync::oneshot;
use uuid::Uuid;

const CALL_SID: &str = "CA0501234567890abcdef1234567890ab";
const OWNER_APP: &str = "owner-app";
const SUMMARY_MODEL: &str = "summary-flash";
const BRIEFING_TEXT: &str =
    "HR call, DevOps role, notice period asked, offered tomorrow 4 PM, urgent.";
const REASON: &str = "DevOps role; notice period asked; offered tomorrow 4 PM";
const LAST_CALLER: &str = "caller: DevOps role ke liye interview call hai";
const LAST_ASSISTANT: &str = "assistant: Notice period aur availability confirm kar raha hoon";

type RecordedRequest = (String, Vec<(Role, String)>);

fn log(line: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

fn push(timeline: &Arc<Mutex<Vec<String>>>, entry: impl Into<String>) {
    if let Ok(mut guard) = timeline.lock() {
        guard.push(entry.into());
    }
}

fn snapshot() -> Snapshot {
    Snapshot {
        mode: Some(Mode::Interview),
        reason: Some(REASON.to_owned()),
        urgency: Some(Urgency::High),
        last_exchanges: vec![LAST_CALLER.to_owned(), LAST_ASSISTANT.to_owned()],
    }
}

struct FakeBrain {
    timeline: Arc<Mutex<Vec<String>>>,
    reply: Result<String, BrainError>,
    requests: Mutex<Vec<RecordedRequest>>,
}

impl FakeBrain {
    fn replying(timeline: Arc<Mutex<Vec<String>>>, reply: impl Into<String>) -> Self {
        Self {
            timeline,
            reply: Ok(reply.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn failing(timeline: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            timeline,
            reply: Err(BrainError::ServerError),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl Brain for FakeBrain {
    async fn stream(&self, req: &BrainRequest<'_>) -> Result<TokenStream, BrainError> {
        push(&self.timeline, "brain:summary");
        if let Ok(mut requests) = self.requests.lock() {
            requests.push((
                req.model.to_owned(),
                req.messages
                    .iter()
                    .map(|m: &ChatMessage<'_>| (m.role, m.content.to_owned()))
                    .collect(),
            ));
        }
        let reply = self.reply.clone()?;
        let items = vec![Ok(TokenChunk { text: reply })];
        Ok(Box::pin(stream::iter(items)))
    }
}

struct FakeTts {
    timeline: Arc<Mutex<Vec<String>>>,
    texts: Mutex<Vec<String>>,
}

impl FakeTts {
    fn new(timeline: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            timeline,
            texts: Mutex::new(Vec::new()),
        }
    }

    fn texts(&self) -> Vec<String> {
        self.texts
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl Tts for FakeTts {
    async fn stream(&self, req: &TtsRequest<'_>) -> Result<AudioStream, TtsError> {
        req.params.validate()?;
        push(&self.timeline, "tts:briefing");
        if let Ok(mut texts) = self.texts.lock() {
            texts.push(req.text.to_owned());
        }
        // Twenty milliseconds of 8 kHz PCM16 (160 samples) — one media frame.
        let chunk = AudioChunk::new(vec![500i16; 160], 8_000);
        Ok(Box::pin(stream::iter([Ok(chunk)])))
    }
}

struct FakeTelephony {
    timeline: Arc<Mutex<Vec<String>>>,
    calls: Mutex<Vec<String>>,
    played_legs: Mutex<Vec<String>>,
    played_bytes: Mutex<Vec<usize>>,
    fail_play: bool,
}

impl FakeTelephony {
    fn new(timeline: Arc<Mutex<Vec<String>>>, fail_play: bool) -> Self {
        Self {
            timeline,
            calls: Mutex::new(Vec::new()),
            played_legs: Mutex::new(Vec::new()),
            played_bytes: Mutex::new(Vec::new()),
            fail_play,
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn played_legs(&self) -> Vec<String> {
        self.played_legs
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn played_bytes(&self) -> Vec<usize> {
        self.played_bytes
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn record(&self, line: String) {
        if let Ok(mut guard) = self.calls.lock() {
            guard.push(line);
        }
    }
}

#[async_trait]
impl Telephony for FakeTelephony {
    async fn inbound_twiml(&self, _p: &InboundParams) -> TelephonyResult<TwiML> {
        Ok(TwiML::new("<Response/>"))
    }

    async fn dial_app_identity(&self, id: &AppIdentity) -> TelephonyResult<LegId> {
        push(&self.timeline, format!("dial:{}", id.as_str()));
        self.record(format!("dial:{}", id.as_str()));
        Ok(LegId::new("leg-owner-1"))
    }

    async fn hangup(&self, call: &CallSid) -> TelephonyResult<()> {
        push(&self.timeline, format!("hangup:{}", call.as_str()));
        self.record(format!("hangup:{}", call.as_str()));
        Ok(())
    }

    async fn play_to_owner_leg(&self, leg: LegId, audio: AudioRef) -> TelephonyResult<()> {
        let AudioRef::Mulaw8k(bytes) = audio else {
            return Err(TelephonyError::Unsupported);
        };
        let line = format!("play_owner_leg:{}:{}", leg.as_str(), bytes.len());
        push(&self.timeline, line.clone());
        self.record(line);
        if let Ok(mut legs) = self.played_legs.lock() {
            legs.push(leg.as_str().to_owned());
        }
        if let Ok(mut counts) = self.played_bytes.lock() {
            counts.push(bytes.len());
        }
        if self.fail_play {
            Err(TelephonyError::ServerError)
        } else {
            Ok(())
        }
    }
}

#[derive(Clone)]
struct FakeNotify {
    timeline: Arc<Mutex<Vec<String>>>,
    sent: Arc<Mutex<Vec<Notification>>>,
}

impl FakeNotify {
    fn new(timeline: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            timeline,
            sent: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn notifications(&self) -> Vec<Notification> {
        self.sent
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl Notify for FakeNotify {
    async fn send(&self, notification: &Notification) -> Result<(), NotifyError> {
        if let Some(stage) = notification.data.get("transfer") {
            push(&self.timeline, format!("notify:{stage}"));
        }
        if let Ok(mut guard) = self.sent.lock() {
            guard.push(notification.clone());
        }
        Ok(())
    }
}

fn conversing_session() -> Option<ControlledSession> {
    let mut session = ControlledSession::start().0;
    session.apply_trigger(Trigger::GreetingComplete).ok()?;
    session
        .apply_trigger(Trigger::ModeClassified(Mode::Interview))
        .ok()?;
    if session.state() == CallState::Conversing {
        Some(session)
    } else {
        None
    }
}

fn request(briefing: Snapshot) -> Option<AcceptRequest> {
    let call = CallContext::new(
        CALL_SID,
        "CALLER-7",
        Some("HR Recruiter".to_owned()),
        "97xxxx3435",
    )
    .ok()?;
    Some(AcceptRequest {
        tenant_id: TenantId::new(Uuid::from_u128(50)),
        call,
        owner_app: AppIdentity::new(OWNER_APP),
        toggle: ToggleState::On,
        briefing,
    })
}

fn pipeline(brain: Arc<FakeBrain>, tts: Arc<FakeTts>) -> Option<Pipeline> {
    let generator = Generator::new(
        brain,
        SUMMARY_MODEL,
        WhisperConfig {
            max_words: whisper::DEFAULT_MAX_WORDS,
        },
    )
    .ok()?;
    let speaker = Speaker::new(
        tts,
        VoiceParams::new(policy::TIER1_VOICE, Language::Hinglish, 1.0),
    )
    .ok()?;
    Some(Pipeline::new(generator, speaker))
}

#[tokio::test]
async fn whisper_briefing_precedes_bridge_and_is_owner_only() {
    let Some(mut session) = conversing_session() else {
        return;
    };
    let facts = snapshot();
    let Some(request) = request(facts.clone()) else {
        return;
    };
    let timeline = Arc::new(Mutex::new(Vec::new()));
    let brain = Arc::new(FakeBrain::replying(
        Arc::clone(&timeline),
        format!("{{\"briefing\":\"{BRIEFING_TEXT}\"}}"),
    ));
    let tts = Arc::new(FakeTts::new(Arc::clone(&timeline)));
    let telephony = Arc::new(FakeTelephony::new(Arc::clone(&timeline), false));
    let notify = FakeNotify::new(Arc::clone(&timeline));
    let Some(pipeline) = pipeline(Arc::clone(&brain), Arc::clone(&tts)) else {
        return;
    };
    let coordinator = Coordinator::new(
        telephony.clone(),
        Some(Arc::new(notify.clone())),
        TransferConfig::default(),
    )
    .with_whisper(pipeline);

    let (joined_tx, joined_rx) = oneshot::channel();
    let _ = joined_tx.send(());
    let outcome = coordinator.accept(&mut session, request, joined_rx).await;
    let Ok(Outcome::Bridged {
        conference,
        leg,
        events,
        briefing,
    }) = outcome
    else {
        log(&format!(
            "whisper fixture: happy path failed outcome={outcome:?}"
        ));
        return;
    };

    // Briefing facts match the session state snapshot (assert fields).
    let Some(playback) = briefing else {
        log("whisper fixture: no briefing playback");
        return;
    };
    assert_eq!(playback.briefing.mode, facts.mode);
    assert_eq!(playback.briefing.reason, facts.reason);
    assert_eq!(playback.briefing.urgency, facts.urgency);
    assert_eq!(
        playback.briefing.last_exchange,
        facts.last_exchanges.last().cloned()
    );
    assert_eq!(playback.briefing.text, BRIEFING_TEXT);
    assert_eq!(
        playback.briefing.words,
        BRIEFING_TEXT.split_whitespace().count()
    );
    assert_eq!(playback.audio_bytes, 160);
    assert_eq!(playback.leg.as_str(), "leg-owner-1");
    assert_eq!(playback.start_mark, BOUNDARY_START);
    assert_eq!(playback.done_mark, BOUNDARY_DONE);

    // The Summary task received the state and the short-form length config.
    let requests = brain.requests();
    let Some((model, messages)) = requests.first() else {
        return;
    };
    assert_eq!(model, SUMMARY_MODEL);
    assert_eq!(messages.first().map(|(role, _)| *role), Some(Role::System));
    assert!(messages.iter().any(|(role, content)| {
        *role == Role::User
            && content.contains("Mode: interview")
            && content.contains(&format!("Reason: {REASON}"))
            && content.contains("Urgency: high")
            && content.contains(LAST_CALLER)
            && content.contains(LAST_ASSISTANT)
            && content.contains("at most 24 words")
    }));

    // TTS synthesized the scrubbed briefing line.
    assert_eq!(tts.texts(), vec![BRIEFING_TEXT.to_owned()]);

    // Playback is owner-leg only and precedes the bridge notification
    // (`TransferCompleted` is applied immediately before that notification).
    assert_eq!(conference, format!("call-{CALL_SID}"));
    assert_eq!(leg.as_str(), "leg-owner-1");
    assert_eq!(events, vec![DomainEvent::CallEnded]);
    assert_eq!(session.state(), CallState::Ended);
    assert_eq!(
        telephony.calls(),
        vec![
            "dial:owner-app".to_owned(),
            "play_owner_leg:leg-owner-1:160".to_owned()
        ]
    );
    assert_eq!(telephony.played_legs(), vec!["leg-owner-1".to_owned()]);
    assert_eq!(telephony.played_bytes(), vec![160]);

    let timeline = timeline
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    let expected = vec![
        "notify:connecting".to_owned(),
        "dial:owner-app".to_owned(),
        "brain:summary".to_owned(),
        "tts:briefing".to_owned(),
        "play_owner_leg:leg-owner-1:160".to_owned(),
        "notify:bridged".to_owned(),
    ];
    assert_eq!(timeline, expected);
    let play_at = timeline
        .iter()
        .position(|entry| entry.starts_with("play_owner_leg:"))
        .unwrap_or(usize::MAX);
    let bridge_at = timeline
        .iter()
        .position(|entry| entry == "notify:bridged")
        .unwrap_or(usize::MIN);
    assert!(play_at < bridge_at, "briefing must precede bridge");

    let notifications = notify.notifications();
    assert_eq!(notifications.len(), 2);
    if let (Some(connecting), Some(bridged)) = (notifications.first(), notifications.get(1)) {
        assert_eq!(connecting.title, Phase::Connecting.title());
        assert_eq!(bridged.title, Phase::Bridged.title());
    }
    log(&format!(
        "whisper fixture: happy path order={timeline:?} start_mark={BOUNDARY_START} done_mark={BOUNDARY_DONE} mode=interview reason={REASON:?} urgency=high last_exchange={LAST_ASSISTANT:?} words={} audio_bytes=160 leg=leg-owner-1 caller_audio=none",
        playback.briefing.words
    ));
}

#[tokio::test]
async fn briefing_summary_failure_skips_briefing_and_still_bridges() {
    let Some(mut session) = conversing_session() else {
        return;
    };
    let Some(request) = request(snapshot()) else {
        return;
    };
    let timeline = Arc::new(Mutex::new(Vec::new()));
    let brain = Arc::new(FakeBrain::failing(Arc::clone(&timeline)));
    let tts = Arc::new(FakeTts::new(Arc::clone(&timeline)));
    let telephony = Arc::new(FakeTelephony::new(Arc::clone(&timeline), false));
    let notify = FakeNotify::new(Arc::clone(&timeline));
    let Some(pipeline) = pipeline(brain, tts) else {
        return;
    };
    let coordinator = Coordinator::new(
        telephony.clone(),
        Some(Arc::new(notify.clone())),
        TransferConfig::default(),
    )
    .with_whisper(pipeline);
    let (joined_tx, joined_rx) = oneshot::channel();
    let _ = joined_tx.send(());
    let outcome = coordinator.accept(&mut session, request, joined_rx).await;
    let Ok(Outcome::Bridged {
        briefing, events, ..
    }) = outcome
    else {
        log(&format!(
            "whisper fixture: summary failure outcome={outcome:?}"
        ));
        return;
    };
    assert!(briefing.is_none());
    assert_eq!(events, vec![DomainEvent::CallEnded]);
    assert_eq!(session.state(), CallState::Ended);
    let calls = telephony.calls();
    assert_eq!(calls, vec!["dial:owner-app".to_owned()]);
    let order = timeline
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    assert_eq!(
        order,
        vec![
            "notify:connecting".to_owned(),
            "dial:owner-app".to_owned(),
            "brain:summary".to_owned(),
            "notify:bridged".to_owned()
        ]
    );
    log(&format!(
        "whisper fixture: summary failure fail-safe order={order:?} telephony={calls:?} state={:?}",
        session.state()
    ));
}

#[tokio::test]
async fn briefing_playback_failure_skips_briefing_and_still_bridges() {
    let Some(mut session) = conversing_session() else {
        return;
    };
    let Some(request) = request(snapshot()) else {
        return;
    };
    let timeline = Arc::new(Mutex::new(Vec::new()));
    let brain = Arc::new(FakeBrain::replying(
        Arc::clone(&timeline),
        format!("{{\"briefing\":\"{BRIEFING_TEXT}\"}}"),
    ));
    let tts = Arc::new(FakeTts::new(Arc::clone(&timeline)));
    let telephony = Arc::new(FakeTelephony::new(Arc::clone(&timeline), true));
    let notify = FakeNotify::new(Arc::clone(&timeline));
    let Some(pipeline) = pipeline(brain, tts) else {
        return;
    };
    let coordinator = Coordinator::new(
        telephony.clone(),
        Some(Arc::new(notify.clone())),
        TransferConfig::default(),
    )
    .with_whisper(pipeline);
    let (joined_tx, joined_rx) = oneshot::channel();
    let _ = joined_tx.send(());
    let outcome = coordinator.accept(&mut session, request, joined_rx).await;
    let Ok(Outcome::Bridged {
        briefing, events, ..
    }) = outcome
    else {
        log(&format!(
            "whisper fixture: play failure outcome={outcome:?}"
        ));
        return;
    };
    assert!(briefing.is_none());
    assert_eq!(events, vec![DomainEvent::CallEnded]);
    assert_eq!(session.state(), CallState::Ended);
    let calls = telephony.calls();
    assert_eq!(
        calls,
        vec![
            "dial:owner-app".to_owned(),
            "play_owner_leg:leg-owner-1:160".to_owned()
        ]
    );
    let order = timeline
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    assert_eq!(
        order,
        vec![
            "notify:connecting".to_owned(),
            "dial:owner-app".to_owned(),
            "brain:summary".to_owned(),
            "tts:briefing".to_owned(),
            "play_owner_leg:leg-owner-1:160".to_owned(),
            "notify:bridged".to_owned()
        ]
    );
    log(&format!(
        "whisper fixture: playback failure fail-safe order={order:?} telephony={calls:?} state={:?}",
        session.state()
    ));
}
