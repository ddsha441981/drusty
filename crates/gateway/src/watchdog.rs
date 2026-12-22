//! Latency watchdog stub (T-015): rolling speech→speech p95 with a structured
//! log event. The pass-through degradation triggered above the budget lands
//! in T-052.

use std::collections::VecDeque;

/// Hard latency budget: p95 above this triggers pass-through mode (T-052).
pub const BUDGET_MS: u64 = 3000;

/// Default rolling window size in samples.
pub const DEFAULT_WINDOW: usize = 100;

/// Rolling-window watchdog over speech→speech latency samples (milliseconds).
#[derive(Debug, Clone)]
pub struct Watchdog {
    window: VecDeque<u64>,
    capacity: usize,
}

impl Watchdog {
    /// Creates a watchdog keeping the latest `capacity` samples (minimum 1).
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            window: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    /// Records one speech→speech sample in ms, computes the rolling p95 and
    /// logs `event = "watchdog_p95"` with the p95 metric and budget flag.
    pub fn record(&mut self, sample_ms: u64) -> u64 {
        if self.window.len() == self.capacity {
            self.window.pop_front();
        }
        self.window.push_back(sample_ms);
        let p95_ms = self.p95().unwrap_or(sample_ms);
        let over_budget = p95_ms > BUDGET_MS;
        tracing::info!(
            event = "watchdog_p95",
            metric = "speech_to_speech_p95_ms",
            p95_ms,
            samples = self.window.len(),
            budget_ms = BUDGET_MS,
            over_budget,
            "latency watchdog p95"
        );
        p95_ms
    }

    /// Rolling p95 (nearest-rank) over the current window, `None` when empty.
    pub fn p95(&self) -> Option<u64> {
        let n = self.window.len();
        if n == 0 {
            return None;
        }
        let mut sorted: Vec<u64> = self.window.iter().copied().collect();
        sorted.sort_unstable();
        let rank = (95 * n).div_ceil(100).max(1);
        sorted.get(rank - 1).copied()
    }

    /// Number of samples currently in the rolling window.
    pub fn samples(&self) -> usize {
        self.window.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_log::{capture_logs, captured_text};

    #[test]
    fn empty_window_has_no_p95() {
        let watchdog = Watchdog::new(DEFAULT_WINDOW);
        assert_eq!(watchdog.p95(), None);
        assert_eq!(watchdog.samples(), 0);
    }

    #[test]
    fn p95_uses_nearest_rank() {
        let mut watchdog = Watchdog::new(100);
        for sample in 1..=100 {
            let _ = watchdog.record(sample);
        }
        assert_eq!(watchdog.p95(), Some(95));

        let mut four = Watchdog::new(4);
        for sample in [10, 40, 30, 20] {
            let _ = four.record(sample);
        }
        assert_eq!(four.p95(), Some(40));

        let mut one = Watchdog::new(10);
        let _ = one.record(1234);
        assert_eq!(one.p95(), Some(1234));
    }

    #[test]
    fn window_rolls_out_oldest_samples() {
        let mut watchdog = Watchdog::new(3);
        for sample in [10, 20, 30, 40] {
            let _ = watchdog.record(sample);
        }
        assert_eq!(watchdog.samples(), 3);
        // Window holds [20, 30, 40]; the LPT sample 40 is p95.
        assert_eq!(watchdog.p95(), Some(40));
        // The rolled-out 10 no longer contributes.
        let mut tiny = Watchdog::new(3);
        for sample in [1000, 10, 10, 10] {
            let _ = tiny.record(sample);
        }
        assert_eq!(tiny.p95(), Some(10));
    }

    #[test]
    fn zero_capacity_is_clamped_to_one() {
        let mut watchdog = Watchdog::new(0);
        let _ = watchdog.record(5);
        let _ = watchdog.record(7);
        assert_eq!(watchdog.samples(), 1);
        assert_eq!(watchdog.p95(), Some(7));
    }

    #[test]
    fn record_logs_p95_metric_and_budget_flag() {
        capture_logs();
        let mut ok = Watchdog::new(DEFAULT_WINDOW);
        assert_eq!(ok.record(1500), 1500);
        let logs = captured_text();
        let line = logs
            .lines()
            .find(|line| line.contains("\"p95_ms\":1500"))
            .unwrap_or("");
        assert!(line.contains("\"event\":\"watchdog_p95\""), "logs: {logs}");
        assert!(
            line.contains("\"metric\":\"speech_to_speech_p95_ms\""),
            "line: {line}"
        );
        assert!(line.contains("\"budget_ms\":3000"), "line: {line}");
        assert!(line.contains("\"over_budget\":false"), "line: {line}");

        let mut slow = Watchdog::new(DEFAULT_WINDOW);
        assert_eq!(slow.record(3500), 3500);
        let logs = captured_text();
        let line = logs
            .lines()
            .find(|line| line.contains("\"p95_ms\":3500"))
            .unwrap_or("");
        assert!(line.contains("\"over_budget\":true"), "line: {line}");
    }
}
