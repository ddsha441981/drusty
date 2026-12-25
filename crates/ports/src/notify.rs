//! Notify port (T-047): provider-agnostic owner-device push notifications.
//!
//! Notifications carry only the alias token, contact label and masked number —
//! never raw phone numbers or credentials. The `call_sid` doubles as the
//! device-side notification tag so a `ModeDetected` update replaces the same
//! notification in place (T-069 Android semantics). Alarm pushes carry
//! `data.channel = "alarms"` so the push adapter routes them to the Android
//! ALARMS channel with a distinct tag (T-053).

use std::collections::BTreeMap;

use async_trait::async_trait;

use crate::pii_vault::TenantId;

/// Android notification channel id for urgency alarms (T-053/T-069).
///
/// The companion app creates this channel before any push is rendered by the
/// push adapter (`android.notification.channel_id`); policy alarm payloads set
/// `data.channel` to this value.
pub const ALARM_CHANNEL: &str = "alarms";

/// Owner-device push notification rendered by the policy layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// Tenant owning the call.
    pub tenant_id: TenantId,
    /// Provider call identifier; also the device notification tag for in-place updates.
    pub call_sid: String,
    /// Display title copy.
    pub title: String,
    /// Display body copy (alias, label, masked number only).
    pub body: String,
    /// String-only structured data sent alongside the display payload.
    pub data: BTreeMap<String, String>,
}

/// Typed notify errors; never carries PII or credentials.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Transport failed before the provider accepted the message.
    #[error("notify transport failed")]
    Transport(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// Provider rejected the message with a non-success status.
    #[error("notify request rejected with status {0}")]
    Rejected(u16),
}

/// Push delivery boundary implemented by device-notification adapters.
#[async_trait]
pub trait Notify: Send + Sync {
    /// Delivers one notification to the owner's device(s).
    async fn send(&self, notification: &Notification) -> Result<(), Error>;
}
