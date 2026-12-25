//! T-041 acceptance tests: Interview/HR prompt, redacted resume card,
//! intent-gated unlock, policy-config answers and HR fixture call flow.

use domain_core::{CallSession, CallState, Decision, DomainEvent, Mode, Trigger};
use pii_guard::CandidateCard;
use policy::{
    hr_config, render_interview_prompt, AvailabilityConfig, HrPromptError, IntentVerification,
    ModeKind, ModeRegistry, PolicyAnswers, PolicyTopic, AVAILABILITY_HARD_RULE, DEFAULT_SLOT_OFFER,
    INTERVIEW_CONTEXT_CARD, INTERVIEW_HARD_RULE, INTERVIEW_SYSTEM_PROMPT, RESUME_CARD_EMPTY,
    RESUME_CARD_LOCKED, TIER1_VOICE,
};
use serde::Deserialize;

const RAW_RESUME: &str = "Ravi Sharma\nEmail: Ravi.Sharma@Example.com\nPhone: +91 98765 43210\nAlt: 91234-56789\nLinkedIn: linkedin.com/in/ravisharma\nSkills: Kubernetes, Terraform, AWS\nExperience: 5 years DevOps\n";

const CONFIGURED_SALARY: &str = "Expected CTC is 18 LPA.";
const CONFIGURED_NOTICE: &str = "Notice period is 45 days.";
const CONFIGURED_SLOT: &str =
    "We can offer an interview slot this week; the owner will confirm the exact time.";

fn interview_answers() -> Result<PolicyAnswers, Box<dyn std::error::Error>> {
    Ok(PolicyAnswers::from_json(&serde_json::json!({
        "salary": CONFIGURED_SALARY,
        "notice_period": CONFIGURED_NOTICE,
        "interview_slot": CONFIGURED_SLOT,
    }))?)
}

#[derive(Deserialize)]
struct Fixture {
    category: String,
    text: String,
}

#[test]
fn interview_config_matches_migration_and_uses_confirmed_voice(
) -> Result<(), Box<dyn std::error::Error>> {
    let config = hr_config()?;
    assert_eq!(config.kind(), Some(ModeKind::Interview));
    assert_eq!(config.voice, TIER1_VOICE);
    assert_eq!(config.voice, "shubh_enhi_ads");
    assert_eq!(config.language_mix, policy::LanguageMix::English);
    assert_eq!(
        config.policy.detail_sharing,
        policy::DetailSharing::AvailabilityOnly
    );
    assert!(config.policy.take_message);
    assert!(config.policy.schedule_callback);

    let up = include_str!("../../../migrations/0014_interview_mode.up.sql");
    let down = include_str!("../../../migrations/0014_interview_mode.down.sql");
    assert!(up.contains(INTERVIEW_SYSTEM_PROMPT));
    assert!(up.contains(INTERVIEW_CONTEXT_CARD));
    assert!(up.contains("'shubh_enhi_ads'"));
    assert!(up.contains("AND name = 'interview'"));
    assert!(down.contains("'english-formal'"));
    assert!(down.contains("Redacted resume card: {{resume_redacted}} (no phone or email)."));
    Ok(())
}

#[test]
fn redacted_resume_card_removes_contacts_and_unlocks_only_when_verified(
) -> Result<(), Box<dyn std::error::Error>> {
    let config = hr_config()?;
    let card = CandidateCard::from_raw(RAW_RESUME);
    let card_text = card.as_str();
    assert!(!card_text.contains('@'), "card: {card_text}");
    assert!(!card_text.contains("98765"), "card: {card_text}");
    assert!(!card_text.contains("91234"), "card: {card_text}");
    assert!(!card_text.contains("linkedin.com"), "card: {card_text}");
    assert!(card_text.contains("Ravi Sharma"));
    assert!(card_text.contains("Kubernetes, Terraform, AWS"));
    assert!(card_text.contains("5 years DevOps"));

    let answers = interview_answers()?;
    let busy = AvailabilityConfig::Busy;

    // Unverified flag: locked card, zero resume content, availability truth.
    for state in [
        CallState::Greeting,
        CallState::Screening,
        CallState::Conversing,
    ] {
        let prompt = render_interview_prompt(
            &config,
            state,
            &busy,
            IntentVerification::from_flag(false),
            &card,
            &answers,
        )?;
        assert!(prompt.contains(INTERVIEW_SYSTEM_PROMPT));
        assert!(prompt.contains(INTERVIEW_HARD_RULE));
        assert!(prompt.contains(RESUME_CARD_LOCKED));
        assert!(!prompt.contains("Ravi Sharma"));
        assert!(!prompt.contains("Kubernetes"));
        assert!(!prompt.contains("98765"));
        assert!(!prompt.contains('@'));
        assert!(!prompt.contains("{{resume_redacted}}"));
        assert!(prompt.contains("busy right now"));
        assert!(prompt.contains(AVAILABILITY_HARD_RULE));
        assert!(prompt.contains(CONFIGURED_SALARY));
        assert!(prompt.contains(CONFIGURED_NOTICE));
    }

    // Verified flag: redacted card only, still no contact fields.
    let verified = render_interview_prompt(
        &config,
        CallState::Conversing,
        &busy,
        IntentVerification::from_flag(true),
        &card,
        &answers,
    )?;
    assert!(verified.contains("Redacted resume card (no phone or email): Ravi Sharma"));
    assert!(verified.contains("Kubernetes, Terraform, AWS"));
    assert!(!verified.contains(RESUME_CARD_LOCKED));
    assert!(!verified.contains("98765"));
    assert!(!verified.contains('@'));
    assert!(!verified.contains("linkedin.com"));
    assert!(verified.contains(INTERVIEW_HARD_RULE));

    // Verified but empty resume: safe placeholder, no fabrication.
    let empty = CandidateCard::from_raw("Email: only@example.com\n");
    let empty_prompt = render_interview_prompt(
        &config,
        CallState::Conversing,
        &busy,
        IntentVerification::Verified,
        &empty,
        &answers,
    )?;
    assert!(empty_prompt.contains(RESUME_CARD_EMPTY));
    assert!(!empty_prompt.contains("only@example.com"));

    // Admin edit stripping the placeholder/prompt cannot strip the unlock gate
    // or hard rule: renderer repairs the card line at render time.
    let mut edited = config.clone();
    edited.system_prompt = "Edited interview prompt without guards.".to_owned();
    edited.context_card = "Edited context card only.".to_owned();
    let locked_edit = render_interview_prompt(
        &edited,
        CallState::Conversing,
        &busy,
        IntentVerification::Unverified,
        &card,
        &answers,
    )?;
    assert!(locked_edit.contains("Edited interview prompt without guards."));
    assert!(locked_edit.contains(RESUME_CARD_LOCKED));
    assert!(locked_edit.contains(INTERVIEW_HARD_RULE));
    assert!(!locked_edit.contains("Ravi Sharma"));
    assert!(!locked_edit.contains("{{resume_redacted}}"));

    let unlocked_edit = render_interview_prompt(
        &edited,
        CallState::Conversing,
        &busy,
        IntentVerification::Verified,
        &card,
        &answers,
    )?;
    assert!(unlocked_edit.contains("Ravi Sharma"));
    assert!(unlocked_edit.contains(INTERVIEW_HARD_RULE));
    assert!(unlocked_edit.contains(CONFIGURED_SALARY));
    Ok(())
}

#[test]
fn policy_answers_are_config_only_with_honest_fallbacks() -> Result<(), Box<dyn std::error::Error>>
{
    let config = hr_config()?;
    let card = CandidateCard::from_raw(RAW_RESUME);
    let busy = AvailabilityConfig::Busy;
    let answers = interview_answers()?;

    let prompt = render_interview_prompt(
        &config,
        CallState::Conversing,
        &busy,
        IntentVerification::Verified,
        &card,
        &answers,
    )?;
    assert!(prompt
        .contains("Policy answers (answer ONLY from this config; never invent or extrapolate):"));
    for topic in PolicyTopic::ALL {
        assert!(prompt.contains(topic.label()));
        assert!(prompt.contains(
            answers
                .answer_for(topic)
                .ok_or("configured topic missing")?
        ));
        assert!(!prompt.contains(&format!("{}: {}", topic.label(), topic.fallback())));
    }
    assert!(prompt.contains(CONFIGURED_SALARY));
    assert!(prompt.contains(CONFIGURED_NOTICE));
    assert!(prompt.contains(CONFIGURED_SLOT));

    // Unconfigured config: fallback copy only; no invented salary/notice.
    let empty = PolicyAnswers::default();
    let fallback = render_interview_prompt(
        &config,
        CallState::Conversing,
        &busy,
        IntentVerification::Verified,
        &card,
        &empty,
    )?;
    for topic in PolicyTopic::ALL {
        assert!(fallback.contains(&format!("{}: {}", topic.label(), topic.fallback())));
        assert!(empty.answer_for(topic).is_none());
    }
    assert!(fallback.contains(DEFAULT_SLOT_OFFER));
    assert!(!fallback.contains("18 LPA"));
    assert!(!fallback.contains("45 days"));

    // Partial config: configured notice, fallback salary/slot.
    let partial = PolicyAnswers {
        notice_period: Some(CONFIGURED_NOTICE.to_owned()),
        ..PolicyAnswers::default()
    };
    let partial_prompt = render_interview_prompt(
        &config,
        CallState::Conversing,
        &busy,
        IntentVerification::Verified,
        &card,
        &partial,
    )?;
    assert!(partial_prompt.contains(CONFIGURED_NOTICE));
    assert!(partial_prompt.contains(&format!("Salary/CTC: {}", PolicyTopic::Salary.fallback())));
    assert!(partial_prompt.contains(&format!(
        "Interview slot offer: {}",
        PolicyTopic::InterviewSlot.fallback()
    )));

    // Invalid answers fail typed before prompt construction, without echoing
    // the raw answer text.
    let bad = PolicyAnswers {
        salary: Some("Call 9876543210".to_owned()),
        ..PolicyAnswers::default()
    };
    let err = render_interview_prompt(
        &config,
        CallState::Conversing,
        &busy,
        IntentVerification::Verified,
        &card,
        &bad,
    );
    assert!(matches!(err, Err(HrPromptError::Answers(_))));
    if let Err(err) = err {
        assert!(!format!("{err}").contains("9876543210"));
        assert!(!format!("{err:?}").contains("9876543210"));
    }

    // Invalid availability propagates as prompt error.
    let invalid_availability = AvailabilityConfig::FreeAfter {
        after: "9876543210".to_owned(),
    };
    let availability_err = render_interview_prompt(
        &config,
        CallState::Conversing,
        &invalid_availability,
        IntentVerification::Verified,
        &card,
        &answers,
    );
    assert!(matches!(availability_err, Err(HrPromptError::Prompt(_))));
    Ok(())
}

#[test]
fn hr_fixture_call_flow_session_dump_keeps_contacts_out() -> Result<(), Box<dyn std::error::Error>>
{
    let fixtures: Vec<Fixture> =
        serde_json::from_str(include_str!("../../../scripts/spikes/t026-fixtures.json"))?;
    assert_eq!(fixtures.len(), 20);
    let config = hr_config()?;
    let registry = ModeRegistry::new(vec![config.clone()])?;
    let snapshot = registry.current();
    let mode = snapshot
        .get(ModeKind::Interview)
        .ok_or("interview mode missing")?;
    let card = CandidateCard::from_raw(RAW_RESUME);
    let answers = interview_answers()?;
    let busy = AvailabilityConfig::Busy;

    let mut hr_calls = 0usize;
    for fixture in fixtures.iter().filter(|fixture| fixture.category == "hr") {
        let (mut session, started) = CallSession::start();
        assert_eq!(started, vec![DomainEvent::CallStarted]);
        let mut dump: Vec<String> = Vec::new();
        dump.push(format!("caller: {}", fixture.text));

        // Greeting/Screening before classifier flag: locked card only.
        let greeting = render_interview_prompt(
            mode,
            session.state(),
            &busy,
            IntentVerification::Unverified,
            &card,
            &answers,
        )?;
        assert!(greeting.contains("Call state: GREETING"));
        assert!(greeting.contains(RESUME_CARD_LOCKED));
        assert!(!greeting.contains("Ravi Sharma"));
        dump.push(greeting);

        session.apply(Trigger::GreetingComplete)?;
        assert_eq!(session.state(), CallState::Screening);
        let screening = render_interview_prompt(
            mode,
            session.state(),
            &busy,
            IntentVerification::Unverified,
            &card,
            &answers,
        )?;
        assert!(screening.contains("Call state: SCREENING"));
        assert!(!screening.contains("Ravi Sharma"));
        dump.push(screening);

        // Classifier flags Interview with verified HR intent.
        let events = session.apply(Trigger::ModeClassified(Mode::Interview))?;
        assert_eq!(events, vec![DomainEvent::ModeDetected(Mode::Interview)]);
        assert_eq!(session.mode(), Some(Mode::Interview));
        assert_eq!(session.state(), CallState::Conversing);
        let conversing = render_interview_prompt(
            mode,
            session.state(),
            &busy,
            IntentVerification::from_flag(true),
            &card,
            &answers,
        )?;
        assert!(conversing.contains("Call state: CONVERSING"));
        assert!(conversing.contains("Redacted resume card (no phone or email): Ravi Sharma"));
        assert!(conversing.contains(CONFIGURED_SALARY));
        assert!(conversing.contains(CONFIGURED_NOTICE));
        assert!(conversing.contains(CONFIGURED_SLOT));
        assert!(conversing.contains(INTERVIEW_HARD_RULE));
        dump.push(conversing);

        session.apply(Trigger::Decide(Decision::TakeMessage))?;
        assert_eq!(session.state(), CallState::TakingMessage);
        let taking = render_interview_prompt(
            mode,
            session.state(),
            &busy,
            IntentVerification::Verified,
            &card,
            &answers,
        )?;
        assert!(taking.contains("Call state: TAKING_MESSAGE"));
        assert!(taking.contains("Kubernetes, Terraform, AWS"));
        dump.push(taking);

        let end_events = session.apply(Trigger::MessageCompleted)?;
        assert_eq!(
            end_events,
            vec![DomainEvent::MessageTaken, DomainEvent::CallEnded]
        );
        assert_eq!(session.state(), CallState::Ended);
        let ended = render_interview_prompt(
            mode,
            session.state(),
            &busy,
            IntentVerification::Verified,
            &card,
            &answers,
        )?;
        assert!(ended.contains("Call state: ENDED"));
        dump.push(ended);

        let session_dump = dump.join("\n---\n");
        assert!(!session_dump.contains('@'), "dump leaked email");
        assert!(!session_dump.contains("98765"), "dump leaked phone");
        assert!(!session_dump.contains("91234"), "dump leaked alt phone");
        assert!(!session_dump.contains("linkedin.com"));
        assert!(session_dump.contains(CONFIGURED_SALARY));
        assert!(session_dump.contains(CONFIGURED_NOTICE));
        hr_calls += 1;
    }
    assert_eq!(hr_calls, 4, "4 tracked HR fixtures");
    Ok(())
}
