//! LiveKit room bridge session app (T-089, ADR-023).
//!
//! Joins the call's voice room `call-<call_sid>` as the `agent-bridge`
//! participant through the [`VoiceRoom`] port, publishes caller audio frames
//! (canonical 8 kHz PCM16) into the room and forwards owner audio frames from
//! the room back to the caller. Ends and closes the room bridge when the
//! caller stream closes, the room drops, or either direction errors — on the
//! Exotel trial closing the media stream ends the call.

use std::sync::Arc;
use std::time::Duration;

use ports::voice_room::{
    AudioFrame as RoomAudioFrame, JoinRequest, ParticipantIdentity, RoomBridge, RoomName,
    RoomToken, TokenRequest, VoiceRoom,
};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

use crate::identity::tenant_for;
use crate::media::{AudioFrame, Outbound, SessionContext, SessionFactory};
use crate::usage_meter::{ParticipantMeter, UsageSink};

/// Participant identity the gateway bridge joins the call room as (ADR-023).
pub const BRIDGE_IDENTITY: &str = "agent-bridge";

/// Default join-token lifetime in seconds (inside the adapter's 60–120 s window).
pub const DEFAULT_TOKEN_TTL_SECS: u64 = 90;

/// Shortest join-token lifetime the voice-room adapter accepts, in seconds.
pub const MIN_TOKEN_TTL_SECS: u64 = 60;

/// Longest join-token lifetime the voice-room adapter accepts, in seconds.
pub const MAX_TOKEN_TTL_SECS: u64 = 120;

/// Join attempts before the bridge gives up on transient room errors.
pub const JOIN_ATTEMPTS: u32 = 3;

/// Fixed delay between join attempts.
pub const JOIN_RETRY_DELAY: Duration = Duration::from_millis(250);

/// Upper bound on one room publish before the caller frame is dropped, so a
/// stalled room (for example no subscriber yet, SDK capture queue full) never
/// blocks inbound processing or shutdown.
const PUBLISH_TIMEOUT: Duration = Duration::from_millis(40);

/// How often the bridge samples the room's participant count for
/// participant-minute metering (T-090).
const METER_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// Upper bound on recording one session's usage after the room is closed, so a
/// slow database never delays session end.
const USAGE_RECORD_TIMEOUT: Duration = Duration::from_secs(2);

/// Errors produced while parsing bridge settings.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    /// The token TTL value is not an unsigned integer.
    #[error("LIVEKIT_TOKEN_TTL_SECS is not a number")]
    NotANumber,
    /// The token TTL value is outside the 60–120 second window.
    #[error("LIVEKIT_TOKEN_TTL_SECS must be between 60 and 120")]
    OutOfRange,
}

/// Bridge settings (join-token lifetime and optional usage metering sink).
#[derive(Clone)]
pub struct Settings {
    /// Join-token lifetime; the voice-room adapter validates 60–120 s at mint.
    pub token_ttl: Duration,
    /// Optional participant-minute usage sink; `None` disables metering.
    pub usage: Option<Arc<dyn UsageSink>>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            token_ttl: Duration::from_secs(DEFAULT_TOKEN_TTL_SECS),
            usage: None,
        }
    }
}

impl Settings {
    /// Parses `LIVEKIT_TOKEN_TTL_SECS` text into a validated token TTL.
    pub fn parse_token_ttl(raw: &str) -> Result<Duration, SettingsError> {
        let secs = raw
            .trim()
            .parse::<u64>()
            .map_err(|_| SettingsError::NotANumber)?;
        if !(MIN_TOKEN_TTL_SECS..=MAX_TOKEN_TTL_SECS).contains(&secs) {
            return Err(SettingsError::OutOfRange);
        }
        Ok(Duration::from_secs(secs))
    }
}

/// Builds a [`SessionFactory`] that bridges each call session into its
/// LiveKit-style voice room via `voice_room`.
pub fn factory(voice_room: Arc<dyn VoiceRoom>, settings: Settings) -> SessionFactory {
    Arc::new(move |ctx, inbound, outbound| {
        let voice_room = Arc::clone(&voice_room);
        let settings = settings.clone();
        Box::pin(async move {
            run(voice_room, settings, ctx, inbound, outbound).await;
        })
    })
}

/// Runs one bridge session: mint a join token, join room `call-<call_sid>` as
/// [`BRIDGE_IDENTITY`], relay audio both ways until either side ends, then
/// always close the room bridge.
pub async fn run(
    voice_room: Arc<dyn VoiceRoom>,
    settings: Settings,
    ctx: SessionContext,
    inbound: mpsc::Receiver<AudioFrame>,
    outbound: mpsc::Sender<Outbound>,
) {
    let room = RoomName::new(format!("call-{}", ctx.call_sid));
    let identity = ParticipantIdentity::new(BRIDGE_IDENTITY);
    let request = TokenRequest {
        room: room.clone(),
        identity: identity.clone(),
        ttl: settings.token_ttl,
    };
    let token = match voice_room.mint_token(&request).await {
        Ok(token) => token,
        Err(err) => {
            tracing::warn!(
                call_sid = %ctx.call_sid,
                room = %room,
                identity = %identity,
                error = %err,
                "voice room token mint failed"
            );
            return;
        }
    };
    let Some(mut bridge) = join_with_retry(voice_room.as_ref(), &room, &identity, token).await
    else {
        return;
    };
    tracing::info!(
        call_sid = %ctx.call_sid,
        room = %room,
        identity = %identity,
        "voice room bridge joined"
    );
    let participant_ms = bridge_io(bridge.as_mut(), inbound, outbound).await;
    if let Err(err) = bridge.close().await {
        tracing::warn!(
            call_sid = %ctx.call_sid,
            room = %room,
            error = %err,
            "voice room bridge close failed"
        );
    }
    if let Some(usage) = settings.usage.as_ref() {
        let tenant = tenant_for(&ctx.tenant);
        match tokio::time::timeout(
            USAGE_RECORD_TIMEOUT,
            usage.record(tenant, &ctx.call_sid, participant_ms),
        )
        .await
        {
            Ok(()) => {}
            Err(_) => {
                tracing::warn!(
                    call_sid = %ctx.call_sid,
                    "voice room usage record timed out"
                );
            }
        }
    }
    tracing::info!(
        call_sid = %ctx.call_sid,
        room = %room,
        participant_ms,
        "voice room bridge stopped"
    );
}

async fn join_with_retry(
    voice_room: &dyn VoiceRoom,
    room: &RoomName,
    identity: &ParticipantIdentity,
    token: RoomToken,
) -> Option<Box<dyn RoomBridge>> {
    let mut attempt = 0;
    while attempt < JOIN_ATTEMPTS {
        attempt = attempt.saturating_add(1);
        let request = JoinRequest {
            room: room.clone(),
            identity: identity.clone(),
            token: token.clone(),
        };
        match voice_room.join(&request).await {
            Ok(bridge) => return Some(bridge),
            Err(err) if attempt < JOIN_ATTEMPTS => {
                tracing::warn!(
                    room = %room,
                    identity = %identity,
                    attempt,
                    error = %err,
                    "voice room join failed; retrying"
                );
                tokio::time::sleep(JOIN_RETRY_DELAY).await;
            }
            Err(err) => {
                tracing::error!(
                    room = %room,
                    identity = %identity,
                    attempt,
                    error = %err,
                    "voice room join failed"
                );
            }
        }
    }
    None
}

#[derive(Debug)]
enum Step {
    Inbound(Option<AudioFrame>),
    Remote(ports::voice_room::Result<Option<RoomAudioFrame>>),
    Tick,
}

/// Relays audio until either side ends and returns the session's integrated
/// participant-milliseconds (room participant count × time) for metering.
async fn bridge_io(
    bridge: &mut dyn RoomBridge,
    mut inbound: mpsc::Receiver<AudioFrame>,
    outbound: mpsc::Sender<Outbound>,
) -> u64 {
    let mut meter = ParticipantMeter::new(tokio::time::Instant::now(), bridge.participant_count());
    let mut tick = tokio::time::interval_at(
        tokio::time::Instant::now() + METER_SAMPLE_INTERVAL,
        METER_SAMPLE_INTERVAL,
    );
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        // The caller stream is gone; drop any queued backlog and let the room close.
        if inbound.is_closed() {
            break;
        }
        // The `recv` future borrows the bridge mutably only for the select; it
        // is dropped before `publish` runs. The port guarantees `recv` is
        // cancellation-safe, so losing the race drops no remote frames.
        let step = {
            let remote = bridge.recv();
            tokio::pin!(remote);
            tokio::select! {
                _ = tick.tick() => Step::Tick,
                incoming = inbound.recv() => Step::Inbound(incoming),
                frame = &mut remote => Step::Remote(frame),
            }
        };
        match step {
            Step::Tick => {
                meter.sample(tokio::time::Instant::now(), bridge.participant_count());
            }
            Step::Inbound(Some(frame)) => {
                let publish = bridge.publish(RoomAudioFrame::new(frame.pcm));
                match tokio::time::timeout(PUBLISH_TIMEOUT, publish).await {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        tracing::warn!(error = %err, "voice room publish failed");
                        break;
                    }
                    Err(_) => {
                        // Real-time audio: drop the stale backlog so a stalled
                        // room never builds latency or delays shutdown.
                        while inbound.try_recv().is_ok() {}
                    }
                }
            }
            Step::Inbound(None) => {
                break;
            }
            Step::Remote(Ok(Some(frame))) => {
                // Real-time audio: drop the frame when the caller side is
                // behind instead of blocking the bridge and inbound handling.
                match outbound.try_send(Outbound::Audio(frame.samples().to_vec())) {
                    Ok(()) | Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Closed(_)) => break,
                }
            }
            Step::Remote(Ok(None)) => break,
            Step::Remote(Err(err)) => {
                tracing::warn!(error = %err, "voice room recv failed");
                break;
            }
        }
    }
    meter.finish(tokio::time::Instant::now())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    use async_trait::async_trait;
    use ports::voice_room::{Error as RoomError, Result as RoomResult};

    use ports::pii_vault::TenantId;

    use super::*;
    use crate::test_log::{capture_logs, captured_text};

    type RemoteRx = mpsc::Receiver<RoomResult<Option<RoomAudioFrame>>>;

    struct MockRoom {
        minted: Mutex<Vec<TokenRequest>>,
        joined: Mutex<Vec<JoinRequest>>,
        join_failures: AtomicUsize,
        mint_error: Mutex<Option<RoomError>>,
        publish_error: Arc<Mutex<Option<RoomError>>>,
        publish_stall: Arc<Mutex<Option<Duration>>>,
        close_error: Arc<Mutex<Option<RoomError>>>,
        participants: Arc<AtomicUsize>,
        remote_rx: Mutex<Option<RemoteRx>>,
        published_tx: mpsc::UnboundedSender<Vec<i16>>,
        closed: Arc<AtomicUsize>,
    }

    struct MockBridge {
        published_tx: mpsc::UnboundedSender<Vec<i16>>,
        remote_rx: RemoteRx,
        publish_error: Arc<Mutex<Option<RoomError>>>,
        publish_stall: Arc<Mutex<Option<Duration>>>,
        close_error: Arc<Mutex<Option<RoomError>>>,
        participants: Arc<AtomicUsize>,
        closed: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl RoomBridge for MockBridge {
        async fn publish(&self, frame: RoomAudioFrame) -> RoomResult<()> {
            let error = self
                .publish_error
                .lock()
                .ok()
                .and_then(|guard| guard.clone());
            if let Some(err) = error {
                return Err(err);
            }
            let stall = self.publish_stall.lock().ok().and_then(|guard| *guard);
            if let Some(delay) = stall {
                tokio::time::sleep(delay).await;
            }
            let _ = self.published_tx.send(frame.samples().to_vec());
            Ok(())
        }

        async fn recv(&mut self) -> RoomResult<Option<RoomAudioFrame>> {
            match self.remote_rx.recv().await {
                Some(item) => item,
                None => Ok(None),
            }
        }

        async fn close(&mut self) -> RoomResult<()> {
            self.closed.fetch_add(1, Ordering::SeqCst);
            let error = self.close_error.lock().ok().and_then(|guard| guard.clone());
            match error {
                Some(err) => Err(err),
                None => Ok(()),
            }
        }

        fn participant_count(&self) -> u32 {
            u32::try_from(self.participants.load(Ordering::SeqCst)).unwrap_or(u32::MAX)
        }
    }

    #[async_trait]
    impl VoiceRoom for MockRoom {
        async fn mint_token(&self, request: &TokenRequest) -> RoomResult<RoomToken> {
            if let Ok(mut minted) = self.minted.lock() {
                minted.push(request.clone());
            }
            let error = self.mint_error.lock().ok().and_then(|guard| guard.clone());
            if let Some(err) = error {
                return Err(err);
            }
            Ok(RoomToken::new(format!(
                "token-{}-{}",
                request.room, request.identity
            )))
        }

        async fn join(&self, request: &JoinRequest) -> RoomResult<Box<dyn RoomBridge>> {
            if let Ok(mut joined) = self.joined.lock() {
                joined.push(request.clone());
            }
            let failures = self.join_failures.load(Ordering::SeqCst);
            if failures > 0 {
                self.join_failures.fetch_sub(1, Ordering::SeqCst);
                return Err(RoomError::Timeout);
            }
            let remote_rx = match self
                .remote_rx
                .lock()
                .ok()
                .and_then(|mut guard| guard.take())
            {
                Some(rx) => rx,
                None => return Err(RoomError::ServerError),
            };
            Ok(Box::new(MockBridge {
                published_tx: self.published_tx.clone(),
                remote_rx,
                publish_error: Arc::clone(&self.publish_error),
                publish_stall: Arc::clone(&self.publish_stall),
                close_error: Arc::clone(&self.close_error),
                participants: Arc::clone(&self.participants),
                closed: Arc::clone(&self.closed),
            }))
        }
    }

    struct Handles {
        room: Arc<MockRoom>,
        voice_room: Arc<dyn VoiceRoom>,
        published_rx: mpsc::UnboundedReceiver<Vec<i16>>,
        remote_tx: mpsc::Sender<RoomResult<Option<RoomAudioFrame>>>,
        closed: Arc<AtomicUsize>,
    }

    fn mock_room() -> Handles {
        let (published_tx, published_rx) = mpsc::unbounded_channel();
        let (remote_tx, remote_rx) = mpsc::channel(16);
        let closed = Arc::new(AtomicUsize::new(0));
        let room = Arc::new(MockRoom {
            minted: Mutex::new(Vec::new()),
            joined: Mutex::new(Vec::new()),
            join_failures: AtomicUsize::new(0),
            mint_error: Mutex::new(None),
            publish_error: Arc::new(Mutex::new(None)),
            publish_stall: Arc::new(Mutex::new(None)),
            close_error: Arc::new(Mutex::new(None)),
            participants: Arc::new(AtomicUsize::new(2)),
            remote_rx: Mutex::new(Some(remote_rx)),
            published_tx,
            closed: Arc::clone(&closed),
        });
        let voice_room: Arc<dyn VoiceRoom> = room.clone();
        Handles {
            room,
            voice_room,
            published_rx,
            remote_tx,
            closed,
        }
    }

    fn ctx() -> SessionContext {
        SessionContext {
            call_sid: "CA123".to_owned(),
            stream_sid: "MZ123".to_owned(),
            tenant: "personal".to_owned(),
            session: "sess-1".to_owned(),
            caller: crate::identity::CallerContext {
                alias: ports::pii_vault::CallerAlias::new("CALLER-42"),
                label: None,
                masked: "91xxxxxx3210".to_owned(),
            },
        }
    }

    #[tokio::test]
    async fn bridge_joins_call_room_as_agent_bridge_and_relays_audio() {
        let _ = capture_logs();
        let Handles {
            room,
            voice_room,
            mut published_rx,
            remote_tx,
            closed,
        } = mock_room();
        let app = factory(Arc::clone(&voice_room), Settings::default());
        let (in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        let handle = tokio::spawn(app(ctx(), in_rx, out_tx));

        // Caller → room.
        assert!(in_tx.send(AudioFrame { pcm: vec![1, 2, 3] }).await.is_ok());
        let published = tokio::time::timeout(Duration::from_secs(5), published_rx.recv()).await;
        assert!(
            matches!(published, Ok(Some(ref pcm)) if *pcm == vec![1, 2, 3]),
            "caller frame was not published to the room"
        );

        // Owner → caller.
        assert!(remote_tx
            .send(Ok(Some(RoomAudioFrame::new(vec![9, 8, 7]))))
            .await
            .is_ok());
        let outbound = tokio::time::timeout(Duration::from_secs(5), out_rx.recv()).await;
        assert_eq!(
            outbound.ok().flatten(),
            Some(Outbound::Audio(vec![9, 8, 7]))
        );

        // Token request and join request carry the ADR-023 room/identity/TTL.
        if let Ok(minted) = room.minted.lock() {
            assert_eq!(minted.len(), 1);
            assert_eq!(minted[0].room.as_str(), "call-CA123");
            assert_eq!(minted[0].identity.as_str(), BRIDGE_IDENTITY);
            assert_eq!(minted[0].ttl, Duration::from_secs(DEFAULT_TOKEN_TTL_SECS));
        }
        if let Ok(joined) = room.joined.lock() {
            assert_eq!(joined.len(), 1);
            assert_eq!(joined[0].room.as_str(), "call-CA123");
            assert_eq!(joined[0].identity.as_str(), "agent-bridge");
            assert_eq!(joined[0].token.as_str(), "token-call-CA123-agent-bridge");
        }
        assert_eq!(closed.load(Ordering::SeqCst), 0);

        // WS closed → bridge closed and session ends.
        drop(in_tx);
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))), "bridge task did not finish");
        assert_eq!(closed.load(Ordering::SeqCst), 1);
        assert!(out_rx.recv().await.is_none(), "outbound channel left open");

        // Logs name the room/identity but never the join token.
        let logs = captured_text();
        assert!(logs.contains("voice room bridge joined"));
        assert!(logs.contains("call-CA123"));
        assert!(!logs.contains("token-call-CA123-agent-bridge"));
    }

    #[tokio::test(start_paused = true)]
    async fn bridge_retries_transient_join_failures_then_succeeds() {
        let Handles {
            room,
            voice_room,
            mut published_rx,
            remote_tx,
            closed,
        } = mock_room();
        room.join_failures.store(2, Ordering::SeqCst);
        let app = factory(Arc::clone(&voice_room), Settings::default());
        let (in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        let handle = tokio::spawn(app(ctx(), in_rx, out_tx));

        assert!(in_tx.send(AudioFrame { pcm: vec![4, 5] }).await.is_ok());
        let published = tokio::time::timeout(Duration::from_secs(5), published_rx.recv()).await;
        assert!(matches!(published, Ok(Some(ref pcm)) if *pcm == vec![4, 5]));
        if let Ok(joined) = room.joined.lock() {
            assert_eq!(joined.len(), 3, "expected two failed attempts + one join");
        }
        // Remote room close ends the session cleanly.
        assert!(remote_tx.send(Ok(None)).await.is_ok());
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
        assert_eq!(closed.load(Ordering::SeqCst), 1);
        assert!(out_rx.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn bridge_gives_up_after_join_attempts_exhausted() {
        let Handles {
            room,
            voice_room,
            closed,
            remote_tx,
            ..
        } = mock_room();
        room.join_failures.store(
            usize::try_from(JOIN_ATTEMPTS).unwrap_or(0),
            Ordering::SeqCst,
        );
        let app = factory(Arc::clone(&voice_room), Settings::default());
        let (in_tx, _in_rx) = mpsc::channel(8);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        let handle = tokio::spawn(app(ctx(), _in_rx, out_tx));
        drop(in_tx);
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
        if let Ok(joined) = room.joined.lock() {
            assert_eq!(joined.len(), usize::try_from(JOIN_ATTEMPTS).unwrap_or(0));
        }
        assert_eq!(closed.load(Ordering::SeqCst), 0, "nothing to close");
        assert!(out_rx.recv().await.is_none());
        drop(remote_tx);
    }

    #[tokio::test]
    async fn bridge_ends_when_remote_room_closes_or_errors() {
        let Handles {
            room: _,
            voice_room,
            remote_tx,
            closed,
            ..
        } = mock_room();
        let app = factory(Arc::clone(&voice_room), Settings::default());
        let (in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        let handle = tokio::spawn(app(ctx(), in_rx, out_tx));
        assert!(remote_tx.send(Ok(None)).await.is_ok());
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
        assert_eq!(closed.load(Ordering::SeqCst), 1);
        assert!(out_rx.recv().await.is_none());
        drop(in_tx);

        // An errored remote recv also ends the session and closes the bridge.
        let Handles {
            room: _,
            voice_room,
            remote_tx,
            closed,
            ..
        } = mock_room();
        let app = factory(Arc::clone(&voice_room), Settings::default());
        let (_in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, _out_rx) = mpsc::channel(8);
        let handle = tokio::spawn(app(ctx(), in_rx, out_tx));
        assert!(remote_tx.send(Err(RoomError::Disconnected)).await.is_ok());
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
        assert_eq!(closed.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn bridge_closes_when_publish_fails_or_caller_gone() {
        let Handles {
            room,
            voice_room,
            remote_tx,
            closed,
            ..
        } = mock_room();
        if let Ok(mut guard) = room.publish_error.lock() {
            *guard = Some(RoomError::Disconnected);
        }
        let app = factory(Arc::clone(&voice_room), Settings::default());
        let (in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, _out_rx) = mpsc::channel(8);
        let handle = tokio::spawn(app(ctx(), in_rx, out_tx));
        assert!(in_tx.send(AudioFrame { pcm: vec![1] }).await.is_ok());
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
        assert_eq!(closed.load(Ordering::SeqCst), 1);
        drop(remote_tx);
        drop(in_tx);
    }

    #[tokio::test]
    async fn bridge_ends_without_join_when_mint_fails() {
        let Handles {
            room,
            voice_room,
            closed,
            remote_tx,
            ..
        } = mock_room();
        if let Ok(mut guard) = room.mint_error.lock() {
            *guard = Some(RoomError::AuthFailed);
        }
        let app = factory(Arc::clone(&voice_room), Settings::default());
        let (_in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        let handle = tokio::spawn(app(ctx(), in_rx, out_tx));
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
        if let Ok(joined) = room.joined.lock() {
            assert!(joined.is_empty(), "join must not run without a token");
        }
        assert_eq!(closed.load(Ordering::SeqCst), 0);
        assert!(out_rx.recv().await.is_none());
        drop(remote_tx);
    }

    #[test]
    fn parse_token_ttl_bounds() {
        for secs in [60_u64, 90, 120] {
            assert_eq!(
                Settings::parse_token_ttl(&secs.to_string()),
                Ok(Duration::from_secs(secs))
            );
        }
        for raw in ["59", "121", "0", "abc", ""] {
            assert!(matches!(
                Settings::parse_token_ttl(raw),
                Err(SettingsError::NotANumber | SettingsError::OutOfRange)
            ));
        }
        assert_eq!(Settings::default().token_ttl, Duration::from_secs(90));
    }

    #[tokio::test(start_paused = true)]
    async fn bridge_drops_stalled_publish_and_still_closes() {
        let Handles {
            room,
            voice_room,
            published_rx: _published_rx,
            remote_tx: _remote_tx,
            closed,
        } = mock_room();
        if let Ok(mut guard) = room.publish_stall.lock() {
            *guard = Some(Duration::from_secs(5));
        }
        let app = factory(Arc::clone(&voice_room), Settings::default());
        let (in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, _out_rx) = mpsc::channel(8);
        let handle = tokio::spawn(app(ctx(), in_rx, out_tx));

        assert!(in_tx.send(AudioFrame { pcm: vec![1, 2, 3] }).await.is_ok());
        // Auto-advances past PUBLISH_TIMEOUT; the stalled publish is dropped.
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(in_tx);
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(
            matches!(joined, Ok(Ok(()))),
            "stalled publish must not block bridge shutdown"
        );
        assert_eq!(closed.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn bridge_serves_remote_audio_while_inbound_stream_is_continuous() {
        let Handles {
            room,
            voice_room,
            published_rx: _published_rx,
            remote_tx,
            closed: _closed,
        } = mock_room();
        if let Ok(mut guard) = room.publish_stall.lock() {
            *guard = Some(Duration::from_millis(2));
        }
        let app = factory(Arc::clone(&voice_room), Settings::default());
        let (in_tx, in_rx) = mpsc::channel(32);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        // Keep the caller channel permanently full, like a continuous 20 ms
        // media stream at 50 fps, so the bridge is always ready on inbound.
        while in_tx.try_send(AudioFrame { pcm: vec![1, 2, 3] }).is_ok() {}
        let producer = tokio::spawn(async move {
            loop {
                if in_tx.send(AudioFrame { pcm: vec![1, 2, 3] }).await.is_err() {
                    break;
                }
            }
        });
        let handle = tokio::spawn(app(ctx(), in_rx, out_tx));
        assert!(remote_tx
            .send(Ok(Some(RoomAudioFrame::new(vec![9, 8, 7]))))
            .await
            .is_ok());
        let outbound = tokio::time::timeout(Duration::from_millis(500), out_rx.recv()).await;
        producer.abort();
        handle.abort();
        assert_eq!(
            outbound.ok().flatten(),
            Some(Outbound::Audio(vec![9, 8, 7])),
            "remote audio must not be starved by continuous caller audio"
        );
    }

    #[tokio::test]
    async fn bridge_drops_remote_audio_when_outbound_is_full() {
        let Handles {
            room: _room,
            voice_room,
            mut published_rx,
            remote_tx,
            closed,
        } = mock_room();
        let app = factory(Arc::clone(&voice_room), Settings::default());
        let (in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, _out_rx) = mpsc::channel(8);
        let handle = tokio::spawn(app(ctx(), in_rx, out_tx));
        // Flood the room side beyond the outbound queue while nobody drains it.
        for _ in 0..32 {
            assert!(remote_tx
                .send(Ok(Some(RoomAudioFrame::new(vec![9, 8, 7]))))
                .await
                .is_ok());
        }
        // Inbound still flows and shutdown still completes.
        assert!(in_tx.send(AudioFrame { pcm: vec![1, 2, 3] }).await.is_ok());
        let published = tokio::time::timeout(Duration::from_secs(5), published_rx.recv()).await;
        assert!(matches!(published, Ok(Some(ref pcm)) if *pcm == vec![1, 2, 3]));
        drop(in_tx);
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(
            matches!(joined, Ok(Ok(()))),
            "full outbound queue must not block the bridge"
        );
        assert_eq!(closed.load(Ordering::SeqCst), 1);
    }

    struct MockSink {
        calls: Mutex<Vec<(TenantId, String, u64)>>,
    }

    impl MockSink {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
            })
        }

        fn recorded(&self) -> Vec<(TenantId, String, u64)> {
            self.calls
                .lock()
                .map(|guard| guard.clone())
                .unwrap_or_default()
        }
    }

    #[async_trait]
    impl UsageSink for MockSink {
        async fn record(&self, tenant: TenantId, call_sid: &str, participant_ms: u64) {
            if let Ok(mut guard) = self.calls.lock() {
                guard.push((tenant, call_sid.to_owned(), participant_ms));
            }
        }
    }

    fn settings_with_usage(sink: &Arc<MockSink>) -> Settings {
        let usage: Arc<dyn UsageSink> = sink.clone();
        Settings {
            token_ttl: Duration::from_secs(DEFAULT_TOKEN_TTL_SECS),
            usage: Some(usage),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn bridge_meters_participant_minutes_once_per_session() {
        let Handles {
            room: _room,
            voice_room,
            mut published_rx,
            remote_tx: _remote_tx,
            closed,
        } = mock_room();
        let sink = MockSink::new();
        let app = factory(Arc::clone(&voice_room), settings_with_usage(&sink));
        let (in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, _out_rx) = mpsc::channel(8);
        let handle = tokio::spawn(app(ctx(), in_rx, out_tx));

        assert!(in_tx.send(AudioFrame { pcm: vec![1, 2, 3] }).await.is_ok());
        let published = tokio::time::timeout(Duration::from_secs(5), published_rx.recv()).await;
        assert!(matches!(published, Ok(Some(ref pcm)) if *pcm == vec![1, 2, 3]));

        // 2 participants (bridge + owner) for 2 minutes = 4 participant-minutes.
        tokio::time::sleep(Duration::from_secs(120)).await;
        drop(in_tx);
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
        assert_eq!(closed.load(Ordering::SeqCst), 1);

        let recorded = sink.recorded();
        assert_eq!(recorded.len(), 1, "one metering record per bridge session");
        assert_eq!(recorded[0].0, TenantId::new(uuid::Uuid::from_u128(1)));
        assert_eq!(recorded[0].1, "CA123");
        assert_eq!(recorded[0].2, 240_000);
        assert_eq!(crate::usage_meter::participant_minutes(recorded[0].2), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn usage_recorded_once_across_join_retries() {
        let Handles {
            room,
            voice_room,
            mut published_rx,
            remote_tx: _remote_tx,
            closed: _closed,
        } = mock_room();
        room.join_failures.store(2, Ordering::SeqCst);
        let sink = MockSink::new();
        let app = factory(Arc::clone(&voice_room), settings_with_usage(&sink));
        let (in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, _out_rx) = mpsc::channel(8);
        let handle = tokio::spawn(app(ctx(), in_rx, out_tx));

        assert!(in_tx.send(AudioFrame { pcm: vec![4, 5] }).await.is_ok());
        let published = tokio::time::timeout(Duration::from_secs(5), published_rx.recv()).await;
        assert!(matches!(published, Ok(Some(ref pcm)) if *pcm == vec![4, 5]));
        if let Ok(joined) = room.joined.lock() {
            assert_eq!(joined.len(), 3, "two failed joins + one successful join");
        }

        // 2 participants for 60 s = 2 participant-minutes, metered once.
        tokio::time::sleep(Duration::from_secs(60)).await;
        drop(in_tx);
        let done = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(done, Ok(Ok(()))));
        let recorded = sink.recorded();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].2, 120_000);
        assert_eq!(crate::usage_meter::participant_minutes(recorded[0].2), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn usage_not_recorded_when_join_attempts_exhausted_or_mint_fails() {
        // Join never succeeds → nothing metered.
        let Handles {
            room,
            voice_room,
            remote_tx: _remote_tx,
            closed: _closed,
            ..
        } = mock_room();
        room.join_failures.store(
            usize::try_from(JOIN_ATTEMPTS).unwrap_or(0),
            Ordering::SeqCst,
        );
        let sink = MockSink::new();
        let app = factory(Arc::clone(&voice_room), settings_with_usage(&sink));
        let (in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, _out_rx) = mpsc::channel(8);
        let handle = tokio::spawn(app(ctx(), in_rx, out_tx));
        drop(in_tx);
        let done = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(done, Ok(Ok(()))));
        assert!(sink.recorded().is_empty());

        // Mint fails → nothing metered.
        let Handles {
            room,
            voice_room,
            remote_tx: _remote_tx,
            closed: _closed,
            ..
        } = mock_room();
        if let Ok(mut guard) = room.mint_error.lock() {
            *guard = Some(RoomError::AuthFailed);
        }
        let app = factory(Arc::clone(&voice_room), settings_with_usage(&sink));
        let (_in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, _out_rx) = mpsc::channel(8);
        let handle = tokio::spawn(app(ctx(), in_rx, out_tx));
        let done = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(done, Ok(Ok(()))));
        assert!(sink.recorded().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn usage_recorded_once_when_room_close_fails() {
        let Handles {
            room,
            voice_room,
            mut published_rx,
            remote_tx: _remote_tx,
            closed,
        } = mock_room();
        if let Ok(mut guard) = room.close_error.lock() {
            *guard = Some(RoomError::Disconnected);
        }
        let sink = MockSink::new();
        let app = factory(Arc::clone(&voice_room), settings_with_usage(&sink));
        let (in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, _out_rx) = mpsc::channel(8);
        let handle = tokio::spawn(app(ctx(), in_rx, out_tx));
        assert!(in_tx.send(AudioFrame { pcm: vec![1] }).await.is_ok());
        let published = tokio::time::timeout(Duration::from_secs(5), published_rx.recv()).await;
        assert!(matches!(published, Ok(Some(ref pcm)) if *pcm == vec![1]));
        tokio::time::sleep(Duration::from_secs(30)).await;
        drop(in_tx);
        let done = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(done, Ok(Ok(()))));
        assert_eq!(closed.load(Ordering::SeqCst), 1);
        let recorded = sink.recorded();
        assert_eq!(recorded.len(), 1, "close failure must not drop metering");
        assert_eq!(recorded[0].2, 60_000);
    }

    #[tokio::test(start_paused = true)]
    async fn reconnect_records_each_session_once_without_double_count() {
        let sink = MockSink::new();
        for _session in 0..2 {
            let Handles {
                room: _room,
                voice_room,
                mut published_rx,
                remote_tx: _remote_tx,
                closed,
            } = mock_room();
            let app = factory(Arc::clone(&voice_room), settings_with_usage(&sink));
            let (in_tx, in_rx) = mpsc::channel(8);
            let (out_tx, _out_rx) = mpsc::channel(8);
            let handle = tokio::spawn(app(ctx(), in_rx, out_tx));
            assert!(in_tx.send(AudioFrame { pcm: vec![7] }).await.is_ok());
            let published = tokio::time::timeout(Duration::from_secs(5), published_rx.recv()).await;
            assert!(matches!(published, Ok(Some(ref pcm)) if *pcm == vec![7]));
            tokio::time::sleep(Duration::from_secs(60)).await;
            drop(in_tx);
            let done = tokio::time::timeout(Duration::from_secs(5), handle).await;
            assert!(matches!(done, Ok(Ok(()))));
            assert_eq!(closed.load(Ordering::SeqCst), 1);
        }
        let recorded = sink.recorded();
        assert_eq!(recorded.len(), 2, "one record per reconnected session");
        assert!(recorded
            .iter()
            .all(|(_, call_sid, ms)| { call_sid == "CA123" && *ms == 120_000 }));
    }
}
