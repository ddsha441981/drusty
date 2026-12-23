//! In-memory FCM double for tests (T-047): records deliveries, can fail on demand.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use async_trait::async_trait;
use ports::notify::{Error as NotifyError, Notification, Notify};

/// Recording notify double; `set_failing(true)` makes sends return a rejection.
#[derive(Default)]
pub struct FakeFcm {
    sent: Mutex<Vec<Notification>>,
    failing: AtomicBool,
}

impl FakeFcm {
    /// Creates an empty recording double.
    pub fn new() -> Self {
        Self::default()
    }

    /// Toggles simulated provider failure.
    pub fn set_failing(&self, failing: bool) {
        self.failing.store(failing, Ordering::SeqCst);
    }

    /// Returns a snapshot of every notification accepted so far.
    pub fn sent(&self) -> Vec<Notification> {
        match self.sent.lock() {
            Ok(list) => list.clone(),
            Err(_) => Vec::new(),
        }
    }
}

#[async_trait]
impl Notify for FakeFcm {
    async fn send(&self, notification: &Notification) -> Result<(), NotifyError> {
        if self.failing.load(Ordering::SeqCst) {
            return Err(NotifyError::Rejected(503));
        }
        match self.sent.lock() {
            Ok(mut list) => {
                list.push(notification.clone());
                Ok(())
            }
            Err(_) => Err(NotifyError::Rejected(500)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fake_records_and_fails_on_demand() {
        let fake = FakeFcm::new();
        fake.set_failing(true);
        let notification = Notification {
            tenant_id: ports::pii_vault::TenantId::new(uuid::Uuid::from_u128(1)),
            call_sid: "CA1".to_owned(),
            title: "Incoming call".to_owned(),
            body: "CALLER-1 · 98xxxx3210".to_owned(),
            data: std::collections::BTreeMap::new(),
        };
        assert!(fake.send(&notification).await.is_err());
        assert!(fake.sent().is_empty());
        fake.set_failing(false);
        assert!(fake.send(&notification).await.is_ok());
        assert_eq!(fake.sent().len(), 1);
    }
}
