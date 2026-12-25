//! Mid-call mode switch integration tests (T-044): scripted anonymous ->
//! interview switch on the T-023 swap engine preserving the conversation,
//! T-047 notification stub receiving the ModeDetected update, and a
//! deterministic fixture-audio check proving the voice changes only at a
//! sentence boundary.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use domain_core::{CallSession, CallState, DomainEvent, Mode, Trigger, Urgency};
use futures_util::stream;
use gateway::midcall::{
    voice_dispatches, ExplicitOrigin, SwitchController, SwitchEnv, SwitchError, SwitchFlow,
    SwitchHandle, SwitchOutcome, SwitchSignal,
};
use gateway::swap::{Event, Reason, DEFAULT_CONTINUE_INSTRUCTION};
use pii_guard::CandidateCard;
use policy::{
    anonymous_config, hr_config, render_state_prompt, AvailabilityConfig, CallContext, CallEvent,
    Classification, ClassifierConfig, IntentVerification, ModeKind, NotificationDispatcher,
    OutboxEvent, PolicyAnswers,
};
use ports::pii_vault::TenantId;
use ports::tts::{AudioChunk, AudioStream, Language, Request as TtsRequest, Tts, VoiceParams};
use ports::{
    Brain, BrainError, BrainRequest, ChatMessage, Notification, Notify, NotifyError, Role,
    TokenChunk, TokenStream,
};
use uuid::Uuid;

const MODEL: &str = "qwen/qwen3.7-flash";
const CALL_SID: &str = "CA-T044-TEST";
const CALLER_TEXT: &str = "Hello, mujhe interview ke baare me baat karni hai.";

/// One scripted token chunk; `signal` (if set) fires when the chunk is emitted.
struct ChunkSpec {
    text: &'static str,
    signal: Option<SwitchSignal>,
}

fn chunk(text: &'static str) -> ChunkSpec {
    ChunkSpec { text, signal: None }
}

/// Recorded view of one `BrainRequest` received by the scripted brain.
#[derive(Debug, Clone)]
struct RecordedRequest {
    model: String,
    messages: Vec<(Role, String)>,
}

struct ScriptedBrain {
    turns: Mutex<VecDeque<Vec<ChunkSpec>>>,
    handle: Arc<Mutex<Option<SwitchHandle>>>,
    outcomes: Arc<Mutex<Vec<Result<SwitchOutcome, String>>>>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
}

impl ScriptedBrain {
    fn new(
        turns: Vec<Vec<ChunkSpec>>,
        handle: Arc<Mutex<Option<SwitchHandle>>>,
        outcomes: Arc<Mutex<Vec<Result<SwitchOutcome, String>>>>,
    ) -> Self {
        Self {
            turns: Mutex::new(turns.into()),
            handle,
            outcomes,
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[async_trait]
impl Brain for ScriptedBrain {
    async fn stream(&self, req: &BrainRequest<'_>) -> Result<TokenStream, BrainError> {
        if let Ok(mut requests) = self.requests.lock() {
            requests.push(RecordedRequest {
                model: req.model.to_owned(),
                messages: req
                    .messages
                    .iter()
                    .map(|msg: &ChatMessage<'_>| (msg.role, msg.content.to_owned()))
                    .collect(),
            });
        }
        let turn = self
            .turns
            .lock()
            .ok()
            .and_then(|mut turns| turns.pop_front())
            .ok_or(BrainError::StreamDropped)?;
        let handle = Arc::clone(&self.handle);
        let outcomes = Arc::clone(&self.outcomes);
        let stream = stream::unfold((turn.into_iter(), 0usize), move |(mut chunks, index)| {
            let handle = Arc::clone(&handle);
            let outcomes = Arc::clone(&outcomes);
            async move {
                let spec = chunks.next()?;
                if let Some(signal) = spec.signal {
                    let outcome = match handle.lock().ok().and_then(|guard| guard.clone()) {
                        Some(handle) => handle.request(signal).map_err(|err| match err {
                            SwitchError::Classifier(e) => format!("classifier: {e:?}"),
                            SwitchError::MissingMode(mode) => {
                                format!("missing mode: {}", mode.as_str())
                            }
                            SwitchError::State(e) => format!("state: {e}"),
                            SwitchError::Prompt(e) => format!("prompt: {e}"),
                            SwitchError::Interview(e) => format!("interview: {e}"),
                            SwitchError::InvalidConfig(field) => {
                                format!("invalid config: {field}")
                            }
                        }),
                        None => Err("switch handle not installed".to_owned()),
                    };
                    if let Ok(mut slot) = outcomes.lock() {
                        slot.push(outcome);
                    }
                }
                let item = Ok(TokenChunk {
                    text: spec.text.to_owned(),
                });
                Some((item, (chunks, index.saturating_add(1))))
            }
        });
        Ok(Box::pin(stream))
    }
}

#[derive(Default)]
struct RecordingNotify {
    sent: Mutex<Vec<Notification>>,
}

impl RecordingNotify {
    fn sent(&self) -> Vec<Notification> {
        self.sent
            .lock()
            .map(|list| list.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl Notify for RecordingNotify {
    async fn send(&self, notification: &Notification) -> Result<(), NotifyError> {
        if let Ok(mut list) = self.sent.lock() {
            list.push(notification.clone());
        }
        Ok(())
    }
}

struct FixtureVoiceTts {
    chunks_per_dispatch: usize,
    dispatches: Mutex<Vec<(String, Language, usize)>>,
}

impl FixtureVoiceTts {
    fn new(chunks_per_dispatch: usize) -> Self {
        Self {
            chunks_per_dispatch,
            dispatches: Mutex::new(Vec::new()),
        }
    }
}

fn voice_marker(params: &VoiceParams) -> i16 {
    match params.language {
        Language::Hinglish => 1_000,
        Language::Hindi => 1_500,
        Language::English => 2_000,
    }
}

#[async_trait]
impl Tts for FixtureVoiceTts {
    async fn stream(&self, req: &TtsRequest<'_>) -> ports::tts::Result<AudioStream> {
        req.params.validate()?;
        if let Ok(mut list) = self.dispatches.lock() {
            list.push((
                req.text.to_owned(),
                req.params.language,
                self.chunks_per_dispatch,
            ));
        }
        let marker = voice_marker(req.params);
        let items: Vec<Result<AudioChunk, ports::tts::Error>> = (0..self.chunks_per_dispatch)
            .map(|_| Ok(AudioChunk::new(vec![marker; 160], 8_000)))
            .collect();
        Ok(Box::pin(stream::iter(items)))
    }
}

struct Harness {
    flow: SwitchFlow,
    handle: SwitchHandle,
    outcomes: Arc<Mutex<Vec<Result<SwitchOutcome, String>>>>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    anonymous_prompt: String,
    interview_prompt: String,
}

fn build_harness(turns: Vec<Vec<ChunkSpec>>) -> Result<Harness, Box<dyn std::error::Error>> {
    let anonymous = anonymous_config()?;
    let interview = hr_config()?;
    let snapshot = policy::ModeRegistry::new(vec![anonymous.clone(), interview.clone()])?.current();
    let availability = AvailabilityConfig::Busy;
    let resume = CandidateCard::from_raw(
        "Ravi Sharma\nEmail: ravi.sharma@example.com\nPhone: +91 98765 43210\nSkills: Kubernetes, Terraform, AWS",
    );
    let env = SwitchEnv {
        snapshot: snapshot.clone(),
        availability: availability.clone(),
        classifier: ClassifierConfig::default(),
        resume,
        answers: PolicyAnswers::default(),
    };
    let controller = SwitchController::new(env)?;
    let mut session = CallSession::start().0;
    session.apply(Trigger::GreetingComplete)?;
    session.apply(Trigger::ModeClassified(Mode::Anonymous))?;
    let handle_slot = Arc::new(Mutex::new(None));
    let outcomes = Arc::new(Mutex::new(Vec::new()));
    let brain = Arc::new(ScriptedBrain::new(
        turns,
        Arc::clone(&handle_slot),
        Arc::clone(&outcomes),
    ));
    let requests = Arc::clone(&brain.requests);
    let mut flow = SwitchFlow::new(
        controller,
        session,
        ModeKind::Anonymous,
        "ek second…",
        brain,
        MODEL,
    )?;
    flow.push_caller(CALLER_TEXT);
    let handle = flow.handle();
    if let Ok(mut slot) = handle_slot.lock() {
        *slot = Some(handle.clone());
    }
    let anonymous_prompt = render_state_prompt(&anonymous, CallState::Conversing, &availability)?;
    let interview_config = snapshot
        .get(ModeKind::Interview)
        .ok_or("interview mode missing")?;
    let interview_prompt = policy::render_interview_prompt(
        interview_config,
        CallState::Conversing,
        &availability,
        IntentVerification::Verified,
        &CandidateCard::from_raw(
            "Ravi Sharma\nEmail: ravi.sharma@example.com\nPhone: +91 98765 43210\nSkills: Kubernetes, Terraform, AWS",
        ),
        &PolicyAnswers::default(),
    )?;
    Ok(Harness {
        flow,
        handle,
        outcomes,
        requests,
        anonymous_prompt,
        interview_prompt,
    })
}

fn interview_classification(confidence: f64) -> Classification {
    Classification {
        mode_hint: ModeKind::Interview,
        confidence,
        urgency: Some(Urgency::Low),
        verified_intent: true,
    }
}

#[tokio::test]
async fn scripted_anonymous_to_interview_switch_preserves_history_and_notifies(
) -> Result<(), Box<dyn std::error::Error>> {
    let turns = vec![
        vec![
            chunk("Namaste, main AI assistant hoon. "),
            ChunkSpec {
                text: "Main abhi ",
                signal: Some(SwitchSignal::Classified(interview_classification(0.92))),
            },
            chunk("aapki baat sun raha hoon. "),
            chunk("Yeh purani stream ka baaki text hai. "),
        ],
        vec![
            chunk("Main HR team se baat kar raha hoon. "),
            chunk("Aapka resume mil gaya hai. "),
        ],
    ];
    let mut harness = build_harness(turns)?;
    let transcript = harness.flow.respond().await?;

    // Cancellation-safe history: both old-stream sentences finish before the
    // swap boundary; the old stream's unread tail is never spoken.
    assert_eq!(
        transcript.events,
        vec![
            Event::Sentence("Namaste, main AI assistant hoon.".to_owned()),
            Event::Sentence("Main abhi aapki baat sun raha hoon.".to_owned()),
            Event::Filler("ek second…".to_owned()),
            Event::Swap {
                attempt: 1,
                reason: Reason::Requested,
            },
            Event::Sentence("Main HR team se baat kar raha hoon.".to_owned()),
            Event::Sentence("Aapka resume mil gaya hai.".to_owned()),
        ]
    );
    assert_eq!(
        transcript.reply,
        "Namaste, main AI assistant hoon. Main abhi aapki baat sun raha hoon. Main HR team se baat kar raha hoon. Aapka resume mil gaya hai."
    );
    assert_eq!(transcript.swaps, 1);
    assert_eq!(transcript.fillers(), vec!["ek second…"]);

    // Continuity: canonical history carries the caller and every spoken
    // sentence across the switch as one merged assistant turn.
    assert_eq!(harness.flow.history().messages().len(), 2);
    let agent_text = harness
        .flow
        .history()
        .messages()
        .iter()
        .map(|msg| msg.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(agent_text.contains("Namaste, main AI assistant hoon."));
    assert!(agent_text.contains("Main HR team se baat kar raha hoon."));
    assert!(!agent_text.contains("Yeh purani stream"));

    // Outgoing request: anonymous prompt + continue instruction (history
    // replay contract), caller message only.
    let requests = harness
        .requests
        .lock()
        .map(|r| r.clone())
        .unwrap_or_default();
    assert_eq!(requests.len(), 2);
    if let [first, second] = requests.as_slice() {
        assert_eq!(first.model, MODEL);
        assert_eq!(first.messages.len(), 2);
        assert_eq!(first.messages[0].0, Role::System);
        assert!(first.messages[0]
            .1
            .starts_with(harness.anonymous_prompt.as_str()));
        assert!(first.messages[0].1.ends_with(DEFAULT_CONTINUE_INSTRUCTION));
        assert_eq!(first.messages[1], (Role::User, CALLER_TEXT.to_owned()));

        // Replacement request: interview prompt + continue instruction, full
        // history replay, no discarded old-stream tail.
        assert_eq!(second.model, MODEL);
        assert_eq!(second.messages.len(), 3);
        assert_eq!(second.messages[0].0, Role::System);
        assert!(second.messages[0]
            .1
            .starts_with(harness.interview_prompt.as_str()));
        assert!(second.messages[0].1.ends_with(DEFAULT_CONTINUE_INSTRUCTION));
        assert!(second.messages[0].1.contains("Kubernetes, Terraform, AWS"));
        assert!(!second.messages[0].1.contains('@'));
        assert!(!second.messages[0].1.contains("98765"));
        assert_eq!(second.messages[1], (Role::User, CALLER_TEXT.to_owned()));
        assert_eq!(
            second.messages[2],
            (
                Role::Assistant,
                "Namaste, main AI assistant hoon. Main abhi aapki baat sun raha hoon.".to_owned()
            )
        );
        assert!(!second.messages[2].1.contains("Yeh purani stream"));
    }

    // Session state: Conversing in Interview mode; switch outcome emitted
    // ModeDetected(Interview) + UrgencyAlarm(Low).
    let session = harness.handle.session();
    assert_eq!(session.state(), CallState::Conversing);
    assert_eq!(session.mode(), Some(Mode::Interview));
    let outcomes = harness
        .outcomes
        .lock()
        .map(|o| o.clone())
        .unwrap_or_default();
    assert_eq!(outcomes.len(), 1);
    let Some(Ok(SwitchOutcome::Switched {
        from,
        target,
        events,
    })) = outcomes.first()
    else {
        return Err("switch outcome missing".into());
    };
    assert_eq!(*from, Some(ModeKind::Anonymous));
    assert_eq!(target.mode, ModeKind::Interview);
    assert!(target.intent.is_verified());
    assert_eq!(
        events,
        &vec![
            DomainEvent::ModeDetected(Mode::Interview),
            DomainEvent::UrgencyAlarm(Urgency::Low),
        ]
    );

    // T-047 notification stub observes the ModeDetected event as an in-place
    // mode update carrying the mode hint (never raw PII).
    let notify = Arc::new(RecordingNotify::default());
    let dispatcher = NotificationDispatcher::new(notify.clone());
    let ctx = CallContext::new(CALL_SID, "CALLER-4", None, "97xxxx3435")?;
    for event in events {
        let item = OutboxEvent {
            tenant_id: TenantId::new(Uuid::from_u128(1)),
            event: CallEvent::from_domain(&ctx, *event),
        };
        let _ = dispatcher.dispatch(&item).await?;
    }
    let sent = notify.sent();
    // QA fixture log: scripted transcript + event log (no PII).
    {
        use std::io::Write as _;
        let event_log: Vec<String> = transcript
            .events
            .iter()
            .map(|event| match event {
                Event::Sentence(text) => format!("sentence:{text:?}"),
                Event::Dropped => "dropped".to_owned(),
                Event::Filler(text) => format!("filler:{text:?}"),
                Event::Swap { attempt, reason } => format!("swap:{attempt}:{reason:?}"),
            })
            .collect();
        let lines = [
            format!("mode_switch_fixture: caller={CALLER_TEXT:?}"),
            format!("mode_switch_fixture: events=[{}]", event_log.join(", ")),
            format!("mode_switch_fixture: transcript={:?}", transcript.reply),
            format!(
                "mode_switch_fixture: history_last={:?}",
                harness
                    .flow
                    .history()
                    .messages()
                    .last()
                    .map(|msg| msg.text.as_str())
            ),
            format!(
                "mode_switch_fixture: notification={:?}",
                sent.first().map(|notice| {
                    (
                        notice.title.as_str(),
                        notice.body.as_str(),
                        notice.data.get("event").map(String::as_str),
                        notice.data.get("update").map(String::as_str),
                        notice.data.get("mode").map(String::as_str),
                    )
                })
            ),
        ];
        let _ = writeln!(std::io::stderr().lock(), "{}", lines.join("\n"));
    }
    // T-053: the urgency event in the same batch now produces an alarm push
    // on the alarms channel in addition to the T-047 mode update.
    assert_eq!(sent.len(), 2);
    if let Some(update) = sent.first() {
        assert_eq!(update.call_sid, CALL_SID);
        assert_eq!(update.title, "Incoming call — mode: Interview");
        assert_eq!(update.body, "CALLER-4 · 97xxxx3435");
        assert_eq!(
            update.data.get("event").map(String::as_str),
            Some("mode_detected")
        );
        assert_eq!(update.data.get("update").map(String::as_str), Some("true"));
        assert_eq!(
            update.data.get("mode").map(String::as_str),
            Some("interview")
        );
    }
    if let Some(alarm) = sent.get(1) {
        assert_eq!(alarm.call_sid, CALL_SID);
        assert_eq!(alarm.title, "Urgency alarm — Low");
        assert_eq!(alarm.body, "CALLER-4 · 97xxxx3435");
        assert_eq!(
            alarm.data.get("event").map(String::as_str),
            Some("urgency_alarm")
        );
        assert_eq!(alarm.data.get("update").map(String::as_str), Some("false"));
        assert_eq!(alarm.data.get("urgency").map(String::as_str), Some("low"));
        assert_eq!(
            alarm.data.get("channel").map(String::as_str),
            Some("alarms")
        );
    }
    Ok(())
}

#[tokio::test]
async fn fixture_audio_check_has_no_mid_sentence_voice_break(
) -> Result<(), Box<dyn std::error::Error>> {
    let turns = vec![
        vec![
            chunk("Namaste, main AI assistant hoon. "),
            ChunkSpec {
                text: "Main abhi ",
                signal: Some(SwitchSignal::Classified(interview_classification(0.92))),
            },
            chunk("aapki baat sun raha hoon. "),
        ],
        vec![chunk("Main HR team se baat kar raha hoon. ")],
    ];
    let mut harness = build_harness(turns)?;
    let transcript = harness.flow.respond().await?;

    let anonymous = anonymous_config()?;
    let interview = hr_config()?;
    let initial = anonymous.tts_params();
    let next = interview.tts_params();
    assert_ne!(initial.language, next.language);

    let dispatches = voice_dispatches(&transcript.events, &initial, &next);
    assert_eq!(dispatches.len(), 4);
    if let [first, second, filler, third] = dispatches.as_slice() {
        assert_eq!(first.text, "Namaste, main AI assistant hoon.");
        assert_eq!(first.params, initial);
        assert_eq!(second.text, "Main abhi aapki baat sun raha hoon.");
        assert_eq!(second.params, initial);
        assert_eq!(filler.text, "ek second…");
        assert_eq!(filler.params, initial);
        assert_eq!(third.text, "Main HR team se baat kar raha hoon.");
        assert_eq!(third.params, next);
    }

    // Synthesize deterministic 20 ms fixture frames per dispatch: each
    // dispatch carries one constant voice marker, so any mid-sentence voice
    // change would show up as a mixed-voice frame or a switch inside a
    // sentence's frames.
    let chunks_per_dispatch = 2usize;
    let fixture = FixtureVoiceTts::new(chunks_per_dispatch);
    let mut frames: Vec<i16> = Vec::new();
    for dispatch in &dispatches {
        let request = TtsRequest {
            text: &dispatch.text,
            params: &dispatch.params,
        };
        let mut stream = fixture.stream(&request).await?;
        use futures_util::StreamExt;
        while let Some(item) = stream.next().await {
            let chunk = item?;
            assert_eq!(chunk.sample_rate_hz(), 8_000);
            assert!(chunk.samples().len() % 160 == 0);
            frames.extend_from_slice(chunk.samples());
        }
    }

    // Every 20 ms frame carries exactly one voice (no mid-sentence break).
    let (framed, remainder) = frames.as_chunks::<160>();
    assert!(remainder.is_empty());
    assert_eq!(framed.len(), dispatches.len() * chunks_per_dispatch);
    let mut frame_voices: Vec<i16> = Vec::with_capacity(framed.len());
    for (index, frame) in framed.iter().enumerate() {
        let marker = frame[0];
        assert!(
            frame.iter().all(|&sample| sample == marker),
            "frame {index} mixes voices"
        );
        assert!(marker == 1_000 || marker == 2_000);
        frame_voices.push(marker);
    }

    // Exactly one voice transition, after the outgoing mode's sentences and
    // filler (3 dispatches), at the swap boundary.
    let transitions: Vec<usize> = frame_voices
        .windows(2)
        .enumerate()
        .filter_map(|(index, pair)| {
            if pair[0] != pair[1] {
                Some(index + 1)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(transitions, vec![3 * chunks_per_dispatch]);
    assert_eq!(
        fixture
            .dispatches
            .lock()
            .map(|list| list
                .iter()
                .map(|(_, language, _)| *language)
                .collect::<Vec<_>>())
            .unwrap_or_default(),
        vec![
            Language::Hinglish,
            Language::Hinglish,
            Language::Hinglish,
            Language::English,
        ]
    );
    Ok(())
}

#[tokio::test]
async fn low_confidence_classification_does_not_swap_or_notify(
) -> Result<(), Box<dyn std::error::Error>> {
    let turns = vec![vec![
        chunk("Namaste, main AI assistant hoon. "),
        ChunkSpec {
            text: "Aap kaun bol rahe hain? ",
            signal: Some(SwitchSignal::Classified(interview_classification(0.3))),
        },
    ]];
    let harness = build_harness(turns)?;
    let mut flow = harness.flow;
    let transcript = flow.respond().await?;
    assert_eq!(transcript.swaps, 0);
    assert!(transcript.fillers().is_empty());
    assert!(transcript
        .events
        .iter()
        .all(|event| matches!(event, Event::Sentence(_))));
    assert_eq!(transcript.events.len(), 2);

    let requests = harness
        .requests
        .lock()
        .map(|list| list.len())
        .unwrap_or_default();
    assert_eq!(requests, 1, "low confidence must not reopen the stream");
    let session = harness.handle.session();
    assert_eq!(session.mode(), Some(Mode::Anonymous));
    assert_eq!(session.state(), CallState::Conversing);
    let outcomes = harness
        .outcomes
        .lock()
        .map(|o| o.clone())
        .unwrap_or_default();
    assert_eq!(outcomes.len(), 1);
    assert!(matches!(
        outcomes.first(),
        Some(Ok(SwitchOutcome::Stay {
            current: Some(ModeKind::Anonymous)
        }))
    ));
    Ok(())
}

#[tokio::test]
async fn explicit_switch_mid_sentence_waits_for_boundary_and_keeps_resume_locked(
) -> Result<(), Box<dyn std::error::Error>> {
    let turns = vec![
        vec![
            chunk("Namaste, main AI assistant hoon. "),
            ChunkSpec {
                text: "Main abhi ",
                signal: Some(SwitchSignal::Explicit {
                    mode: ModeKind::Interview,
                    origin: ExplicitOrigin::OwnerOverride,
                }),
            },
            chunk("aapki baat sun raha hoon. "),
        ],
        vec![
            chunk("Ji, boliye. "),
            chunk("Main kaise madad kar sakta hoon? "),
        ],
    ];
    let mut harness = build_harness(turns)?;
    let transcript = harness.flow.respond().await?;
    assert_eq!(
        transcript.events,
        vec![
            Event::Sentence("Namaste, main AI assistant hoon.".to_owned()),
            Event::Sentence("Main abhi aapki baat sun raha hoon.".to_owned()),
            Event::Filler("ek second…".to_owned()),
            Event::Swap {
                attempt: 1,
                reason: Reason::Requested,
            },
            Event::Sentence("Ji, boliye.".to_owned()),
            Event::Sentence("Main kaise madad kar sakta hoon?".to_owned()),
        ]
    );
    let requests = harness
        .requests
        .lock()
        .map(|list| list.clone())
        .unwrap_or_default();
    assert_eq!(requests.len(), 2);
    if let Some(second) = requests.get(1) {
        // Explicit switch never unlocks the resume card.
        assert!(second.messages[0].1.contains("Resume card locked"));
        assert!(!second.messages[0].1.contains("Kubernetes"));
        assert!(!second.messages[0].1.contains('@'));
    }
    let outcomes = harness
        .outcomes
        .lock()
        .map(|o| o.clone())
        .unwrap_or_default();
    let Some(Ok(SwitchOutcome::Switched { target, events, .. })) = outcomes.first() else {
        return Err("explicit switch outcome missing".into());
    };
    assert_eq!(target.intent, IntentVerification::Unverified);
    assert_eq!(events, &vec![DomainEvent::ModeDetected(Mode::Interview)]);
    Ok(())
}
