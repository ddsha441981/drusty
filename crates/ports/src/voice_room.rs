//! Voice-room port: provider-agnostic data-leg room contract for app takeover (T-086).
//!
//! The gateway joins a call's room as a bridge participant and exchanges audio
//! with the owner's companion app over a realtime room (ADR-023). Core and
//! gateway only ever see [`VoiceRoom`], [`RoomBridge`] and their value types
//! (ADR-014); the canonical call-path audio format is mono 16-bit PCM at 8 kHz.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;

/// Canonical call-path sample rate in Hz (mono 16-bit signed PCM).
pub const SAMPLE_RATE_HZ: u32 = 8_000;

/// Name of a voice room; the gateway uses one room per call.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RoomName(String);

impl RoomName {
    /// Wraps a room name.
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// Borrows the room name as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RoomName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Identity of a participant inside a voice room (for example `owner` or `agent-bridge`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ParticipantIdentity(String);

impl ParticipantIdentity {
    /// Wraps a participant identity.
    pub fn new(identity: impl Into<String>) -> Self {
        Self(identity.into())
    }

    /// Borrows the identity as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ParticipantIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Short-lived, room-scoped join token for one participant.
///
/// The token is secret material: `Debug` is redacted so it can never reach logs.
#[derive(Clone, PartialEq, Eq)]
pub struct RoomToken(String);

impl RoomToken {
    /// Wraps a signed join token.
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    /// Borrows the raw token for the transport handshake only — never log it.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RoomToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RoomToken(***)")
    }
}

/// Parameters for minting a short-lived room join token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenRequest {
    /// Room the token is scoped to.
    pub room: RoomName,
    /// Identity the participant joins as.
    pub identity: ParticipantIdentity,
    /// Token lifetime (short: seconds, not hours).
    pub ttl: Duration,
}

/// Parameters for joining a room as the gateway bridge participant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinRequest {
    /// Room to join.
    pub room: RoomName,
    /// Identity the bridge joins as.
    pub identity: ParticipantIdentity,
    /// Short-lived join token minted for that identity and room.
    pub token: RoomToken,
}

/// One call-path audio frame: mono 16-bit signed PCM at 8 kHz (160 samples = 20 ms).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFrame {
    samples: Vec<i16>,
}

impl AudioFrame {
    /// Wraps decoded 8 kHz mono PCM16 samples.
    pub fn new(samples: Vec<i16>) -> Self {
        Self { samples }
    }

    /// Borrows the PCM16 samples.
    pub fn samples(&self) -> &[i16] {
        &self.samples
    }

    /// Returns `true` when the frame carries no samples.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }
}

/// Errors returned by voice-room operations; callers branch on these variants.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Provider rejected the configured credentials or token.
    #[error("voice room authentication failed")]
    AuthFailed,
    /// Provider throttled the request; retry later with backoff.
    #[error("voice room rate limited")]
    RateLimited,
    /// Provider did not respond in time.
    #[error("voice room request timed out")]
    Timeout,
    /// Provider returned a server-side error.
    #[error("voice room server error")]
    ServerError,
    /// Request was rejected as invalid and must not be retried as-is.
    #[error("voice room request invalid")]
    InvalidRequest,
    /// The room connection or remote participant stream dropped.
    #[error("voice room disconnected")]
    Disconnected,
    /// The adapter does not support this operation yet.
    #[error("voice room operation not supported")]
    Unsupported,
}

/// Result alias for voice-room operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Provider-agnostic voice-room operations used by the gateway (ADR-023).
///
/// Ports are consumed as `Arc<dyn VoiceRoom>`; `#[async_trait]` keeps the trait
/// dyn-compatible.
#[async_trait]
pub trait VoiceRoom: Send + Sync {
    /// Mints a short-lived, room-scoped join token for one participant.
    ///
    /// Implementations reject non-positive or excessive lifetimes with
    /// [`Error::InvalidRequest`].
    async fn mint_token(&self, request: &TokenRequest) -> Result<RoomToken>;

    /// Joins `request.room` as `request.identity` and returns the audio bridge
    /// handle (publish local frames, receive remote participant frames).
    async fn join(&self, request: &JoinRequest) -> Result<Box<dyn RoomBridge>>;
}

/// Live audio bridge for one joined room participant.
///
/// Both directions use the canonical 8 kHz PCM16 call-path format; the adapter
/// resamples to/from the room's native rate.
#[async_trait]
pub trait RoomBridge: Send {
    /// Publishes one call-path audio frame to the room.
    async fn publish(&self, frame: AudioFrame) -> Result<()>;

    /// Awaits the next remote participant audio frame.
    ///
    /// Resolves to `Ok(None)` once the room connection has closed. The future
    /// is cancellation-safe: dropping it loses no frames.
    async fn recv(&mut self) -> Result<Option<AudioFrame>>;

    /// Leaves the room and releases the connection.
    async fn close(&mut self) -> Result<()>;

    /// Returns the number of participants currently in the room, including
    /// this bridge (at least 1 once joined).
    ///
    /// Sampled by the gateway for participant-minute metering (T-090); must be
    /// cheap and non-blocking.
    fn participant_count(&self) -> u32;
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};

    use super::*;

    /// Minimal bridge double proving [`RoomBridge`] is implementable and object-safe.
    struct MockBridge {
        published: Mutex<Vec<AudioFrame>>,
        incoming: VecDeque<AudioFrame>,
        closed: bool,
    }

    #[async_trait]
    impl RoomBridge for MockBridge {
        async fn publish(&self, frame: AudioFrame) -> Result<()> {
            if let Ok(mut out) = self.published.lock() {
                out.push(frame);
            }
            Ok(())
        }

        async fn recv(&mut self) -> Result<Option<AudioFrame>> {
            Ok(self.incoming.pop_front())
        }

        async fn close(&mut self) -> Result<()> {
            self.closed = true;
            Ok(())
        }

        fn participant_count(&self) -> u32 {
            2
        }
    }

    /// Minimal room double proving [`VoiceRoom`] is implementable and object-safe.
    struct MockRoom;

    #[async_trait]
    impl VoiceRoom for MockRoom {
        async fn mint_token(&self, request: &TokenRequest) -> Result<RoomToken> {
            if request.ttl.is_zero() {
                return Err(Error::InvalidRequest);
            }
            Ok(RoomToken::new(format!(
                "token-{}-{}",
                request.room, request.identity
            )))
        }

        async fn join(&self, request: &JoinRequest) -> Result<Box<dyn RoomBridge>> {
            if request.token.as_str().is_empty() {
                return Err(Error::AuthFailed);
            }
            Ok(Box::new(MockBridge {
                published: Mutex::new(Vec::new()),
                incoming: VecDeque::from([AudioFrame::new(vec![1, -1, 2, -2])]),
                closed: false,
            }))
        }
    }

    fn assert_voice_room<T: VoiceRoom + 'static>() {}
    fn assert_room_bridge<T: RoomBridge + 'static>() {}

    /// Polls a future that is expected to be immediately ready (the mocks never yield).
    fn poll_now<F: std::future::Future>(fut: F) -> Option<F::Output> {
        let mut fut = std::pin::pin!(fut);
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(value) => Some(value),
            Poll::Pending => None,
        }
    }

    #[test]
    fn newtypes_expose_accessors_and_display() {
        let room = RoomName::new("call-CA1");
        assert_eq!(room.as_str(), "call-CA1");
        assert_eq!(room.to_string(), "call-CA1");

        let identity = ParticipantIdentity::new("owner");
        assert_eq!(identity.as_str(), "owner");
        assert_eq!(identity.to_string(), "owner");
    }

    #[test]
    fn room_token_debug_is_redacted() {
        let token = RoomToken::new("super-secret-token");
        assert_eq!(token.as_str(), "super-secret-token");
        let debug = format!("{token:?}");
        assert!(debug.contains("***"));
        assert!(!debug.contains("super-secret-token"));
    }

    #[test]
    fn audio_frame_round_trips_samples() {
        let frame = AudioFrame::new(vec![0, 10, -10]);
        assert_eq!(frame.samples(), &[0, 10, -10]);
        assert!(!frame.is_empty());
        assert!(AudioFrame::new(Vec::new()).is_empty());
        assert_eq!(SAMPLE_RATE_HZ, 8_000);
    }

    #[test]
    fn error_variants_have_distinct_messages() {
        assert_eq!(
            Error::AuthFailed.to_string(),
            "voice room authentication failed"
        );
        assert_eq!(Error::RateLimited.to_string(), "voice room rate limited");
        assert_eq!(Error::Timeout.to_string(), "voice room request timed out");
        assert_eq!(Error::ServerError.to_string(), "voice room server error");
        assert_eq!(
            Error::InvalidRequest.to_string(),
            "voice room request invalid"
        );
        assert_eq!(Error::Disconnected.to_string(), "voice room disconnected");
        assert_eq!(
            Error::Unsupported.to_string(),
            "voice room operation not supported"
        );
    }

    #[test]
    fn mint_token_rejects_zero_ttl() {
        let room: Arc<dyn VoiceRoom> = Arc::new(MockRoom);
        let request = TokenRequest {
            room: RoomName::new("call-CA1"),
            identity: ParticipantIdentity::new("owner"),
            ttl: Duration::ZERO,
        };
        assert!(matches!(
            poll_now(room.mint_token(&request)),
            Some(Err(Error::InvalidRequest))
        ));
    }

    #[test]
    fn mock_room_mints_joins_publishes_and_closes() {
        assert_voice_room::<MockRoom>();
        assert_room_bridge::<MockBridge>();
        let room: Arc<dyn VoiceRoom> = Arc::new(MockRoom);

        let request = TokenRequest {
            room: RoomName::new("call-CA1"),
            identity: ParticipantIdentity::new("owner"),
            ttl: Duration::from_secs(90),
        };
        let token_result = poll_now(room.mint_token(&request));
        assert!(matches!(
            &token_result,
            Some(Ok(token)) if token.as_str() == "token-call-CA1-owner"
        ));
        let Some(Ok(token)) = token_result else {
            return;
        };

        let join = JoinRequest {
            room: RoomName::new("call-CA1"),
            identity: ParticipantIdentity::new("agent-bridge"),
            token: token.clone(),
        };
        let join_result = poll_now(room.join(&join));
        assert!(matches!(&join_result, Some(Ok(_))));
        let Some(Ok(mut bridge)) = join_result else {
            return;
        };

        assert!(matches!(
            poll_now(bridge.publish(AudioFrame::new(vec![5, -5]))),
            Some(Ok(()))
        ));
        assert!(matches!(
            poll_now(bridge.recv()),
            Some(Ok(Some(frame))) if frame.samples() == [1, -1, 2, -2]
        ));
        assert!(matches!(poll_now(bridge.recv()), Some(Ok(None))));
        assert_eq!(bridge.participant_count(), 2);
        assert!(matches!(poll_now(bridge.close()), Some(Ok(()))));
    }

    #[test]
    fn join_rejects_empty_token() {
        let room: Arc<dyn VoiceRoom> = Arc::new(MockRoom);
        let join = JoinRequest {
            room: RoomName::new("call-CA1"),
            identity: ParticipantIdentity::new("owner"),
            token: RoomToken::new(""),
        };
        assert!(matches!(
            poll_now(room.join(&join)),
            Some(Err(Error::AuthFailed))
        ));
    }
}
