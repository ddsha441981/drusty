//! Quota-reset scheduler (T-078): sweeps the predictive key drain tracker
//! and re-enables keys whose daily quota window rolled over.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use router::drain::Tracker;

/// How often the scheduler sweeps for keys past their reset instant.
pub const RESET_POLL_INTERVAL: Duration = Duration::from_secs(60);

/// Calls [`Tracker::reset_due`] with the wall clock every
/// [`RESET_POLL_INTERVAL`], logging a sweep summary when keys rolled over.
pub async fn run_scheduler(tracker: Arc<Tracker>) {
    let mut ticker = tokio::time::interval(RESET_POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        let rolled = tracker.reset_due(SystemTime::now());
        if !rolled.is_empty() {
            tracing::info!(
                keys = rolled.len(),
                event = "key_quota_reset_sweep",
                "quota reset sweep re-enabled keys"
            );
        }
    }
}
