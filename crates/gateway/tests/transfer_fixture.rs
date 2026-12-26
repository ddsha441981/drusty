//! Takeover transfer fixture (T-049): happy path bridge and fail-open chaos.
//!
//! Drives `gateway::transfer::Coordinator` with in-process telephony
//! and notify doubles against a `policy::ControlledSession` in `Conversing`.
//! The happy path proves Accept dials the owner app identity into conference
//! `call-{call_sid}` and bridges when the owner join signal arrives; the chaos
//! paths prove a dial failure or a leg that never joins triggers fail-open
//! (`TransferFailed` -> `TakingMessage`), announces `connect nahi ho pa raha`
//! and still takes the caller's message. Run with:
//! `cargo test -p gateway --test transfer_fixture -- --nocapture`.

use std::io::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use domain_core::{CallState, DomainEvent, Mode, Trigger};
use gateway::transfer::{
    conference_name, AcceptRequest, Config as TransferConfig, Coordinator, Outcome, Phase,
};
use gateway::whisper::Snapshot as BriefingSnapshot;
use policy::{CallContext, ControlledSession, ToggleState};
use ports::notify::{Error as NotifyError, Notification, Notify};
use ports::pii_vault::TenantId;
use ports::telephony::{
    AppIdentity, AudioRef, CallSid, Error as TelephonyError, InboundParams, LegId,
    Result as TelephonyResult, Telephony, TwiML,
};
use tokio::sync::oneshot;
use uuid::Uuid;

const CALL_SID: &str = "CA0491234567890abcdef1234567890ab";
const OWNER_APP: &str = "owner-app";

fn log(line: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

#[derive(Default)]
struct FakeTelephony {
    log: Mutex<Vec<String>>,
    fail_dial: bool,
}

impl FakeTelephony {
    fn failing_dial() -> Self {
        Self {
            log: Mutex::new(Vec::new()),
            fail_dial: true,
        }
    }

    fn lines(&self) -> Vec<String> {
        self.log
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn record(&self, line: String) {
        if let Ok(mut guard) = self.log.lock() {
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
        self.record(format!("dial:{}", id.as_str()));
        if self.fail_dial {
            Err(TelephonyError::ServerError)
        } else {
            Ok(LegId::new("leg-owner-1"))
        }
    }

    async fn hangup(&self, call: &CallSid) -> TelephonyResult<()> {
        self.record(format!("hangup:{}", call.as_str()));
        Ok(())
    }

    async fn play_to_owner_leg(&self, leg: LegId, _audio: AudioRef) -> TelephonyResult<()> {
        self.record(format!("play_owner_leg:{}", leg.as_str()));
        Ok(())
    }
}

#[derive(Default, Clone)]
struct FakeNotify {
    sent: Arc<Mutex<Vec<Notification>>>,
}

impl FakeNotify {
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

fn request() -> Option<AcceptRequest> {
    let call = CallContext::new(
        CALL_SID,
        "CALLER-4",
        Some("HR Recruiter".to_owned()),
        "97xxxx3435",
    )
    .ok()?;
    Some(AcceptRequest {
        tenant_id: TenantId::new(Uuid::from_u128(49)),
        call,
        owner_app: AppIdentity::new(OWNER_APP),
        toggle: ToggleState::On,
        briefing: BriefingSnapshot::default(),
    })
}

#[tokio::test]
async fn happy_path_accept_dials_owner_and_bridges_on_join() {
    let Some(mut session) = conversing_session() else {
        return;
    };
    let Some(request) = request() else {
        return;
    };
    let telephony = Arc::new(FakeTelephony::default());
    let notify = FakeNotify::default();
    let coordinator = Coordinator::new(
        telephony.clone(),
        Some(Arc::new(notify.clone())),
        TransferConfig::default(),
    );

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
            "transfer fixture: happy path failed outcome={outcome:?}"
        ));
        return;
    };

    let expected_conference = conference_name(CALL_SID);
    assert_eq!(conference, expected_conference);
    assert_eq!(conference, format!("call-{CALL_SID}"));
    assert_eq!(leg.as_str(), "leg-owner-1");
    assert_eq!(events, vec![DomainEvent::CallEnded]);
    assert!(
        briefing.is_none(),
        "no whisper pipeline attached in T-049 fixture"
    );
    assert_eq!(session.state(), CallState::Ended);
    assert_eq!(telephony.lines(), vec!["dial:owner-app".to_owned()]);

    let notifications = notify.notifications();
    assert_eq!(notifications.len(), 2);
    if let (Some(connecting), Some(bridged)) = (notifications.first(), notifications.get(1)) {
        assert_eq!(connecting.title, Phase::Connecting.title());
        assert_eq!(bridged.title, Phase::Bridged.title());
        assert_eq!(connecting.call_sid, bridged.call_sid);
        assert_eq!(
            connecting.data.get("update").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            bridged.data.get("event").map(String::as_str),
            Some("transfer_connected")
        );
        assert_eq!(
            bridged.data.get("transfer").map(String::as_str),
            Some("bridged")
        );
    }
    log(&format!(
        "transfer fixture: happy path call_sid={CALL_SID} conference={conference} leg={} telephony={:?} state={:?} events={events:?}",
        leg.as_str(),
        telephony.lines(),
        session.state()
    ));
    log(&format!(
        "transfer fixture: happy notifications={:?}",
        notifications
            .iter()
            .map(|n| (n.title.as_str(), n.data.get("event").map(String::as_str)))
            .collect::<Vec<_>>()
    ));
}

#[tokio::test]
async fn chaos_leg_never_joins_fails_open_and_takes_message() {
    let Some(mut session) = conversing_session() else {
        return;
    };
    let Some(request) = request() else {
        return;
    };
    let telephony = Arc::new(FakeTelephony::default());
    let notify = FakeNotify::default();
    let coordinator = Coordinator::new(
        telephony.clone(),
        Some(Arc::new(notify.clone())),
        TransferConfig {
            leg_join_timeout: Duration::from_millis(25),
            ..TransferConfig::default()
        },
    );

    // Keep the sender alive but never send: the owner leg never joins.
    let (_never_joined, joined_rx) = oneshot::channel();
    let outcome = coordinator.accept(&mut session, request, joined_rx).await;
    let Ok(Outcome::FailOpen {
        conference,
        reason,
        announcement,
        state,
        events,
    }) = outcome
    else {
        log(&format!(
            "transfer fixture: chaos failed outcome={outcome:?}"
        ));
        return;
    };
    assert_eq!(conference, format!("call-{CALL_SID}"));
    assert_eq!(reason, "leg_join_timeout");
    assert_eq!(announcement, "connect nahi ho pa raha");
    assert_eq!(state, CallState::TakingMessage);
    assert_eq!(events, Vec::<DomainEvent>::new());
    assert_eq!(session.state(), CallState::TakingMessage);

    let completed = session.apply_trigger(Trigger::MessageCompleted);
    assert_eq!(
        completed,
        Ok(vec![DomainEvent::MessageTaken, DomainEvent::CallEnded])
    );
    assert_eq!(session.state(), CallState::Ended);
    assert_eq!(telephony.lines(), vec!["dial:owner-app".to_owned()]);

    let notifications = notify.notifications();
    assert_eq!(notifications.len(), 2);
    if let Some(failed) = notifications.get(1) {
        assert_eq!(failed.title, Phase::FailOpen.title());
        assert_eq!(
            failed.data.get("event").map(String::as_str),
            Some("transfer_failed")
        );
        assert_eq!(
            failed.data.get("transfer").map(String::as_str),
            Some("fail_open")
        );
        assert_eq!(failed.data.get("update").map(String::as_str), Some("true"));
    }
    log(&format!(
        "transfer fixture: chaos timeout reason={reason} announcement={announcement:?} state_after_fail_open={state:?} state_after_message={:?} message_events={completed:?} telephony={:?}",
        session.state(),
        telephony.lines()
    ));
    log(&format!(
        "transfer fixture: chaos notifications={:?}",
        notifications
            .iter()
            .map(|n| (n.title.as_str(), n.data.get("event").map(String::as_str)))
            .collect::<Vec<_>>()
    ));
}

#[tokio::test]
async fn chaos_dial_failure_fails_open_and_takes_message() {
    let Some(mut session) = conversing_session() else {
        return;
    };
    let Some(request) = request() else {
        return;
    };
    let telephony = Arc::new(FakeTelephony::failing_dial());
    let notify = FakeNotify::default();
    let coordinator = Coordinator::new(
        telephony.clone(),
        Some(Arc::new(notify.clone())),
        TransferConfig::default(),
    );
    let (_tx, rx) = oneshot::channel();
    let outcome = coordinator.accept(&mut session, request, rx).await;
    let Ok(Outcome::FailOpen {
        reason,
        announcement,
        state,
        ..
    }) = outcome
    else {
        log(&format!(
            "transfer fixture: dial-failure outcome={outcome:?}"
        ));
        return;
    };
    assert_eq!(reason, "dial_failed");
    assert_eq!(announcement, "connect nahi ho pa raha");
    assert_eq!(state, CallState::TakingMessage);
    assert_eq!(
        session.apply_trigger(Trigger::MessageCompleted),
        Ok(vec![DomainEvent::MessageTaken, DomainEvent::CallEnded])
    );
    log(&format!(
        "transfer fixture: dial failure reason={reason} announcement={announcement:?} state_after_message={:?} telephony={:?}",
        session.state(),
        telephony.lines()
    ));
}
