//! TTS chunk consumer for the gateway media pump (T-028).
//!
//! Consumes a [`ports::tts::AudioStream`] chunk-by-chunk and forwards 20 ms
//! [`Outbound::Audio`] frames to the bounded media outbound channel. No full
//! utterance is buffered: samples flow as they arrive, residuals carry across
//! chunk boundaries, and a final short frame flushes the tail. Dropping the
//! pump future (barge-in, T-029) stops forwarding immediately.

use futures_util::StreamExt;
use ports::tts::{AudioStream, Error as TtsError, TELEPHONY_SAMPLE_RATE_HZ};
use tokio::sync::mpsc;

use crate::media::Outbound;

/// Samples in one 20 ms telephony frame at 8 kHz.
pub const TELEPHONY_FRAME_SAMPLES: usize = 160;

/// Failure while consuming TTS chunks.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PumpError {
    /// A chunk was not at the canonical 8 kHz call-path sample rate.
    #[error("tts chunk sample rate {0} Hz is not the 8 kHz call-path rate")]
    UnsupportedSampleRate(u32),
    /// The TTS stream returned an error.
    #[error(transparent)]
    Tts(#[from] TtsError),
    /// The media outbound channel closed.
    #[error("media outbound channel closed")]
    OutboundClosed,
}

/// Counters for one pumped utterance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PumpSummary {
    /// Audio chunks consumed from the TTS stream.
    pub chunks: usize,
    /// Outbound frames sent (20 ms frames plus any final residual frame).
    pub frames: usize,
    /// Total PCM samples forwarded.
    pub samples: usize,
}

/// Counters for one barge-in queue flush.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FlushSummary {
    /// Queued [`Outbound::Audio`] frames dropped.
    pub frames: usize,
    /// PCM samples dropped with those frames.
    pub samples: usize,
}

/// Drains all queued outbound messages immediately on barge-in (T-029): drops
/// every [`Outbound::Audio`] frame sitting in the bounded media queue so the
/// caller hears silence at the next playout tick. Synchronous and non-blocking
/// (< 1 ms); the channel stays usable for the next turn.
pub fn flush_outbound(outbound: &mut mpsc::Receiver<Outbound>) -> FlushSummary {
    let mut summary = FlushSummary::default();
    loop {
        match outbound.try_recv() {
            Ok(Outbound::Audio(pcm)) => {
                summary.frames += 1;
                summary.samples += pcm.len();
            }
            Ok(Outbound::Mark(_)) => {}
            Err(_) => break,
        }
    }
    summary
}

/// Consumes `stream` and forwards PCM samples as 20 ms [`Outbound::Audio`]
/// frames as soon as enough samples arrive; returns when the stream finishes.
pub async fn pump_chunks(
    mut stream: AudioStream,
    outbound: &mpsc::Sender<Outbound>,
) -> Result<PumpSummary, PumpError> {
    let mut pending: Vec<i16> = Vec::with_capacity(TELEPHONY_FRAME_SAMPLES * 2);
    let mut summary = PumpSummary::default();
    while let Some(item) = stream.next().await {
        let chunk = item?;
        if chunk.sample_rate_hz() != TELEPHONY_SAMPLE_RATE_HZ {
            return Err(PumpError::UnsupportedSampleRate(chunk.sample_rate_hz()));
        }
        summary.chunks += 1;
        summary.samples += chunk.samples().len();
        pending.extend_from_slice(chunk.samples());
        while pending.len() >= TELEPHONY_FRAME_SAMPLES {
            let frame: Vec<i16> = pending.drain(..TELEPHONY_FRAME_SAMPLES).collect();
            outbound
                .send(Outbound::Audio(frame))
                .await
                .map_err(|_| PumpError::OutboundClosed)?;
            summary.frames += 1;
        }
    }
    if !pending.is_empty() {
        outbound
            .send(Outbound::Audio(pending))
            .await
            .map_err(|_| PumpError::OutboundClosed)?;
        summary.frames += 1;
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use futures_util::stream;
    use ports::tts::{AudioChunk, Error as TtsError};

    use super::*;

    fn stream_of(items: Vec<Result<AudioChunk, TtsError>>) -> AudioStream {
        Box::pin(stream::iter(items))
    }

    #[tokio::test]
    async fn forwards_20ms_frames_and_carries_residual_across_chunks() {
        let (tx, mut rx) = mpsc::channel(8);
        let chunks = vec![
            Ok(AudioChunk::new(vec![1i16; 100], 8_000)),
            Ok(AudioChunk::new(vec![2i16; 100], 8_000)),
            Ok(AudioChunk::new(vec![3i16; 50], 8_000)),
        ];
        let summary = pump_chunks(stream_of(chunks), &tx).await;
        assert_eq!(
            summary,
            Ok(PumpSummary {
                chunks: 3,
                frames: 2,
                samples: 250
            })
        );
        drop(tx);
        let first = rx.recv().await;
        let second = rx.recv().await;
        match first {
            Some(Outbound::Audio(frame)) => {
                assert_eq!(frame.len(), TELEPHONY_FRAME_SAMPLES);
                assert_eq!(frame[0], 1);
                assert_eq!(frame[159], 2);
                assert_eq!(frame[99], 1);
            }
            other => assert!(other.is_none(), "expected audio frame, got {other:?}"),
        }
        match second {
            Some(Outbound::Audio(frame)) => {
                assert_eq!(frame.len(), 90);
                assert_eq!(frame[0], 2);
                assert_eq!(frame[89], 3);
            }
            other => assert!(other.is_none(), "expected residual frame, got {other:?}"),
        }
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn propagates_tts_errors_and_rejects_wrong_sample_rate() {
        let (tx, _rx) = mpsc::channel(4);
        let failed = pump_chunks(stream_of(vec![Err(TtsError::StreamDropped)]), &tx).await;
        assert_eq!(failed, Err(PumpError::Tts(TtsError::StreamDropped)));

        let wrong_rate = pump_chunks(
            stream_of(vec![Ok(AudioChunk::new(vec![0i16; 10], 22_050))]),
            &tx,
        )
        .await;
        assert_eq!(wrong_rate, Err(PumpError::UnsupportedSampleRate(22_050)));
    }

    #[tokio::test]
    async fn flush_outbound_drains_queue_and_keeps_channel_usable() {
        let (tx, mut rx) = mpsc::channel(8);
        for _ in 0..3 {
            assert!(tx
                .send(Outbound::Audio(vec![7i16; TELEPHONY_FRAME_SAMPLES]))
                .await
                .is_ok());
        }
        assert!(tx.send(Outbound::Mark("done".to_owned())).await.is_ok());
        let flushed = flush_outbound(&mut rx);
        assert_eq!(
            flushed,
            FlushSummary {
                frames: 3,
                samples: 3 * TELEPHONY_FRAME_SAMPLES
            }
        );
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert!(tx.send(Outbound::Audio(vec![1i16; 4])).await.is_ok());
        assert_eq!(rx.recv().await, Some(Outbound::Audio(vec![1i16; 4])));
        drop(tx);
        assert_eq!(flush_outbound(&mut rx), FlushSummary::default());
    }

    #[tokio::test]
    async fn reports_closed_outbound_channel() {
        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        let result = pump_chunks(
            stream_of(vec![Ok(AudioChunk::new(vec![0i16; 160], 8_000))]),
            &tx,
        )
        .await;
        assert_eq!(result, Err(PumpError::OutboundClosed));
    }
}
