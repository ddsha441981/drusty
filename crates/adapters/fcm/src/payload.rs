//! FCM HTTP v1 message rendering (T-047, T-053, T-069).
//!
//! Messages are rendered **data-only** (`message.data` + `android.priority =
//! high`) so the Android companion app always receives them in
//! `FirebaseMessagingService.onMessageReceived` — including while backgrounded
//! — and can draw its own notification channels, action buttons and in-place
//! updates. A top-level `notification` block would make the Firebase SDK draw
//! the tray notification itself (no actions, no alarm channel control).
//!
//! `data.tag` is `call_sid` for greeting/mode updates (same tag replaces the
//! notification in place) and `{call_sid}-alarm` for urgency alarms (distinct
//! tag on the `alarms` channel). `data.channel = "alarms"` marks alarm pushes;
//! `data.title` / `data.body` carry the display copy.

use std::collections::BTreeMap;

use ports::notify::{Notification, ALARM_CHANNEL};
use serde_json::{json, Value};

/// Renders one `Notification` as an FCM HTTP v1 `messages:send` body.
pub fn render_message(device_token: &str, notification: &Notification) -> Value {
    let alarm = notification
        .data
        .get("channel")
        .is_some_and(|channel| channel == ALARM_CHANNEL);
    let tag = if alarm {
        format!("{}-alarm", notification.call_sid)
    } else {
        notification.call_sid.clone()
    };
    let mut data: BTreeMap<String, String> = notification.data.clone();
    data.insert("title".to_owned(), notification.title.clone());
    data.insert("body".to_owned(), notification.body.clone());
    data.insert("tag".to_owned(), tag);
    json!({
        "message": {
            "token": device_token,
            "data": data,
            "android": {
                "priority": "high",
            },
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ports::notify::Notification;
    use ports::pii_vault::TenantId;
    use std::io::Write;
    use uuid::Uuid;

    fn sample() -> Notification {
        let mut data = BTreeMap::new();
        data.insert("event".to_owned(), "mode_detected".to_owned());
        data.insert("update".to_owned(), "true".to_owned());
        data.insert("mode".to_owned(), "interview".to_owned());
        Notification {
            tenant_id: TenantId::new(Uuid::from_u128(1)),
            call_sid: "CA123".to_owned(),
            title: "Incoming call — mode: Interview".to_owned(),
            body: "Family · CALLER-4 · 97xxxx3435".to_owned(),
            data,
        }
    }

    #[test]
    fn message_is_data_only_with_title_body_and_call_sid_tag() {
        let value = render_message("device-tok", &sample());
        let message = &value["message"];
        assert_eq!(message["token"], "device-tok");
        assert!(message.get("notification").is_none());
        assert!(message["android"].get("notification").is_none());
        assert_eq!(message["android"]["priority"], "high");
        assert_eq!(message["data"]["title"], "Incoming call — mode: Interview");
        assert_eq!(message["data"]["body"], "Family · CALLER-4 · 97xxxx3435");
        assert_eq!(message["data"]["tag"], "CA123");
        assert_eq!(message["data"]["update"], "true");
        assert_eq!(message["data"]["mode"], "interview");
        assert_eq!(message["data"]["event"], "mode_detected");
        let rendered = value.to_string();
        write_line(&format!("greeting payload: {rendered}"));
    }

    #[test]
    fn alarm_data_uses_alarm_channel_and_distinct_tag() {
        let mut data = BTreeMap::new();
        data.insert("call_sid".to_owned(), "CA123".to_owned());
        data.insert("event".to_owned(), "urgency_alarm".to_owned());
        data.insert("urgency".to_owned(), "high".to_owned());
        data.insert("channel".to_owned(), ALARM_CHANNEL.to_owned());
        data.insert("update".to_owned(), "false".to_owned());
        let notification = Notification {
            tenant_id: TenantId::new(Uuid::from_u128(1)),
            call_sid: "CA123".to_owned(),
            title: "Urgency alarm — High".to_owned(),
            body: "Family · CALLER-4 · 97xxxx3435".to_owned(),
            data,
        };
        let value = render_message("device-tok", &notification);
        let message = &value["message"];
        assert!(message.get("notification").is_none());
        assert!(message["android"].get("notification").is_none());
        assert_eq!(message["android"]["priority"], "high");
        assert_eq!(message["data"]["tag"], "CA123-alarm");
        assert_eq!(message["data"]["channel"], ALARM_CHANNEL);
        assert_eq!(message["data"]["event"], "urgency_alarm");
        assert_eq!(message["data"]["call_sid"], "CA123");
        assert_eq!(message["data"]["urgency"], "high");
        assert_eq!(message["data"]["title"], "Urgency alarm — High");
        assert_eq!(message["data"]["body"], "Family · CALLER-4 · 97xxxx3435");
        let rendered = value.to_string();
        write_line(&format!("alarm payload: {rendered}"));
    }

    fn write_line(line: &str) {
        let _ = writeln!(std::io::stderr().lock(), "{line}");
    }
}
