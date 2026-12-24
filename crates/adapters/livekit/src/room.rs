//! Room bridge over the official LiveKit Rust SDK (T-087, ADR-023).
//!
//! [`Client`] implements `ports::VoiceRoom`: it mints short-lived tokens and
//! joins a room as a self-hosted bridge participant, publishing caller audio
//! through a manual `NativeAudioSource` track and subscribing to remote
//! participant audio. Both directions are canonical 8 kHz PCM16 on the port
//! side and 48 kHz PCM16 on the SDK side (Opus encode/decode happens inside
//! libwebrtc).

use std::borrow::Cow;

use async_trait::async_trait;
use futures_util::StreamExt as _;
use livekit_sdk::prelude::{
    LocalAudioTrack, LocalTrack, RemoteTrack, Room, RoomError, RoomEvent, RoomOptions,
    TrackPublishOptions, TrackSource,
};
use livekit_sdk::rtc_engine::EngineError;
use livekit_sdk::webrtc::audio_frame::AudioFrame as SdkAudioFrame;
use livekit_sdk::webrtc::audio_source::native::NativeAudioSource;
use livekit_sdk::webrtc::audio_source::{AudioSourceOptions, RtcAudioSource};
use livekit_sdk::webrtc::audio_stream::native::NativeAudioStream;
use livekit_sdk::webrtc::audio_track::RtcAudioTrack;
use ports::voice_room::{
    AudioFrame, Error, JoinRequest, Result, RoomBridge, RoomToken, TokenRequest, VoiceRoom,
};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

use crate::config::Config;
use crate::resample;

/// Name of the local audio track the bridge publishes.
pub const TRACK_NAME: &str = "call-audio";
/// Bound on the SDK-side capture buffer (ms, multiple of 10); provides
/// backpressure from `capture_frame` instead of unbounded queuing.
pub const CAPTURE_QUEUE_MS: u32 = 100;
/// Bound on decoded remote frames waiting for `RoomBridge::recv`.
pub const AUDIO_QUEUE_FRAMES: usize = 32;

// `NativeAudioSource::new` asserts the queue size is a positive multiple of 10 ms.
const _: () = assert!(CAPTURE_QUEUE_MS >= 10 && CAPTURE_QUEUE_MS.is_multiple_of(10));

/// LiveKit-backed implementation of the `ports::VoiceRoom` port.
#[derive(Clone)]
pub struct Client {
    config: Config,
}

impl Client {
    /// Creates a client bound to the given LiveKit configuration.
    pub fn new(config: Config) -> Self {
        Self { config }
    }

    /// Borrows the underlying configuration.
    pub fn config(&self) -> &Config {
        &self.config
    }
}

#[async_trait]
impl VoiceRoom for Client {
    async fn mint_token(&self, request: &TokenRequest) -> Result<RoomToken> {
        crate::token::mint(&self.config, request)
    }

    async fn join(&self, request: &JoinRequest) -> Result<Box<dyn RoomBridge>> {
        if request.token.as_str().trim().is_empty()
            || request.identity.as_str().trim().is_empty()
            || request.room.as_str().trim().is_empty()
        {
            return Err(Error::InvalidRequest);
        }

        // `RoomOptions::default()` sets `auto_subscribe: true`.
        let (room, events) = Room::connect(
            self.config.url(),
            request.token.as_str(),
            RoomOptions::default(),
        )
        .await
        .map_err(map_room_error)?;

        let source = NativeAudioSource::new(
            AudioSourceOptions::default(),
            resample::ROOM_RATE_HZ,
            1,
            CAPTURE_QUEUE_MS,
        );
        let track =
            LocalAudioTrack::create_audio_track(TRACK_NAME, RtcAudioSource::Native(source.clone()));
        let publish_options = TrackPublishOptions {
            source: TrackSource::Microphone,
            ..TrackPublishOptions::default()
        };
        if let Err(err) = room
            .local_participant()
            .publish_track(LocalTrack::Audio(track), publish_options)
            .await
        {
            let _ = room.close().await;
            return Err(map_room_error(err));
        }

        let (audio_tx, audio_rx) = mpsc::channel::<AudioFrame>(AUDIO_QUEUE_FRAMES);
        Ok(Box::new(Bridge {
            room,
            events,
            audio_rx,
            audio_tx,
            source,
            closed: false,
        }))
    }
}

struct Bridge {
    room: Room,
    events: mpsc::UnboundedReceiver<RoomEvent>,
    audio_rx: mpsc::Receiver<AudioFrame>,
    audio_tx: mpsc::Sender<AudioFrame>,
    source: NativeAudioSource,
    closed: bool,
}

#[async_trait]
impl RoomBridge for Bridge {
    async fn publish(&self, frame: AudioFrame) -> Result<()> {
        if self.closed {
            return Err(Error::Disconnected);
        }
        if frame.is_empty() {
            return Ok(());
        }
        let upsampled = resample::upsample_8k_to_48k(frame.samples());
        let samples_per_channel =
            u32::try_from(upsampled.len()).map_err(|_| Error::InvalidRequest)?;
        let sdk_frame = SdkAudioFrame {
            data: Cow::Owned(upsampled),
            sample_rate: resample::ROOM_RATE_HZ,
            num_channels: 1,
            samples_per_channel,
        };
        self.source
            .capture_frame(&sdk_frame)
            .await
            .map_err(|_| Error::ServerError)
    }

    async fn recv(&mut self) -> Result<Option<AudioFrame>> {
        loop {
            tokio::select! {
                biased;
                frame = self.audio_rx.recv() => {
                    return Ok(frame);
                }
                event = self.events.recv() => {
                    match event {
                        None => return Ok(None),
                        Some(RoomEvent::Disconnected { .. }) => return Ok(None),
                        Some(RoomEvent::TrackSubscribed { track, .. }) => {
                            if let RemoteTrack::Audio(audio) = track {
                                spawn_audio_pump(audio.rtc_track(), self.audio_tx.clone());
                            }
                        }
                        Some(_) => {}
                    }
                }
            }
        }
    }

    async fn close(&mut self) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        match self.room.close().await {
            Ok(()) | Err(RoomError::AlreadyClosed) => Ok(()),
            Err(err) => Err(map_room_error(err)),
        }
    }

    fn participant_count(&self) -> u32 {
        // The local bridge participant plus every remote participant in the
        // room (owner app, optional observer).
        let remote = self.room.remote_participants().len();
        1_u32.saturating_add(u32::try_from(remote).unwrap_or(u32::MAX))
    }
}

fn spawn_audio_pump(track: RtcAudioTrack, tx: mpsc::Sender<AudioFrame>) {
    let sample_rate = i32::try_from(resample::ROOM_RATE_HZ).unwrap_or(48_000);
    let mut stream = NativeAudioStream::new(track, sample_rate, 1);
    tokio::spawn(async move {
        while let Some(frame) = stream.next().await {
            let downsampled = resample::downsample_48k_to_8k(&frame.data);
            if downsampled.is_empty() {
                continue;
            }
            match tx.try_send(AudioFrame::new(downsampled)) {
                Ok(()) => {}
                // Consumer is behind: drop the frame instead of growing latency.
                Err(TrySendError::Full(_)) => {}
                Err(TrySendError::Closed(_)) => break,
            }
        }
    });
}

fn map_room_error(err: RoomError) -> Error {
    match err {
        RoomError::Request { .. } => Error::AuthFailed,
        RoomError::AlreadyClosed => Error::Disconnected,
        RoomError::TrackAlreadyPublished => Error::InvalidRequest,
        RoomError::Engine(EngineError::Connection(_)) => Error::Disconnected,
        RoomError::Engine(EngineError::Signal(_)) => Error::AuthFailed,
        _ => Error::ServerError,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_room_error_variants() {
        assert_eq!(
            map_room_error(RoomError::AlreadyClosed),
            Error::Disconnected
        );
        assert_eq!(
            map_room_error(RoomError::TrackAlreadyPublished),
            Error::InvalidRequest
        );
        assert_eq!(
            map_room_error(RoomError::Internal("boom".to_owned())),
            Error::ServerError
        );
        assert_eq!(
            map_room_error(RoomError::Engine(EngineError::Connection("down".into()))),
            Error::Disconnected
        );
    }
}
