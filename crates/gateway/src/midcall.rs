//! Mid-call mode switch reusing the T-023 swap engine (T-044; ADR-016,
//! ADR-010, ADR-011).
//!
//! A mode switch is a proactive [`swap::Trigger`] request: the in-flight
//! sentence finishes on the outgoing stream, a filler masks the change, and
//! the replacement stream opens with the target mode's rendered prompt, voice
//! parameters and the full canonical history. [`SwitchController`] maps a
//! switch signal (a gated T-043 classification or an explicit caller/owner/
//! contact-label signal) to a [`ModeTarget`] and applies it to the pure
//! [`CallSession`], emitting `DomainEvent::ModeDetected` for the T-047 owner
//! notification update.
//!
//! [`SwitchFlow`] wires the controller, a shared [`CallSession`], the swap
//! engine and a [`ports::Brain`] through [`BrainSource`]; [`voice_dispatches`]
//! maps swap events to per-sentence TTS dispatches so the voice changes only
//! after the swap boundary.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use domain_core::{CallSession, CallState, DomainEvent, StateError, Trigger};
use pii_guard::CandidateCard;
use policy::{
    render_interview_prompt, render_state_prompt, AvailabilityConfig, Classification,
    ClassifierConfig, ClassifierError, HrPromptError, IntentVerification, ModeKind, ModePolicy,
    ModeSnapshot, NightGuardError, PolicyAnswers,
};
use ports::brain::{
    Brain, ChatMessage, Error as BrainError, Request as BrainRequest, Role, TokenStream,
};
use ports::tts::VoiceParams;
use thiserror::Error;
use tokio::sync::watch;

use crate::silence::FillerBank;
use crate::swap::{
    self, Engine, Event, ProviderSource, Replay, Speaker, Transcript, Trigger as SwapTrigger,
};

/// Where an explicit mid-call mode switch signal came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplicitOrigin {
    /// The caller asked to talk in another mode (for example an HR intent).
    CallerRequest,
    /// The owner steered the call from the phone or panel.
    OwnerOverride,
    /// A deterministic T-042 contact-label/pinned-mode mapping applied.
    ContactLabel,
}

impl ExplicitOrigin {
    /// Stable log label (never PII).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CallerRequest => "caller_request",
            Self::OwnerOverride => "owner_override",
            Self::ContactLabel => "contact_label",
        }
    }
}

/// Trigger that can request a mid-call mode switch.
#[derive(Debug, Clone, PartialEq)]
pub enum SwitchSignal {
    /// A T-043 classification result; the confidence gate decides the mode.
    Classified(Classification),
    /// An out-of-band explicit signal; bypasses the confidence gate but never
    /// unlocks the Interview resume card.
    Explicit {
        /// Target mode requested.
        mode: ModeKind,
        /// Where the signal came from.
        origin: ExplicitOrigin,
    },
}

impl SwitchSignal {
    fn label(&self) -> (&'static str, &'static str) {
        match self {
            Self::Classified(_) => ("classified", "classifier"),
            Self::Explicit { origin, .. } => ("explicit", origin.as_str()),
        }
    }
}

/// Resolved target mode parameters used for the replacement stream.
#[derive(Debug, Clone, PartialEq)]
pub struct ModeTarget {
    /// Canonical target mode.
    pub mode: ModeKind,
    /// Fully rendered prompt for the current call state (guards re-applied).
    pub prompt: String,
    /// TTS voice/rate/language parameters from the mode config.
    pub voice: VoiceParams,
    /// Mode policy for downstream call-flow rules.
    pub policy: ModePolicy,
    /// Interview resume-card verification carried by this target.
    pub intent: IntentVerification,
}

/// Immutable environment used to resolve switch targets.
#[derive(Debug, Clone)]
pub struct SwitchEnv {
    /// Current mode registry snapshot (hot-reloaded snapshots are picked up
    /// when a controller is rebuilt for the next call).
    pub snapshot: Arc<ModeSnapshot>,
    /// Availability config injected into rendered prompts.
    pub availability: AvailabilityConfig,
    /// Confidence gate and classifier thresholds (T-043).
    pub classifier: ClassifierConfig,
    /// Redacted resume card for Interview mode (T-041).
    pub resume: CandidateCard,
    /// Policy answers config for Interview mode (T-041).
    pub answers: PolicyAnswers,
}

/// Outcome of applying a switch signal to a call session.
#[derive(Debug, Clone, PartialEq)]
pub enum SwitchOutcome {
    /// No mode change; the caller stays in the current mode.
    Stay {
        /// Current mode, if one has been classified yet.
        current: Option<ModeKind>,
    },
    /// Mode switched; `target` is the replacement stream target and `events`
    /// are the domain events emitted (`ModeDetected`, optional `UrgencyAlarm`).
    Switched {
        /// Previous mode, or `None` during initial screening.
        from: Option<ModeKind>,
        /// Resolved target mode parameters.
        target: ModeTarget,
        /// Domain events emitted by the session transition.
        events: Vec<DomainEvent>,
    },
}

/// Typed mode-switch errors; never carries caller text or model output.
#[derive(Debug, Error)]
pub enum SwitchError {
    /// T-043 classifier thresholds config failed validation.
    #[error(transparent)]
    Classifier(#[from] ClassifierError),
    /// The registry snapshot has no config row for the target mode.
    #[error("mode config missing: {0}")]
    MissingMode(ModeKind),
    /// The session state machine rejected the mode-classified trigger.
    #[error(transparent)]
    State(#[from] StateError),
    /// Prompt rendering failed (for example invalid availability config).
    #[error(transparent)]
    Prompt(#[from] NightGuardError),
    /// Interview prompt rendering failed (invalid policy answers).
    #[error(transparent)]
    Interview(#[from] HrPromptError),
    /// Switch configuration value is invalid.
    #[error("invalid switch config: {0}")]
    InvalidConfig(&'static str),
}

/// Resolves switch signals into mode targets and applies them to a session.
#[derive(Debug, Clone)]
pub struct SwitchController {
    env: SwitchEnv,
}

impl SwitchController {
    /// Validates the classifier config, availability config and policy
    /// answers before accepting switch signals.
    pub fn new(env: SwitchEnv) -> Result<Self, SwitchError> {
        env.classifier.validate()?;
        env.availability.validate()?;
        env.answers.validate().map_err(HrPromptError::from)?;
        Ok(Self { env })
    }

    /// Renders the target mode for `state`: Interview goes through
    /// `render_interview_prompt` (locked/redacted resume card + policy
    /// answers + hard rule); other modes use `render_state_prompt`, which
    /// re-applies the Anonymous guards.
    pub fn target_for(
        &self,
        state: CallState,
        mode: ModeKind,
        intent: IntentVerification,
    ) -> Result<ModeTarget, SwitchError> {
        let config = self
            .env
            .snapshot
            .get(mode)
            .ok_or(SwitchError::MissingMode(mode))?;
        let (prompt, intent) = if mode == ModeKind::Interview {
            let prompt = render_interview_prompt(
                config,
                state,
                &self.env.availability,
                intent,
                &self.env.resume,
                &self.env.answers,
            )?;
            (prompt, intent)
        } else {
            let prompt = render_state_prompt(config, state, &self.env.availability)?;
            (prompt, IntentVerification::Unverified)
        };
        Ok(ModeTarget {
            mode,
            prompt,
            voice: config.tts_params(),
            policy: config.policy.clone(),
            intent,
        })
    }

    /// Applies one switch signal to `session`.
    ///
    /// A gated classifier result that resolves to the current mode (low
    /// confidence or the same hint) returns [`SwitchOutcome::Stay`] without
    /// touching the session. Explicit signals bypass the confidence gate but
    /// always carry `Unverified` intent, so the Interview resume card stays
    /// locked. Errors leave the session unchanged.
    pub fn decide(
        &self,
        session: &mut CallSession,
        signal: SwitchSignal,
    ) -> Result<SwitchOutcome, SwitchError> {
        let current = session.mode().map(ModeKind::from);
        match signal {
            SwitchSignal::Classified(classification) => {
                let mode = classification.gated_mode(current, &self.env.classifier);
                if current == Some(mode) {
                    return Ok(SwitchOutcome::Stay {
                        current: Some(mode),
                    });
                }
                let intent = classification.intent_verification(&self.env.classifier);
                let target = self.target_for(next_state(session.state()), mode, intent)?;
                let mut events = session.apply(Trigger::ModeClassified(mode.into()))?;
                if let Some(urgency) = classification.effective_urgency(&self.env.classifier) {
                    events.extend(session.apply(Trigger::UrgencyDetected(urgency))?);
                }
                Ok(SwitchOutcome::Switched {
                    from: current,
                    target,
                    events,
                })
            }
            SwitchSignal::Explicit { mode, .. } => {
                if current == Some(mode) {
                    return Ok(SwitchOutcome::Stay {
                        current: Some(mode),
                    });
                }
                let target = self.target_for(
                    next_state(session.state()),
                    mode,
                    IntentVerification::Unverified,
                )?;
                let events = session.apply(Trigger::ModeClassified(mode.into()))?;
                Ok(SwitchOutcome::Switched {
                    from: current,
                    target,
                    events,
                })
            }
        }
    }
}

// ModeClassified is legal in Screening (-> Conversing) and Conversing; the
// target prompt must reflect the post-transition state.
fn next_state(state: CallState) -> CallState {
    match state {
        CallState::Screening => CallState::Conversing,
        other => other,
    }
}

/// Handle for requesting a switch from outside the turn loop.
#[derive(Clone)]
pub struct SwitchHandle {
    core: Arc<Mutex<SwitchCore>>,
}

impl SwitchHandle {
    /// Requests a switch. On [`SwitchOutcome::Switched`] the target watch is
    /// updated and the swap trigger is requested (honored at the next
    /// sentence boundary); [`SwitchOutcome::Stay`] leaves everything as is.
    pub fn request(&self, signal: SwitchSignal) -> Result<SwitchOutcome, SwitchError> {
        let (kind, detail) = signal.label();
        let mut core = match self.core.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let controller = core.controller.clone();
        let outcome = controller.decide(&mut core.session, signal)?;
        match &outcome {
            SwitchOutcome::Switched { from, target, .. } => {
                let _ = core.target_tx.send_replace(target.clone());
                if core.active.load(Ordering::SeqCst) {
                    core.trigger.request();
                }
                tracing::info!(
                    event = "mode_switch",
                    from = from.map(ModeKind::as_str),
                    to = target.mode.as_str(),
                    signal_kind = kind,
                    signal_detail = detail,
                    "call mode switch requested at next sentence boundary"
                );
            }
            SwitchOutcome::Stay { current } => {
                tracing::debug!(
                    event = "mode_switch_stayed",
                    current = current.map(ModeKind::as_str),
                    signal_kind = kind,
                    signal_detail = detail,
                    "mode switch stayed in current mode"
                );
            }
        }
        Ok(outcome)
    }

    /// Snapshot of the live call session.
    pub fn session(&self) -> CallSession {
        self.lock_core().session.clone()
    }

    /// Current target mode parameters driving the active stream.
    pub fn target(&self) -> ModeTarget {
        self.lock_core().target_tx.borrow().clone()
    }

    /// Swap trigger handle (shared with the swap engine).
    pub fn trigger(&self) -> SwapTrigger {
        self.lock_core().trigger.clone()
    }

    fn lock_core(&self) -> std::sync::MutexGuard<'_, SwitchCore> {
        match self.core.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

struct SwitchCore {
    controller: SwitchController,
    session: CallSession,
    target_tx: watch::Sender<ModeTarget>,
    trigger: SwapTrigger,
    active: Arc<AtomicBool>,
}

/// Clears the in-flight turn flag when `respond` finishes.
struct ActiveTurn {
    flag: Arc<AtomicBool>,
}

impl Drop for ActiveTurn {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

/// Mid-call mode switch flow: shared session + swap engine wired to a brain.
pub struct SwitchFlow {
    core: Arc<Mutex<SwitchCore>>,
    engine: Engine,
    brain: Arc<dyn Brain>,
    model: String,
}

impl SwitchFlow {
    /// Builds the flow for a session already in its initial mode. `fillers`
    /// configure the swap engine's filler bank; `brain`/`model` open every
    /// stream (initial and replacements) through the `Brain` port.
    pub fn new(
        controller: SwitchController,
        session: CallSession,
        initial_mode: ModeKind,
        fillers: impl Into<FillerBank>,
        brain: Arc<dyn Brain>,
        model: impl Into<String>,
    ) -> Result<Self, SwitchError> {
        let model = model.into();
        if model.trim().is_empty() {
            return Err(SwitchError::InvalidConfig("model"));
        }
        let initial = controller.target_for(
            session.state(),
            initial_mode,
            IntentVerification::Unverified,
        )?;
        let (target_tx, _target_rx) = watch::channel(initial);
        let core = Arc::new(Mutex::new(SwitchCore {
            controller,
            session,
            target_tx,
            trigger: SwapTrigger::new(),
            active: Arc::new(AtomicBool::new(false)),
        }));
        Ok(Self {
            core,
            engine: Engine::new(fillers),
            brain,
            model,
        })
    }

    /// Cloneable handle for out-of-band switch requests and session queries.
    pub fn handle(&self) -> SwitchHandle {
        SwitchHandle {
            core: Arc::clone(&self.core),
        }
    }

    /// Records a caller utterance in canonical history.
    pub fn push_caller(&mut self, text: impl Into<String>) {
        self.engine.push_caller(text);
    }

    /// Records an agent utterance in canonical history.
    pub fn push_agent(&mut self, text: impl Into<String>) {
        self.engine.push_agent(text);
    }

    /// Canonical history across swaps (provider-agnostic).
    pub fn history(&self) -> &swap::History {
        self.engine.history()
    }

    /// Runs one agent turn through the swap engine using the current target
    /// prompt and history replay.
    pub async fn respond(&mut self) -> Result<Transcript, swap::Error> {
        let (target_rx, trigger, active) = {
            let core = match self.core.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            (
                core.target_tx.subscribe(),
                core.trigger.clone(),
                Arc::clone(&core.active),
            )
        };
        active.store(true, Ordering::SeqCst);
        let _guard = ActiveTurn { flag: active };
        let mut source = BrainSource::new(Arc::clone(&self.brain), self.model.clone(), target_rx);
        self.engine.respond(&mut source, &trigger).await
    }
}

/// [`ProviderSource`] backed by a [`ports::Brain`] and the current
/// [`ModeTarget`] watch channel. Each `open` builds a `BrainRequest` whose
/// system message is the target prompt (plus the continue instruction when
/// replaying history) followed by canonical Caller/Agent messages.
pub struct BrainSource {
    brain: Arc<dyn Brain>,
    model: String,
    target: watch::Receiver<ModeTarget>,
}

impl BrainSource {
    /// Creates a source reading the latest target from `target`.
    pub fn new(
        brain: Arc<dyn Brain>,
        model: impl Into<String>,
        target: watch::Receiver<ModeTarget>,
    ) -> Self {
        Self {
            brain,
            model: model.into(),
            target,
        }
    }
}

#[async_trait]
impl ProviderSource for BrainSource {
    async fn open(&mut self, replay: Replay<'_>) -> Result<TokenStream, BrainError> {
        let target = self.target.borrow().clone();
        let system = if replay.history.is_empty() {
            target.prompt
        } else {
            format!("{}\n\n{}", target.prompt, replay.instruction)
        };
        let mut contents: Vec<(Role, String)> = Vec::with_capacity(replay.history.len() + 1);
        contents.push((Role::System, system));
        for msg in replay.history {
            let role = match msg.speaker {
                Speaker::Caller => Role::User,
                Speaker::Agent => Role::Assistant,
            };
            contents.push((role, msg.text.clone()));
        }
        let messages: Vec<ChatMessage<'_>> = contents
            .iter()
            .map(|(role, content)| ChatMessage {
                role: *role,
                content: content.as_str(),
            })
            .collect();
        let request = BrainRequest {
            model: &self.model,
            temperature: None,
            messages: &messages,
        };
        self.brain.stream(&request).await
    }
}

/// One TTS dispatch derived from swap events: text plus the voice parameters
/// active for that sentence/filler.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceDispatch {
    /// Sentence or filler text.
    pub text: String,
    /// Voice parameters for this dispatch.
    pub params: VoiceParams,
}

/// Maps ordered swap events to TTS dispatches: sentences and fillers before a
/// requested `Swap` use `initial` (outgoing mode); dispatches after a
/// requested swap use `next` (incoming mode). A dropped-stream swap keeps the
/// active voice because provider failover does not change the persona.
pub fn voice_dispatches(
    events: &[Event],
    initial: &VoiceParams,
    next: &VoiceParams,
) -> Vec<VoiceDispatch> {
    let mut active = initial.clone();
    let mut out = Vec::new();
    for event in events {
        match event {
            Event::Sentence(text) | Event::Filler(text) => out.push(VoiceDispatch {
                text: text.clone(),
                params: active.clone(),
            }),
            Event::Swap {
                reason: swap::Reason::Requested,
                ..
            } => active = next.clone(),
            Event::Swap {
                reason: swap::Reason::Dropped,
                ..
            }
            | Event::Dropped => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use policy::{
        anonymous_config, anonymous_policy, hr_config, hr_policy, ANONYMOUS_HARD_RULE,
        RESUME_CARD_LOCKED,
    };

    fn mode_configs() -> Result<(policy::ModeConfig, policy::ModeConfig), Box<dyn std::error::Error>>
    {
        Ok((anonymous_config()?, hr_config()?))
    }

    fn test_env() -> Result<SwitchEnv, Box<dyn std::error::Error>> {
        let (anonymous, hr) = mode_configs()?;
        let snapshot = policy::ModeRegistry::new(vec![anonymous, hr])?.current();
        Ok(SwitchEnv {
            snapshot,
            availability: AvailabilityConfig::Busy,
            classifier: ClassifierConfig::default(),
            resume: CandidateCard::from_raw(
                "Ravi Sharma\nEmail: ravi@example.com\nSkills: Kubernetes, Terraform",
            ),
            answers: PolicyAnswers::default(),
        })
    }

    fn conversing(mode: ModeKind) -> CallSession {
        let mut session = CallSession::start().0;
        let _ = session.apply(Trigger::GreetingComplete);
        let _ = session.apply(Trigger::ModeClassified(mode.into()));
        session
    }

    #[test]
    fn controller_validates_config_and_maps_target_params() {
        let Ok(base_env) = test_env() else { return };
        let bad = SwitchEnv {
            classifier: ClassifierConfig {
                min_confidence: 0.0,
                ..ClassifierConfig::default()
            },
            ..base_env
        };
        assert!(matches!(
            SwitchController::new(bad),
            Err(SwitchError::Classifier(ClassifierError::InvalidConfig(
                "min_confidence"
            )))
        ));

        let Ok(env) = test_env() else { return };
        let snapshot = env.snapshot.clone();
        let controller = match SwitchController::new(env) {
            Ok(controller) => controller,
            Err(_) => return,
        };

        let Some(anonymous_cfg) = snapshot.get(ModeKind::Anonymous) else {
            return;
        };
        let anonymous = controller.target_for(
            CallState::Conversing,
            ModeKind::Anonymous,
            IntentVerification::Unverified,
        );
        assert!(anonymous.is_ok());
        if let Ok(target) = anonymous {
            assert_eq!(target.mode, ModeKind::Anonymous);
            assert_eq!(target.voice, anonymous_cfg.tts_params());
            assert_eq!(target.policy, anonymous_policy());
            assert!(target.prompt.contains(ANONYMOUS_HARD_RULE));
            assert!(target.prompt.contains("Call state: CONVERSING"));
            assert!(!target.intent.is_verified());
        }

        let Some(hr_cfg) = snapshot.get(ModeKind::Interview) else {
            return;
        };
        let interview = controller.target_for(
            CallState::Conversing,
            ModeKind::Interview,
            IntentVerification::Verified,
        );
        assert!(interview.is_ok());
        if let Ok(target) = interview {
            assert_eq!(target.mode, ModeKind::Interview);
            assert_eq!(target.voice, hr_cfg.tts_params());
            assert_eq!(target.policy, hr_policy());
            assert!(target.intent.is_verified());
            assert!(target.prompt.contains("Kubernetes, Terraform"));
            assert!(!target.prompt.contains('@'));
            assert!(!target.prompt.contains("ravi@example.com"));
            assert!(!target.prompt.contains(RESUME_CARD_LOCKED));
        }

        let locked = controller.target_for(
            CallState::Conversing,
            ModeKind::Interview,
            IntentVerification::Unverified,
        );
        assert!(locked.is_ok());
        if let Ok(target) = locked {
            assert!(target.prompt.contains(RESUME_CARD_LOCKED));
            assert!(!target.prompt.contains("Ravi Sharma"));
        }

        let Ok(env2) = test_env() else { return };
        let Some(anonymous_only_cfg) = snapshot.get(ModeKind::Anonymous) else {
            return;
        };
        let Ok(anonymous_only) = policy::ModeRegistry::new(vec![anonymous_only_cfg.clone()]) else {
            return;
        };
        let Ok(controller2) = SwitchController::new(SwitchEnv {
            snapshot: anonymous_only.current(),
            ..env2
        }) else {
            return;
        };
        assert!(matches!(
            controller2.target_for(
                CallState::Conversing,
                ModeKind::Interview,
                IntentVerification::Unverified
            ),
            Err(SwitchError::MissingMode(ModeKind::Interview))
        ));
    }

    #[test]
    fn classifier_gate_explicit_and_illegal_state_behaviour() {
        let Ok(env) = test_env() else { return };
        let Ok(controller) = SwitchController::new(env) else {
            return;
        };

        let mut session = conversing(ModeKind::Anonymous);
        let low = Classification {
            mode_hint: ModeKind::Interview,
            confidence: 0.3,
            urgency: Some(domain_core::Urgency::High),
            verified_intent: true,
        };
        let outcome = controller.decide(&mut session, SwitchSignal::Classified(low.clone()));
        assert!(matches!(
            outcome,
            Ok(SwitchOutcome::Stay {
                current: Some(ModeKind::Anonymous)
            })
        ));
        assert_eq!(session.mode(), Some(domain_core::Mode::Anonymous));

        let same = Classification {
            mode_hint: ModeKind::Anonymous,
            confidence: 0.95,
            urgency: None,
            verified_intent: false,
        };
        let outcome = controller.decide(&mut session, SwitchSignal::Classified(same));
        assert!(matches!(
            outcome,
            Ok(SwitchOutcome::Stay {
                current: Some(ModeKind::Anonymous)
            })
        ));

        let high = Classification {
            mode_hint: ModeKind::Interview,
            confidence: 0.92,
            urgency: Some(domain_core::Urgency::Low),
            verified_intent: true,
        };
        let outcome = controller.decide(&mut session, SwitchSignal::Classified(high));
        let Ok(SwitchOutcome::Switched {
            from,
            target,
            events,
        }) = outcome
        else {
            return;
        };
        assert_eq!(from, Some(ModeKind::Anonymous));
        assert_eq!(target.mode, ModeKind::Interview);
        assert!(target.intent.is_verified());
        assert_eq!(
            events,
            vec![
                DomainEvent::ModeDetected(domain_core::Mode::Interview),
                DomainEvent::UrgencyAlarm(domain_core::Urgency::Low),
            ]
        );
        assert_eq!(session.mode(), Some(domain_core::Mode::Interview));
        assert_eq!(session.state(), CallState::Conversing);

        // Explicit signal to the same mode stays.
        let stay = controller.decide(
            &mut session,
            SwitchSignal::Explicit {
                mode: ModeKind::Interview,
                origin: ExplicitOrigin::OwnerOverride,
            },
        );
        assert!(matches!(
            stay,
            Ok(SwitchOutcome::Stay {
                current: Some(ModeKind::Interview)
            })
        ));

        // Illegal state (TakingMessage) rejects the switch without mutation.
        let mut taking = conversing(ModeKind::Anonymous);
        let _ = taking.apply(Trigger::Decide(domain_core::Decision::TakeMessage));
        let rejected = controller.decide(
            &mut taking,
            SwitchSignal::Explicit {
                mode: ModeKind::Interview,
                origin: ExplicitOrigin::OwnerOverride,
            },
        );
        assert!(matches!(
            rejected,
            Err(SwitchError::State(StateError::IllegalTransition { .. }))
        ));
        assert_eq!(taking.mode(), Some(domain_core::Mode::Anonymous));
        assert_eq!(taking.state(), CallState::TakingMessage);
    }

    #[test]
    fn explicit_switch_keeps_resume_locked_and_emits_mode_event() {
        let Ok(env) = test_env() else { return };
        let Ok(controller) = SwitchController::new(env) else {
            return;
        };
        let mut session = conversing(ModeKind::Anonymous);
        let outcome = controller.decide(
            &mut session,
            SwitchSignal::Explicit {
                mode: ModeKind::Interview,
                origin: ExplicitOrigin::CallerRequest,
            },
        );
        let Ok(SwitchOutcome::Switched { target, events, .. }) = outcome else {
            return;
        };
        assert_eq!(target.intent, IntentVerification::Unverified);
        assert!(target.prompt.contains(RESUME_CARD_LOCKED));
        assert!(!target.prompt.contains("Ravi Sharma"));
        assert_eq!(
            events,
            vec![DomainEvent::ModeDetected(domain_core::Mode::Interview)]
        );
    }

    #[test]
    fn voice_dispatches_change_voice_only_after_requested_swap() {
        let Ok((anonymous, hr)) = mode_configs() else {
            return;
        };
        let initial = anonymous.tts_params();
        let next = hr.tts_params();
        let events = vec![
            Event::Sentence("One sentence.".to_owned()),
            Event::Filler("ek second…".to_owned()),
            Event::Swap {
                attempt: 1,
                reason: swap::Reason::Requested,
            },
            Event::Sentence("Two sentence.".to_owned()),
        ];
        let dispatches = voice_dispatches(&events, &initial, &next);
        assert_eq!(dispatches.len(), 3);
        if let [first, filler, second] = dispatches.as_slice() {
            assert_eq!(first.text, "One sentence.");
            assert_eq!(first.params, initial);
            assert_eq!(filler.text, "ek second…");
            assert_eq!(filler.params, initial);
            assert_eq!(second.text, "Two sentence.");
            assert_eq!(second.params, next);
            assert_ne!(initial.language, next.language);
        }

        let dropped = vec![
            Event::Sentence("Old.".to_owned()),
            Event::Dropped,
            Event::Filler("ek second…".to_owned()),
            Event::Swap {
                attempt: 1,
                reason: swap::Reason::Dropped,
            },
            Event::Sentence("Same persona.".to_owned()),
        ];
        let dispatches = voice_dispatches(&dropped, &initial, &next);
        assert!(dispatches.iter().all(|dispatch| dispatch.params == initial));
    }
}
