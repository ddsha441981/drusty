//! Call event bus, outbox consumer and owner push dispatch (T-047; ADR-017).
//!
//! Domain events are persisted to `events_outbox` (tenant-scoped, payload is
//! alias/label/masked only — never raw numbers), drained in order by the
//! consumer loop onto a `tokio::broadcast` bus, and rendered into owner push
//! notifications: `CallStarted` fires the greeting push and `ModeDetected`
//! updates the same notification in place (same `call_sid` tag, T-069).
//! `UrgencyAlarm` fires a separate high-priority alarm push on the ALARMS
//! channel (`data.channel=alarms`, rendered with a `{call_sid}-alarm` tag by
//! the FCM adapter); T-053 alarm semantics, still zero auto-transfer.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use domain_core::{DomainEvent, Urgency};
use ports::notify::{Notification, Notify, ALARM_CHANNEL};
use ports::pii_vault::TenantId;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use thiserror::Error;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::flow::{ToggleState, ToggleStore};
use crate::modes::ModeKind;

/// Maximum undelivered rows drained per poll.
const OUTBOX_BATCH_SIZE: usize = 32;
/// Default broadcast channel capacity.
pub const EVENT_CHANNEL_CAPACITY: usize = 256;
/// Default outbox poll interval (keeps greeting push well under the 1 s budget).
pub const OUTBOX_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Maximum call-session identifier length.
const MAX_CALL_SID_CHARS: usize = 128;
/// Maximum contact label length.
const MAX_LABEL_CHARS: usize = 64;
/// Maximum masked-number length.
const MAX_MASKED_CHARS: usize = 32;

/// Typed event-bus/outbox errors; never carries PII.
#[derive(Debug, Error)]
pub enum EventError {
    /// Call context failed PII/shape validation.
    #[error("invalid call context: {0}")]
    InvalidContext(&'static str),
    /// Postgres outbox operation failed.
    #[error("outbox database error")]
    Db(#[from] sqlx::Error),
    /// Event could not be serialized/deserialized.
    #[error("invalid call event payload")]
    InvalidPayload,
    /// Push adapter failed to deliver a notification.
    #[error("notification send failed")]
    Notify(#[from] ports::notify::Error),
}

/// PII-safe call context attached to every outbox/bus event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallContext {
    /// Provider call identifier (also the device notification tag).
    pub call_sid: String,
    /// Caller alias token (`CALLER-n`).
    pub alias: String,
    /// Contact label from `contact_labels`, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Masked caller number (for example `97xxxx3435`).
    pub masked: String,
}

impl CallContext {
    /// Validates and builds a call context: alias format, bounded fields and
    /// no raw phone-number runs in label/masked.
    pub fn new(
        call_sid: impl Into<String>,
        alias: impl Into<String>,
        label: Option<String>,
        masked: impl Into<String>,
    ) -> Result<Self, EventError> {
        let call_sid = call_sid.into();
        if call_sid.is_empty()
            || call_sid.chars().count() > MAX_CALL_SID_CHARS
            || call_sid
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(EventError::InvalidContext("call_sid"));
        }
        let alias = alias.into();
        if !is_alias(&alias) {
            return Err(EventError::InvalidContext("alias"));
        }
        let label = match label {
            Some(raw) => {
                let trimmed = raw.trim().to_owned();
                if trimmed.is_empty() {
                    None
                } else if trimmed.chars().count() > MAX_LABEL_CHARS || has_raw_digit_run(&trimmed) {
                    return Err(EventError::InvalidContext("label"));
                } else {
                    Some(trimmed)
                }
            }
            None => None,
        };
        let masked = masked.into();
        if masked.is_empty()
            || masked.chars().count() > MAX_MASKED_CHARS
            || has_raw_digit_run(&masked)
        {
            return Err(EventError::InvalidContext("masked"));
        }
        Ok(Self {
            call_sid,
            alias,
            label,
            masked,
        })
    }
}

/// Call event kind with kind-specific payload fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CallEventKind {
    /// Session started (entering `Greeting`).
    CallStarted,
    /// Mode detected by screening or mid-call switch.
    ModeDetected {
        /// Canonical mode config name.
        mode: String,
    },
    /// Urgency raised during the call.
    UrgencyAlarm {
        /// `low`, `medium` or `high`.
        urgency: String,
    },
    /// A message was taken.
    MessageTaken,
    /// Transfer to the owner leg requested.
    TransferRequested,
    /// Call ended.
    CallEnded,
}

impl CallEventKind {
    /// Outbox `kind` column value.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::CallStarted => "call_started",
            Self::ModeDetected { .. } => "mode_detected",
            Self::UrgencyAlarm { .. } => "urgency_alarm",
            Self::MessageTaken => "message_taken",
            Self::TransferRequested => "transfer_requested",
            Self::CallEnded => "call_ended",
        }
    }

    /// Maps a pure [`DomainEvent`] into the outbox event kind.
    pub fn from_domain(event: DomainEvent) -> Self {
        match event {
            DomainEvent::CallStarted => Self::CallStarted,
            DomainEvent::ModeDetected(mode) => Self::ModeDetected {
                mode: ModeKind::from(mode).as_str().to_owned(),
            },
            DomainEvent::UrgencyAlarm(urgency) => Self::UrgencyAlarm {
                urgency: urgency_str(urgency).to_owned(),
            },
            DomainEvent::MessageTaken => Self::MessageTaken,
            DomainEvent::TransferRequested => Self::TransferRequested,
            DomainEvent::CallEnded => Self::CallEnded,
        }
    }
}

/// Stored/broadcast call event: PII-safe context plus event kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallEvent {
    /// Call context (call_sid, alias, label, masked).
    pub context: CallContext,
    /// Event kind and fields.
    pub kind: CallEventKind,
}

impl CallEvent {
    /// Builds an event from a call context and pure domain event.
    pub fn from_domain(context: &CallContext, event: DomainEvent) -> Self {
        Self {
            context: context.clone(),
            kind: CallEventKind::from_domain(event),
        }
    }
}

/// Tenant-scoped event envelope carried on the bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxEvent {
    /// Tenant owning the call.
    pub tenant_id: TenantId,
    /// The call event.
    pub event: CallEvent,
}

/// Fan-out broadcast bus for drained outbox events.
#[derive(Clone)]
pub struct EventBus {
    sender: broadcast::Sender<OutboxEvent>,
}

impl EventBus {
    /// Creates a bus with the given per-subscriber buffer capacity (min 1).
    pub fn new(capacity: usize) -> Self {
        let (sender, _) = broadcast::channel(capacity.max(1));
        Self { sender }
    }

    /// Publishes one event; returns the number of active subscribers.
    pub fn publish(&self, item: OutboxEvent) -> usize {
        self.sender.send(item).unwrap_or(0)
    }

    /// Subscribes a new receiver to future events.
    pub fn subscribe(&self) -> broadcast::Receiver<OutboxEvent> {
        self.sender.subscribe()
    }
}

/// Postgres-backed `events_outbox` writer and ordered consumer (T-047).
pub struct Outbox {
    pool: PgPool,
}

impl Outbox {
    /// Wraps a connection pool for outbox reads/writes.
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Appends one call event as undelivered and returns its row id.
    pub async fn append(&self, tenant_id: TenantId, event: &CallEvent) -> Result<Uuid, EventError> {
        let payload = serde_json::to_value(event).map_err(|_| EventError::InvalidPayload)?;
        let id = sqlx::query_scalar::<_, String>(
            "INSERT INTO events_outbox (tenant_id, kind, payload) \
             VALUES ($1::uuid, $2, $3) RETURNING id::text",
        )
        .bind(tenant_id.as_uuid().to_string())
        .bind(event.kind.as_str())
        .bind(payload)
        .fetch_one(&self.pool)
        .await?;
        Uuid::parse_str(&id).map_err(|_| EventError::InvalidPayload)
    }

    /// Drains up to `limit` undelivered rows in `ts` order inside one
    /// transaction (`FOR UPDATE SKIP LOCKED`), marks them delivered and
    /// returns parsed events. Malformed rows are logged and marked delivered
    /// so they cannot poison the queue.
    pub async fn drain_once(&self, limit: usize) -> Result<Vec<OutboxEvent>, EventError> {
        let mut tx = self.pool.begin().await?;
        let bound = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = sqlx::query(
            "SELECT id::text AS id, tenant_id::text AS tenant_id, payload::text AS payload \
             FROM events_outbox WHERE delivered = false \
             ORDER BY ts, id LIMIT $1 FOR UPDATE SKIP LOCKED",
        )
        .bind(bound)
        .fetch_all(&mut *tx)
        .await?;

        let mut ids = Vec::with_capacity(rows.len());
        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("id")?;
            let tenant_raw: String = row.try_get("tenant_id")?;
            let payload: String = row.try_get("payload")?;
            ids.push(id);
            let Ok(tenant_uuid) = Uuid::parse_str(&tenant_raw) else {
                tracing::warn!(
                    event = "outbox_event_malformed",
                    "invalid tenant id; skipping row"
                );
                continue;
            };
            match serde_json::from_str::<CallEvent>(&payload) {
                Ok(event) => events.push(OutboxEvent {
                    tenant_id: TenantId::new(tenant_uuid),
                    event,
                }),
                Err(_) => {
                    tracing::warn!(
                        event = "outbox_event_malformed",
                        "invalid event payload; skipping row"
                    );
                }
            }
        }
        for id in ids {
            sqlx::query("UPDATE events_outbox SET delivered = true WHERE id = $1::uuid")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(events)
    }

    /// Drains a batch and publishes every event onto `bus`; returns the count.
    pub async fn pump(&self, bus: &EventBus, limit: usize) -> Result<usize, EventError> {
        let events = self.drain_once(limit).await?;
        let count = events.len();
        for item in events {
            bus.publish(item);
        }
        Ok(count)
    }
}

/// Runs the outbox consumer loop: drains and publishes batches, logging and
/// continuing on transient errors. Intended to be spawned for the process
/// lifetime.
pub async fn run_outbox_consumer(outbox: Outbox, bus: EventBus, interval: Duration) {
    loop {
        if let Err(err) = outbox.pump(&bus, OUTBOX_BATCH_SIZE).await {
            tracing::warn!(%err, event = "outbox_poll_failed", "outbox poll failed");
        }
        tokio::time::sleep(interval).await;
    }
}

/// Maps a bus event to its owner push, if the event produces one.
///
/// `CallStarted` renders the greeting push (label · alias · masked, data
/// `update=false`); `ModeDetected` renders the in-place update (same
/// `call_sid` tag, title carries the mode hint, data `update=true`, `mode`);
/// `UrgencyAlarm` renders a separate alarm push (`data.channel=alarms`,
/// `urgency`, `update=false`, title `Urgency alarm — {Low|Medium|High}`) that
/// the FCM adapter sends on Android's ALARMS channel with a distinct tag.
/// Other events produce no push. Uses Direct ON copy; see
/// [`build_notification_for`] for the toggle-aware variant.
pub fn build_notification(item: &OutboxEvent) -> Option<Notification> {
    build_notification_for(item, ToggleState::On)
}

/// Toggle-aware push builder (T-051): Direct ON keeps the AI-first copy
/// (`Incoming call`); Direct OFF uses the forwarded-arrival copy (`Missed
/// call — AI answering` / `Missed call — mode: {Mode}`) and every payload
/// carries `direct=on|off` so clients can label the source.
pub fn build_notification_for(item: &OutboxEvent, toggle: ToggleState) -> Option<Notification> {
    let ctx = &item.event.context;
    let identity = match &ctx.label {
        Some(label) => format!("{label} · {} · {}", ctx.alias, ctx.masked),
        None => format!("{} · {}", ctx.alias, ctx.masked),
    };
    let mut data = BTreeMap::new();
    data.insert("call_sid".to_owned(), ctx.call_sid.clone());
    data.insert("alias".to_owned(), ctx.alias.clone());
    if let Some(label) = &ctx.label {
        data.insert("label".to_owned(), label.clone());
    }
    data.insert("masked".to_owned(), ctx.masked.clone());
    data.insert("direct".to_owned(), toggle.as_str().to_owned());

    match &item.event.kind {
        CallEventKind::CallStarted => {
            data.insert("event".to_owned(), "call_greeting".to_owned());
            data.insert("update".to_owned(), "false".to_owned());
            let title = match toggle {
                ToggleState::On => "Incoming call",
                ToggleState::Off => "Missed call — AI answering",
            };
            Some(Notification {
                tenant_id: item.tenant_id,
                call_sid: ctx.call_sid.clone(),
                title: title.to_owned(),
                body: identity,
                data,
            })
        }
        CallEventKind::ModeDetected { mode } => {
            let mode_hint = display_mode(mode);
            data.insert("event".to_owned(), "mode_detected".to_owned());
            data.insert("update".to_owned(), "true".to_owned());
            data.insert("mode".to_owned(), mode_hint.to_ascii_lowercase());
            let prefix = match toggle {
                ToggleState::On => "Incoming call",
                ToggleState::Off => "Missed call",
            };
            Some(Notification {
                tenant_id: item.tenant_id,
                call_sid: ctx.call_sid.clone(),
                title: format!("{prefix} — mode: {mode_hint}"),
                body: identity,
                data,
            })
        }
        CallEventKind::UrgencyAlarm { urgency } => {
            let urgency = urgency.to_ascii_lowercase();
            data.insert("event".to_owned(), "urgency_alarm".to_owned());
            data.insert("update".to_owned(), "false".to_owned());
            data.insert("urgency".to_owned(), urgency.clone());
            data.insert("channel".to_owned(), ALARM_CHANNEL.to_owned());
            Some(Notification {
                tenant_id: item.tenant_id,
                call_sid: ctx.call_sid.clone(),
                title: format!("Urgency alarm — {}", display_mode(&urgency)),
                body: identity,
                data,
            })
        }
        CallEventKind::MessageTaken
        | CallEventKind::TransferRequested
        | CallEventKind::CallEnded => None,
    }
}

/// Dispatches bus events to the configured `Notify` adapter.
#[derive(Clone)]
pub struct NotificationDispatcher {
    notify: Arc<dyn Notify>,
    toggle: Option<Arc<ToggleStore>>,
}

impl NotificationDispatcher {
    /// Wraps any `Notify` adapter (FCM client or fake); copy defaults to
    /// Direct ON until [`with_toggle`](Self::with_toggle) attaches a store.
    pub fn new(notify: Arc<dyn Notify>) -> Self {
        Self {
            notify,
            toggle: None,
        }
    }

    /// Attaches a hot-reloadable Direct toggle so each push reads the current
    /// copy branch at dispatch time (T-051).
    pub fn with_toggle(notify: Arc<dyn Notify>, toggle: Arc<ToggleStore>) -> Self {
        Self {
            notify,
            toggle: Some(toggle),
        }
    }

    /// Sends the push for one event, if any; returns whether a push was sent.
    /// Logs `notify_sent` with `latency_ms` and the update flag (never PII).
    pub async fn dispatch(&self, item: &OutboxEvent) -> Result<bool, EventError> {
        let toggle = self
            .toggle
            .as_ref()
            .map_or(ToggleState::On, |store| store.current());
        let Some(notification) = build_notification_for(item, toggle) else {
            return Ok(false);
        };
        let update = matches!(item.event.kind, CallEventKind::ModeDetected { .. });
        let started = Instant::now();
        self.notify.send(&notification).await?;
        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        tracing::info!(
            call_sid = %item.event.context.call_sid,
            update,
            latency_ms,
            event = "notify_sent",
            "owner push sent"
        );
        Ok(true)
    }

    /// Consumes the broadcast channel until it closes; push failures are
    /// logged and skipped so one failed delivery never stops the loop.
    pub async fn run(self, mut rx: broadcast::Receiver<OutboxEvent>) {
        loop {
            match rx.recv().await {
                Ok(item) => {
                    if let Err(err) = self.dispatch(&item).await {
                        tracing::warn!(%err, event = "notify_failed", "owner push failed");
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, event = "event_bus_lagged", "subscriber lagged");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }
}

fn is_alias(alias: &str) -> bool {
    match alias.strip_prefix("CALLER-") {
        Some(rest) => !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

fn has_raw_digit_run(text: &str) -> bool {
    let mut digits = 0usize;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            digits += 1;
            if digits >= 10 {
                return true;
            }
        } else if !matches!(ch, ' ' | '\t' | '.' | '-' | '+') {
            digits = 0;
        }
    }
    false
}

fn urgency_str(urgency: Urgency) -> &'static str {
    match urgency {
        Urgency::Low => "low",
        Urgency::Medium => "medium",
        Urgency::High => "high",
    }
}

fn display_mode(mode: &str) -> String {
    let trimmed = mode.trim();
    let mut chars = trimmed.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Unknown".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain_core::Mode;
    use fcm::FakeFcm;

    fn tenant() -> TenantId {
        TenantId::new(Uuid::from_u128(1))
    }

    fn context() -> Option<CallContext> {
        CallContext::new(
            "CA-045",
            "CALLER-4",
            Some("Family".to_owned()),
            "97xxxx3435",
        )
        .ok()
    }

    fn event(domain: DomainEvent) -> Option<OutboxEvent> {
        context().map(|ctx| OutboxEvent {
            tenant_id: tenant(),
            event: CallEvent::from_domain(&ctx, domain),
        })
    }

    async fn wait_for(fake: &FakeFcm, count: usize, within: Duration) -> Option<Duration> {
        let started = Instant::now();
        loop {
            if fake.sent().len() >= count {
                return Some(started.elapsed());
            }
            if started.elapsed() > within {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    #[test]
    fn context_validation_rejects_raw_numbers_and_bad_aliases() {
        assert!(CallContext::new("CA1", "CALLER-7", None, "98xxxx3210").is_ok());
        assert!(CallContext::new("", "CALLER-7", None, "98xxxx3210").is_err());
        assert!(CallContext::new("CA 1", "CALLER-7", None, "98xxxx3210").is_err());
        assert!(CallContext::new("CA1", "9876543210", None, "98xxxx3210").is_err());
        assert!(CallContext::new("CA1", "CALLER-", None, "98xxxx3210").is_err());
        assert!(CallContext::new(
            "CA1",
            "CALLER-7",
            Some("9876543210".to_owned()),
            "98xxxx3210"
        )
        .is_err());
        assert!(CallContext::new("CA1", "CALLER-7", None, "9876543210").is_err());
        assert!(
            CallContext::new("CA1", "CALLER-7", Some("  ".to_owned()), "98xxxx3210")
                .ok()
                .is_some_and(|ctx| ctx.label.is_none())
        );
    }

    #[test]
    fn greeting_push_has_alias_label_masked_and_no_raw_number() {
        let Some(item) = event(DomainEvent::CallStarted) else {
            return;
        };
        let Some(notification) = build_notification(&item) else {
            return;
        };
        assert_eq!(notification.title, "Incoming call");
        assert_eq!(notification.body, "Family · CALLER-4 · 97xxxx3435");
        assert_eq!(notification.call_sid, "CA-045");
        assert_eq!(
            notification.data.get("event").map(String::as_str),
            Some("call_greeting")
        );
        assert_eq!(
            notification.data.get("update").map(String::as_str),
            Some("false")
        );
        assert_eq!(
            notification.data.get("alias").map(String::as_str),
            Some("CALLER-4")
        );
        assert_eq!(
            notification.data.get("label").map(String::as_str),
            Some("Family")
        );
        assert_eq!(
            notification.data.get("masked").map(String::as_str),
            Some("97xxxx3435")
        );
        assert!(!has_raw_digit_run(&notification.body));

        // No label: body keeps alias + masked.
        let Ok(ctx) = CallContext::new("CA-046", "CALLER-9", None, "98xxxx3210") else {
            return;
        };
        let item = OutboxEvent {
            tenant_id: tenant(),
            event: CallEvent::from_domain(&ctx, DomainEvent::CallStarted),
        };
        let Some(notification) = build_notification(&item) else {
            return;
        };
        assert_eq!(notification.body, "CALLER-9 · 98xxxx3210");
        assert!(!notification.data.contains_key("label"));
    }

    #[test]
    fn mode_detected_update_reuses_call_sid_and_carries_mode_hint() {
        let Some(item) = event(DomainEvent::ModeDetected(Mode::Interview)) else {
            return;
        };
        let Some(notification) = build_notification(&item) else {
            return;
        };
        assert_eq!(notification.call_sid, "CA-045");
        assert_eq!(notification.title, "Incoming call — mode: Interview");
        assert_eq!(notification.body, "Family · CALLER-4 · 97xxxx3435");
        assert_eq!(
            notification.data.get("event").map(String::as_str),
            Some("mode_detected")
        );
        assert_eq!(
            notification.data.get("update").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            notification.data.get("mode").map(String::as_str),
            Some("interview")
        );

        let Some(ended) = event(DomainEvent::CallEnded) else {
            return;
        };
        assert!(build_notification(&ended).is_none());
        let Some(alert) = event(DomainEvent::UrgencyAlarm(Urgency::High)) else {
            return;
        };
        let Some(alarm) = build_notification(&alert) else {
            return;
        };
        assert_eq!(alarm.call_sid, "CA-045");
        assert_eq!(alarm.title, "Urgency alarm — High");
        assert_eq!(alarm.body, "Family · CALLER-4 · 97xxxx3435");
        assert_eq!(
            alarm.data.get("event").map(String::as_str),
            Some("urgency_alarm")
        );
        assert_eq!(
            alarm.data.get("channel").map(String::as_str),
            Some(ALARM_CHANNEL)
        );
        assert_eq!(alarm.data.get("urgency").map(String::as_str), Some("high"));
        assert_eq!(alarm.data.get("update").map(String::as_str), Some("false"));
    }

    #[test]
    fn urgency_alarm_maps_every_level_to_alarm_channel_push() {
        for (urgency, expected_title, expected_data) in [
            (Urgency::Low, "Urgency alarm — Low", "low"),
            (Urgency::Medium, "Urgency alarm — Medium", "medium"),
            (Urgency::High, "Urgency alarm — High", "high"),
        ] {
            let Some(item) = event(DomainEvent::UrgencyAlarm(urgency)) else {
                return;
            };
            let Some(notification) = build_notification_for(&item, ToggleState::Off) else {
                return;
            };
            assert_eq!(notification.title, expected_title);
            assert_eq!(notification.body, "Family · CALLER-4 · 97xxxx3435");
            assert_eq!(
                notification.data.get("urgency").map(String::as_str),
                Some(expected_data)
            );
            assert_eq!(
                notification.data.get("channel").map(String::as_str),
                Some(ALARM_CHANNEL)
            );
            assert_eq!(
                notification.data.get("direct").map(String::as_str),
                Some("off")
            );
            assert_eq!(
                notification.data.get("alias").map(String::as_str),
                Some("CALLER-4")
            );
            assert_eq!(
                notification.data.get("masked").map(String::as_str),
                Some("97xxxx3435")
            );
            assert!(!has_raw_digit_run(&notification.body));
        }
    }

    #[tokio::test]
    async fn greeting_and_mode_update_reach_fake_fcm_within_one_second() {
        let bus = EventBus::new(16);
        let rx = bus.subscribe();
        let fake = Arc::new(FakeFcm::new());
        let handle = tokio::spawn(NotificationDispatcher::new(fake.clone()).run(rx));

        let started = Instant::now();
        if let Some(greeting) = event(DomainEvent::CallStarted) {
            bus.publish(greeting);
        }
        let greeting_wait = wait_for(&fake, 1, Duration::from_secs(1)).await;
        assert!(greeting_wait.is_some(), "greeting push exceeded 1s");
        if let Some(wait) = greeting_wait {
            assert!(wait <= Duration::from_secs(1));
        }
        assert!(started.elapsed() <= Duration::from_secs(1));

        if let Some(update) = event(DomainEvent::ModeDetected(Mode::Interview)) {
            bus.publish(update);
        }
        let update_wait = wait_for(&fake, 2, Duration::from_secs(1)).await;
        assert!(update_wait.is_some(), "mode update push exceeded 1s");

        let sent = fake.sent();
        assert_eq!(sent.len(), 2);
        if let [first, second] = sent.as_slice() {
            assert_eq!(first.call_sid, second.call_sid);
            assert_eq!(first.data.get("update").map(String::as_str), Some("false"));
            assert_eq!(second.data.get("update").map(String::as_str), Some("true"));
            assert_eq!(
                second.data.get("mode").map(String::as_str),
                Some("interview")
            );
            assert_eq!(second.title, "Incoming call — mode: Interview");
        }
        handle.abort();
    }

    #[tokio::test]
    async fn notify_failure_is_logged_and_loop_continues() {
        let bus = EventBus::new(8);
        let rx = bus.subscribe();
        let fake = Arc::new(FakeFcm::new());
        fake.set_failing(true);
        let handle = tokio::spawn(NotificationDispatcher::new(fake.clone()).run(rx));

        if let Some(greeting) = event(DomainEvent::CallStarted) {
            bus.publish(greeting);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(fake.sent().is_empty());

        fake.set_failing(false);
        if let Some(update) = event(DomainEvent::ModeDetected(Mode::Family)) {
            bus.publish(update);
        }
        let wait = wait_for(&fake, 1, Duration::from_secs(1)).await;
        assert!(
            wait.is_some(),
            "dispatcher did not recover after push failure"
        );
        let sent = fake.sent();
        if let [only] = sent.as_slice() {
            assert_eq!(
                only.data.get("event").map(String::as_str),
                Some("mode_detected")
            );
        }
        handle.abort();
    }

    #[test]
    fn direct_off_uses_forwarded_arrival_copy() {
        let Some(greeting) = event(DomainEvent::CallStarted) else {
            return;
        };
        let Some(notification) = build_notification_for(&greeting, ToggleState::Off) else {
            return;
        };
        assert_eq!(notification.title, "Missed call — AI answering");
        assert_eq!(notification.body, "Family · CALLER-4 · 97xxxx3435");
        assert_eq!(
            notification.data.get("direct").map(String::as_str),
            Some("off")
        );
        assert_eq!(
            notification.data.get("event").map(String::as_str),
            Some("call_greeting")
        );

        let Some(update) = event(DomainEvent::ModeDetected(Mode::Interview)) else {
            return;
        };
        let Some(notification) = build_notification_for(&update, ToggleState::Off) else {
            return;
        };
        assert_eq!(notification.title, "Missed call — mode: Interview");
        assert_eq!(
            notification.data.get("direct").map(String::as_str),
            Some("off")
        );
        let Some(on_update) = build_notification_for(&update, ToggleState::On) else {
            return;
        };
        assert_eq!(on_update.title, "Incoming call — mode: Interview");
        assert_eq!(on_update.data.get("direct").map(String::as_str), Some("on"));
    }

    #[tokio::test]
    async fn dispatcher_reads_hot_reloaded_toggle_for_copy() {
        let bus = EventBus::new(8);
        let rx = bus.subscribe();
        let fake = Arc::new(FakeFcm::new());
        let toggle = Arc::new(ToggleStore::new(ToggleState::On));
        let dispatcher = NotificationDispatcher::with_toggle(fake.clone(), toggle.clone());
        let handle = tokio::spawn(dispatcher.run(rx));

        if let Some(greeting) = event(DomainEvent::CallStarted) {
            bus.publish(greeting);
        }
        let first = wait_for(&fake, 1, Duration::from_secs(1)).await;
        assert!(first.is_some());

        toggle.set(ToggleState::Off);
        if let Some(greeting) = event(DomainEvent::CallStarted) {
            bus.publish(greeting);
        }
        let second = wait_for(&fake, 2, Duration::from_secs(1)).await;
        assert!(second.is_some());

        let sent = fake.sent();
        assert_eq!(sent.len(), 2);
        if let [first, second] = sent.as_slice() {
            assert_eq!(first.title, "Incoming call");
            assert_eq!(first.data.get("direct").map(String::as_str), Some("on"));
            assert_eq!(second.title, "Missed call — AI answering");
            assert_eq!(second.data.get("direct").map(String::as_str), Some("off"));
        }
        handle.abort();
    }
}
