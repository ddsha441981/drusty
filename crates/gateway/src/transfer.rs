//! Accept-driven takeover transfer with fail-open (T-049; ADR-003, ADR-007).
//!
//! The owner tapping Accept moves a live call from `Conversing` to
//! `Transferring` through [`policy::ControlledSession`]. This coordinator then
//! dials the owner's companion-app VoIP identity into the takeover conference
//! named `call-{call_sid}` (the same name as the T-014 Twilio bridge helper
//! and the ADR-023 LiveKit voice room) and waits up to the configured leg-join
//! timeout for the owner leg to join.
//!
//! - Happy path: the owner joins within the timeout → domain
//!   `TransferCompleted` ends the AI session and the notification updates to
//!   "Call connected".
//! - Fail-open: dial failure, join-signal drop or leg-join timeout → domain
//!   `TransferFailed` moves the call to `TakingMessage`, the agent announces
//!   the configured fail-open line (`connect nahi ho pa raha` by default) and
//!   the notification updates to "Could not connect — taking a message".
//!
//! ## Whisper briefing (T-050; ADR-018)
//!
//! When a [`whisper::Pipeline`] is attached, the coordinator generates a
//! short private summary from the request's [`whisper::Snapshot`] on the
//! Summary route, synthesizes it to 8 kHz μ-law and plays it **only on the
//! owner leg** (`play_to_owner_leg`) between the `briefing-start` and
//! `briefing-done` marks, before applying `TransferCompleted`. The caller
//! never receives that audio. Briefing failures (Summary/TTS/play) are
//! logged and skipped; the call still bridges.
//!
//! Owner notifications reuse the call's `call_sid` tag (`data.update=true`)
//! so they replace the incoming-call notification in place; payloads carry
//! only alias/label/masked and never a raw phone number. The live session
//! loop is still not wired (L-49), so this module is the session-pipeline
//! hook exercised by fixtures and unit tests.

use std::fmt;
use std::time::Duration;

use domain_core::{CallState, DomainEvent, StateError, Trigger};
use policy::{CallAction, CallContext, ControlError, ControlledSession, ToggleState};
use ports::notify::{Notification, Notify};
use ports::pii_vault::TenantId;
use ports::telephony::{AppIdentity, AudioRef, LegId, Telephony};
use tokio::sync::oneshot;

use crate::whisper;

/// Default seconds to wait for the owner leg to join the takeover conference.
pub const DEFAULT_LEG_JOIN_TIMEOUT_SECS: u64 = 20;

/// Default caller-facing announcement when the owner leg fails to join.
pub const DEFAULT_FAIL_OPEN_MESSAGE: &str = "connect nahi ho pa raha";

/// Typed transfer failures; provider dial/notify errors fail open instead.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The session guard rejected the Accept action.
    #[error(transparent)]
    Control(#[from] ControlError),
    /// Accept was applied, but the call is not in `Transferring` (for example
    /// the owner accepted during Greeting/Screening before conversation).
    #[error("call is {state:?}, not transferring after accept")]
    NotTransferring {
        /// Session state after applying Accept.
        state: CallState,
    },
    /// A domain transition after the transfer outcome was rejected.
    #[error(transparent)]
    Session(#[from] StateError),
}

/// Transfer tuning loaded from gateway config (never hard-coded in the flow).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// How long the owner leg has to join the conference before fail-open.
    pub leg_join_timeout: Duration,
    /// Line the agent announces to the caller when fail-open triggers.
    pub fail_open_message: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            leg_join_timeout: Duration::from_secs(DEFAULT_LEG_JOIN_TIMEOUT_SECS),
            fail_open_message: DEFAULT_FAIL_OPEN_MESSAGE.to_owned(),
        }
    }
}

/// Transfer notification stage (owner-device in-place update on `call_sid`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Accept applied; dialing the owner leg into the conference.
    Connecting,
    /// Owner leg joined; caller and owner are bridged.
    Bridged,
    /// Leg failed to join; the agent keeps the call and takes a message.
    FailOpen,
}

impl Phase {
    /// Stable data/payload slug.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Bridged => "bridged",
            Self::FailOpen => "fail_open",
        }
    }

    /// Display title for the in-place owner notification update.
    pub fn title(self) -> &'static str {
        match self {
            Self::Connecting => "Connecting your call…",
            Self::Bridged => "Call connected",
            Self::FailOpen => "Could not connect — taking a message",
        }
    }

    /// Outbox-style `data.event` name.
    pub fn event_name(self) -> &'static str {
        match self {
            Self::Connecting => "transfer_connecting",
            Self::Bridged => "transfer_connected",
            Self::FailOpen => "transfer_failed",
        }
    }
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Inputs needed to accept and bridge one call to the owner app leg.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptRequest {
    /// Tenant owning the call.
    pub tenant_id: TenantId,
    /// PII-safe call context (call_sid, alias, label, masked).
    pub call: CallContext,
    /// Owner companion-app VoIP identity to dial (never a PSTN number).
    pub owner_app: AppIdentity,
    /// Current Direct toggle for notification copy parity (`direct=on|off`).
    pub toggle: ToggleState,
    /// Session-state facts for the private whisper briefing (T-050).
    pub briefing: whisper::Snapshot,
}

/// Result of a successful private briefing playback on the owner leg (T-050).
///
/// Carries the scrubbed briefing text/facts for owner display (T-070) and
/// the mark boundaries that bracket the playback before bridging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BriefingPlayback {
    /// Scrubbed briefing text and the session facts it matches.
    pub briefing: whisper::Briefing,
    /// Number of μ-law audio bytes played to the owner leg.
    pub audio_bytes: usize,
    /// Owner app VoIP leg that received the private playback.
    pub leg: LegId,
    /// Start boundary mark (`briefing-start`).
    pub start_mark: &'static str,
    /// Done boundary mark (`briefing-done`); the bridge runs after this mark.
    pub done_mark: &'static str,
}

/// Outcome of the accept-driven takeover sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Owner leg joined the conference and the call is bridged.
    Bridged {
        /// Conference/room name (`call-{call_sid}`).
        conference: String,
        /// Owner VoIP leg identifier returned by the telephony adapter.
        leg: LegId,
        /// Domain events emitted by `TransferCompleted`.
        events: Vec<DomainEvent>,
        /// Private briefing played on the owner leg before bridging, when one
        /// was generated and played successfully (T-050).
        briefing: Option<BriefingPlayback>,
    },
    /// Owner leg never joined; the call failed open to message taking.
    FailOpen {
        /// Conference/room name the owner leg did not join.
        conference: String,
        /// Reason slug (`leg_join_timeout`, `dial_failed`, `join_signal_closed`).
        reason: &'static str,
        /// Line the agent announces before continuing message taking.
        announcement: String,
        /// Session state after fail-open (normally `TakingMessage`).
        state: CallState,
        /// Domain events emitted by `TransferFailed` (empty on the happy path).
        events: Vec<DomainEvent>,
    },
}

/// Builds the takeover conference/room name for a call (`call-{call_sid}`).
pub fn conference_name(call_sid: &str) -> String {
    format!("call-{call_sid}")
}

/// Builds the in-place owner notification for a transfer stage. Reuses the
/// call's `call_sid` notification tag (`update=true`) and carries only
/// alias/label/masked (never a raw number).
pub fn notification_for(request: &AcceptRequest, phase: Phase) -> Notification {
    let ctx = &request.call;
    let body = match &ctx.label {
        Some(label) => format!("{label} · {} · {}", ctx.alias, ctx.masked),
        None => format!("{} · {}", ctx.alias, ctx.masked),
    };
    let mut data = std::collections::BTreeMap::new();
    data.insert("call_sid".to_owned(), ctx.call_sid.clone());
    data.insert("alias".to_owned(), ctx.alias.clone());
    if let Some(label) = &ctx.label {
        data.insert("label".to_owned(), label.clone());
    }
    data.insert("masked".to_owned(), ctx.masked.clone());
    data.insert("direct".to_owned(), request.toggle.as_str().to_owned());
    data.insert("event".to_owned(), phase.event_name().to_owned());
    data.insert("update".to_owned(), "true".to_owned());
    data.insert("transfer".to_owned(), phase.as_str().to_owned());
    Notification {
        tenant_id: request.tenant_id,
        call_sid: ctx.call_sid.clone(),
        title: phase.title().to_owned(),
        body,
        data,
    }
}

/// Orchestrates Accept → conference dial → owner join / fail-open.
pub struct Coordinator {
    telephony: std::sync::Arc<dyn Telephony>,
    notify: Option<std::sync::Arc<dyn Notify>>,
    config: Config,
    whisper: Option<whisper::Pipeline>,
}

impl Coordinator {
    /// Builds a coordinator over the telephony and optional notify adapters.
    pub fn new(
        telephony: std::sync::Arc<dyn Telephony>,
        notify: Option<std::sync::Arc<dyn Notify>>,
        config: Config,
    ) -> Self {
        Self {
            telephony,
            notify,
            config,
            whisper: None,
        }
    }

    /// Attaches the whisper-briefing pipeline played to the owner leg before
    /// bridging (T-050). Without it the coordinator keeps the T-049 behavior.
    pub fn with_whisper(mut self, whisper: whisper::Pipeline) -> Self {
        self.whisper = Some(whisper);
        self
    }

    /// Borrows the transfer configuration.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Applies Accept to `session`, dials the owner leg into the conference
    /// and waits up to `leg_join_timeout` for `owner_joined` to resolve.
    ///
    /// `owner_joined` is the session layer's join signal (for example a
    /// conference participant-joined webhook or a LiveKit track subscription);
    /// sending `()` means the owner leg joined. A dropped sender or an elapsed
    /// timeout fails open.
    pub async fn accept(
        &self,
        session: &mut ControlledSession,
        request: AcceptRequest,
        owner_joined: oneshot::Receiver<()>,
    ) -> Result<Outcome, Error> {
        let result = session.apply_action(CallAction::Accept)?;
        if result.state != CallState::Transferring {
            return Err(Error::NotTransferring {
                state: result.state,
            });
        }
        let conference = conference_name(&request.call.call_sid);
        tracing::info!(
            call_sid = %request.call.call_sid,
            conference = %conference,
            event = "transfer_accept",
            state = "transferring",
            "accept applied; dialing owner app leg into conference"
        );
        self.notify_phase(&request, Phase::Connecting).await;

        let leg = match self.telephony.dial_app_identity(&request.owner_app).await {
            Ok(leg) => leg,
            Err(err) => {
                tracing::warn!(
                    call_sid = %request.call.call_sid,
                    conference = %conference,
                    error = %err,
                    event = "transfer_dial_failed",
                    "owner leg dial failed; failing open to message taking"
                );
                return self
                    .fail_open(session, &request, &conference, "dial_failed")
                    .await;
            }
        };
        tracing::info!(
            call_sid = %request.call.call_sid,
            conference = %conference,
            leg = %leg,
            owner_app = %request.owner_app.as_str(),
            event = "transfer_leg_dialed",
            "owner app leg dialed; waiting for join"
        );

        let joined = tokio::time::timeout(self.config.leg_join_timeout, owner_joined).await;
        match joined {
            Ok(Ok(())) => {
                let briefing = self.whisper_owner(&request, &leg).await;
                self.bridge(session, &request, conference, leg, briefing)
                    .await
            }
            Ok(Err(_)) => {
                tracing::warn!(
                    call_sid = %request.call.call_sid,
                    conference = %conference,
                    leg = %leg,
                    event = "transfer_join_signal_closed",
                    "owner join signal closed; failing open to message taking"
                );
                self.fail_open(session, &request, &conference, "join_signal_closed")
                    .await
            }
            Err(_) => {
                tracing::warn!(
                    call_sid = %request.call.call_sid,
                    conference = %conference,
                    leg = %leg,
                    timeout_ms = u64::try_from(self.config.leg_join_timeout.as_millis())
                        .unwrap_or(u64::MAX),
                    event = "transfer_leg_join_timeout",
                    "owner leg join timed out; failing open to message taking"
                );
                self.fail_open(session, &request, &conference, "leg_join_timeout")
                    .await
            }
        }
    }

    async fn whisper_owner(
        &self,
        request: &AcceptRequest,
        leg: &LegId,
    ) -> Option<BriefingPlayback> {
        let pipeline = self.whisper.as_ref()?;
        let produced = match pipeline.produce(&request.briefing).await {
            Ok(produced) => produced,
            Err(err) => {
                tracing::warn!(
                    call_sid = %request.call.call_sid,
                    leg = %leg,
                    error = %err,
                    event = "briefing_skipped",
                    "whisper briefing unavailable; bridging without briefing"
                );
                return None;
            }
        };
        let audio_bytes = produced.audio.len();
        tracing::info!(
            call_sid = %request.call.call_sid,
            leg = %leg,
            mark = whisper::BOUNDARY_START,
            words = produced.briefing.words,
            audio_bytes,
            event = "briefing_mark",
            "private briefing playback starting on owner leg"
        );
        if let Err(err) = self
            .telephony
            .play_to_owner_leg(leg.clone(), AudioRef::Mulaw8k(produced.audio))
            .await
        {
            tracing::warn!(
                call_sid = %request.call.call_sid,
                leg = %leg,
                mark = whisper::BOUNDARY_START,
                error = %err,
                event = "briefing_play_failed",
                "owner-leg briefing playback failed; bridging without briefing"
            );
            return None;
        }
        tracing::info!(
            call_sid = %request.call.call_sid,
            leg = %leg,
            mark = whisper::BOUNDARY_DONE,
            words = produced.briefing.words,
            audio_bytes,
            event = "briefing_mark",
            "private briefing playback complete on owner leg; bridging"
        );
        Some(BriefingPlayback {
            briefing: produced.briefing,
            audio_bytes,
            leg: leg.clone(),
            start_mark: whisper::BOUNDARY_START,
            done_mark: whisper::BOUNDARY_DONE,
        })
    }

    async fn bridge(
        &self,
        session: &mut ControlledSession,
        request: &AcceptRequest,
        conference: String,
        leg: LegId,
        briefing: Option<BriefingPlayback>,
    ) -> Result<Outcome, Error> {
        let events = session.apply_trigger(Trigger::TransferCompleted)?;
        self.notify_phase(request, Phase::Bridged).await;
        tracing::info!(
            call_sid = %request.call.call_sid,
            conference = %conference,
            leg = %leg,
            briefing_played = briefing.is_some(),
            event = "transfer_bridged",
            state = "ended",
            "owner leg joined; caller and owner bridged"
        );
        Ok(Outcome::Bridged {
            conference,
            leg,
            events,
            briefing,
        })
    }

    async fn fail_open(
        &self,
        session: &mut ControlledSession,
        request: &AcceptRequest,
        conference: &str,
        reason: &'static str,
    ) -> Result<Outcome, Error> {
        let events = match session.apply_trigger(Trigger::TransferFailed) {
            Ok(events) => events,
            Err(err) => {
                tracing::warn!(
                    call_sid = %request.call.call_sid,
                    conference = %conference,
                    reason,
                    error = %err,
                    event = "transfer_fail_open_state_error",
                    "fail-open transition rejected"
                );
                Vec::new()
            }
        };
        self.notify_phase(request, Phase::FailOpen).await;
        let announcement = self.config.fail_open_message.clone();
        tracing::warn!(
            call_sid = %request.call.call_sid,
            conference = %conference,
            reason,
            announcement = %announcement,
            state = policy::state_name(session.state()),
            event = "transfer_fail_open",
            "owner leg unavailable; agent announces fail-open line and takes message"
        );
        Ok(Outcome::FailOpen {
            conference: conference.to_owned(),
            reason,
            announcement,
            state: session.state(),
            events,
        })
    }

    async fn notify_phase(&self, request: &AcceptRequest, phase: Phase) {
        let Some(notify) = &self.notify else {
            return;
        };
        let notification = notification_for(request, phase);
        if let Err(err) = notify.send(&notification).await {
            tracing::warn!(
                call_sid = %request.call.call_sid,
                phase = phase.as_str(),
                error = %err,
                event = "transfer_notify_failed",
                "transfer notification update failed"
            );
            return;
        }
        tracing::info!(
            call_sid = %request.call.call_sid,
            phase = phase.as_str(),
            update = true,
            event = "notify_sent",
            "owner push sent"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conference_name_matches_call_sid() {
        assert_eq!(conference_name("CA123"), "call-CA123");
    }

    #[test]
    fn default_config_uses_twenty_second_timeout_and_hinglish_line() {
        let config = Config::default();
        assert_eq!(config.leg_join_timeout, Duration::from_secs(20));
        assert_eq!(config.fail_open_message, "connect nahi ho pa raha");
    }

    #[test]
    fn notification_for_stages_reuses_call_tag_and_is_pii_safe() {
        let Ok(call) =
            CallContext::new("CA049", "CALLER-4", Some("Family".to_owned()), "97xxxx3435")
        else {
            return;
        };
        let request = AcceptRequest {
            tenant_id: TenantId::new(uuid::Uuid::from_u128(1)),
            call,
            owner_app: AppIdentity::new("owner-app"),
            toggle: ToggleState::On,
            briefing: whisper::Snapshot::default(),
        };
        for phase in [Phase::Connecting, Phase::Bridged, Phase::FailOpen] {
            let notification = notification_for(&request, phase);
            assert_eq!(notification.call_sid, "CA049");
            assert_eq!(notification.tenant_id, request.tenant_id);
            assert_eq!(notification.body, "Family · CALLER-4 · 97xxxx3435");
            assert_eq!(
                notification.data.get("update").map(String::as_str),
                Some("true")
            );
            assert_eq!(
                notification.data.get("transfer").map(String::as_str),
                Some(phase.as_str())
            );
            assert_eq!(
                notification.data.get("event").map(String::as_str),
                Some(phase.event_name())
            );
            assert_eq!(
                notification.data.get("direct").map(String::as_str),
                Some("on")
            );
            assert!(notification.body.contains("97xxxx3435"));
        }
    }
}
