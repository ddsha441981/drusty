//! Echo bot session app (T-012): loops inbound audio back with a fixed delay,
//! paced at 20 ms per frame, and logs a stage-timer latency line.
//!
//! Pipeline proof only — no business logic. Each inbound [`AudioFrame`] is
//! queued for `delay` (default ≈ 1 s) and then sent back as one
//! [`Outbound::Audio`] per 20 ms playout tick (do not burst, F-06). The
//! logged `max_latency_ms` is the processing latency *excluding* the
//! deliberate echo delay — it must stay under [`LATENCY_BUDGET_MS`].

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior};

use crate::media::{AudioFrame, Outbound, SessionContext, SessionFactory};

/// Frame pacing interval: 20 ms of audio at 8 kHz = 160 samples μ-law.
pub const FRAME_INTERVAL: Duration = Duration::from_millis(20);

/// Default echo delay (~1 s) when `GATEWAY_ECHO_DELAY_MS` is unset.
pub const DEFAULT_DELAY_MS: u64 = 1000;

/// Bounded delay queue capacity (64 frames = 1.28 s at 20 ms/frame). When
/// full the oldest queued frame is dropped so delay never grows unbounded.
pub const MAX_QUEUED_FRAMES: usize = 64;

/// Stage-timer budget for echo processing latency (ms), excluding the delay.
pub const LATENCY_BUDGET_MS: u128 = 300;

/// Emit a latency summary log line every N echoed frames (50 = 1 s audio).
pub const LOG_EVERY_FRAMES: u64 = 50;

/// One frame released from the delay queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleasedFrame {
    /// PCM i16 samples to send back.
    pub pcm: Vec<i16>,
    /// Processing latency from enqueue to release, excluding the echo delay.
    pub latency: Duration,
}

#[derive(Debug)]
struct Queued {
    due: Instant,
    arrival: Instant,
    pcm: Vec<i16>,
}

/// Bounded delay line for echoed frames: enqueue at arrival time, release
/// once `now >= arrival + delay`. Pure data structure (no I/O) for tests.
#[derive(Debug)]
pub struct DelayQueue {
    delay: Duration,
    max_frames: usize,
    queue: VecDeque<Queued>,
}

impl DelayQueue {
    /// Creates an empty queue with the given echo delay and [`MAX_QUEUED_FRAMES`].
    pub fn new(delay: Duration) -> Self {
        Self {
            delay,
            max_frames: MAX_QUEUED_FRAMES,
            queue: VecDeque::new(),
        }
    }

    /// Number of frames currently delayed.
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// True when no frames are queued.
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Queues a frame for release `delay` after `now`. If the queue is full
    /// the oldest frame is dropped (bounded memory, fresh audio wins).
    pub fn enqueue(&mut self, pcm: Vec<i16>, now: Instant) {
        if self.queue.len() >= self.max_frames {
            self.queue.pop_front();
        }
        self.queue.push_back(Queued {
            due: now + self.delay,
            arrival: now,
            pcm,
        });
    }

    /// Pops the front frame if it is due at `now`, with processing latency
    /// (`now - arrival - delay`, saturating at zero).
    pub fn next_due(&mut self, now: Instant) -> Option<ReleasedFrame> {
        let front = self.queue.front()?;
        if now < front.due {
            return None;
        }
        let item = self.queue.pop_front()?;
        let latency = now
            .saturating_duration_since(item.arrival)
            .saturating_sub(self.delay);
        Some(ReleasedFrame {
            pcm: item.pcm,
            latency,
        })
    }
}

fn ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn log_latency(ctx: &SessionContext, frames_echoed: u64, max_latency: Duration) {
    let max_latency_ms = ms(max_latency);
    let budget_ms = u64::try_from(LATENCY_BUDGET_MS).unwrap_or(u64::MAX);
    let within_budget = max_latency.as_millis() < LATENCY_BUDGET_MS;
    if within_budget {
        tracing::info!(
            call_sid = %ctx.call_sid,
            tenant = %ctx.tenant,
            stage = "echo",
            frames_echoed,
            max_latency_ms,
            budget_ms,
            within_budget,
            "echo latency"
        );
    } else {
        tracing::warn!(
            event = "latency_budget_exceeded",
            call_sid = %ctx.call_sid,
            tenant = %ctx.tenant,
            stage = "echo",
            frames_echoed,
            max_latency_ms,
            budget_ms,
            within_budget,
            "echo latency"
        );
    }
}

/// Echo app loop: reads inbound frames, queues them for `delay`, and sends
/// one frame per 20 ms tick back to the caller. Ends when inbound closes or
/// outbound is dropped.
pub async fn run(
    ctx: SessionContext,
    mut inbound: mpsc::Receiver<AudioFrame>,
    outbound: mpsc::Sender<Outbound>,
    delay: Duration,
) {
    let mut queue = DelayQueue::new(delay);
    let mut ticker = tokio::time::interval(FRAME_INTERVAL);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut echoed: u64 = 0;
    let mut max_latency = Duration::ZERO;
    loop {
        tokio::select! {
            frame = inbound.recv() => match frame {
                Some(frame) => queue.enqueue(frame.pcm, Instant::now()),
                None => break,
            },
            _ = ticker.tick() => {
                if let Some(released) = queue.next_due(Instant::now()) {
                    echoed += 1;
                    if released.latency > max_latency {
                        max_latency = released.latency;
                    }
                    if echoed.is_multiple_of(LOG_EVERY_FRAMES) {
                        log_latency(&ctx, echoed, max_latency);
                        max_latency = Duration::ZERO;
                    }
                    if outbound.send(Outbound::Audio(released.pcm)).await.is_err() {
                        break;
                    }
                }
            }
        }
    }
}

/// Echo session factory for the media router with the given delay
/// (`GATEWAY_ECHO_DELAY_MS`, default [`DEFAULT_DELAY_MS`]).
pub fn factory(delay: Duration) -> SessionFactory {
    Arc::new(move |ctx, inbound, outbound| Box::pin(run(ctx, inbound, outbound, delay)))
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn queue_releases_frames_only_after_delay() {
        let start = Instant::now();
        let mut queue = DelayQueue::new(Duration::from_millis(1000));
        queue.enqueue(vec![1, 2, 3], start);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.next_due(start + Duration::from_millis(999)), None);
        let released = queue.next_due(start + Duration::from_millis(1000));
        assert_eq!(
            released,
            Some(ReleasedFrame {
                pcm: vec![1, 2, 3],
                latency: Duration::ZERO,
            })
        );
        assert!(queue.is_empty());
    }

    #[test]
    fn latency_excludes_the_deliberate_delay() {
        let start = Instant::now();
        let mut queue = DelayQueue::new(Duration::from_millis(1000));
        queue.enqueue(vec![7], start);
        let released = queue.next_due(start + Duration::from_millis(1200));
        assert_eq!(
            released,
            Some(ReleasedFrame {
                pcm: vec![7],
                latency: Duration::from_millis(200),
            })
        );
        if let Some(e) = released {
            assert!(e.latency.as_millis() < LATENCY_BUDGET_MS);
        }
        // Queue bounded at MAX_QUEUED_FRAMES.
        let mut full = DelayQueue::new(Duration::from_millis(1000));
        for i in 0..=MAX_QUEUED_FRAMES {
            full.enqueue(vec![i16::try_from(i).unwrap_or(i16::MAX)], start);
        }
        assert_eq!(full.len(), MAX_QUEUED_FRAMES);
        // Oldest (frame 0) was dropped: first released is frame 1.
        assert_eq!(
            full.next_due(start + Duration::from_millis(1000)),
            Some(ReleasedFrame {
                pcm: vec![1],
                latency: Duration::ZERO,
            })
        );
    }

    #[tokio::test(start_paused = true)]
    async fn echo_loop_echoes_after_one_second_and_paces_20ms() {
        let (in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        let handle = tokio::spawn(run(ctx(), in_rx, out_tx, Duration::from_millis(1000)));
        for sample in [1i16, 2, 3] {
            assert!(in_tx
                .send(AudioFrame {
                    pcm: vec![sample; 160],
                })
                .await
                .is_ok());
        }
        // Nothing comes back before the ~1 s delay elapses.
        assert!(
            tokio::time::timeout(Duration::from_millis(900), out_rx.recv())
                .await
                .is_err()
        );
        // Frames come back one per 20 ms tick, in order.
        let first = tokio::time::timeout(Duration::from_millis(200), out_rx.recv()).await;
        assert_eq!(first.ok().flatten(), Some(Outbound::Audio(vec![1; 160])));
        let t1 = Instant::now();
        let second = tokio::time::timeout(Duration::from_millis(200), out_rx.recv()).await;
        assert_eq!(second.ok().flatten(), Some(Outbound::Audio(vec![2; 160])));
        let t2 = Instant::now();
        assert_eq!(t2.duration_since(t1), FRAME_INTERVAL);
        let third = tokio::time::timeout(Duration::from_millis(200), out_rx.recv()).await;
        assert_eq!(third.ok().flatten(), Some(Outbound::Audio(vec![3; 160])));
        let t3 = Instant::now();
        assert_eq!(t3.duration_since(t2), FRAME_INTERVAL);
        // Closing inbound ends the loop.
        drop(in_tx);
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
    }

    #[tokio::test(start_paused = true)]
    async fn echo_loop_does_not_burst_when_frames_arrive_faster_than_playout() {
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let handle = tokio::spawn(run(ctx(), in_rx, out_tx, Duration::from_millis(100)));
        for i in 0..5i16 {
            assert!(in_tx.send(AudioFrame { pcm: vec![i] }).await.is_ok());
        }
        let first = tokio::time::timeout(Duration::from_millis(120), out_rx.recv()).await;
        assert_eq!(first.ok().flatten(), Some(Outbound::Audio(vec![0])));
        let first_at = Instant::now();
        for i in 1..5i16 {
            let got = tokio::time::timeout(Duration::from_millis(120), out_rx.recv()).await;
            assert_eq!(got.ok().flatten(), Some(Outbound::Audio(vec![i])));
        }
        // 5 frames paced 20 ms apart => 80 ms between first and last, not a burst.
        assert_eq!(Instant::now().duration_since(first_at), FRAME_INTERVAL * 4);
        drop(in_tx);
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
    }
}
