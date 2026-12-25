//! FCM HTTP v1 message rendering (T-047, T-053).
//!
//! `call_sid` is set as both `notification.tag` and the Android notification
//! tag so a `ModeDetected` push with `data.update = "true"` updates the same
//! notification in place (Android update semantics, T-069). Alarm pushes
//! (`data.channel = "alarms"`) use a distinct `{call_sid}-alarm` tag so they
//! do not replace the incoming-call notification, and set
//! `android.notification.channel_id = "alarms"` plus
//! `notification_priority = "PRIORITY_MAX"` (Android 8+ requires the app to
//! create that channel before FCM renders it; T-069).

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
    let android_notification = if alarm {
        json!({
            "tag": tag,
            "channel_id": ALARM_CHANNEL,
            "notification_priority": "PRIORITY_MAX",
        })
    } else {
        json!({ "tag": tag })
    };
    json!({
        "message": {
            "token": device_token,
            "notification": {
                "title": notification.title,
                "body": notification.body,
                "tag": tag.clone(),
            },
            "data": notification.data,
            "android": {
                "priority": "high",
                "notification": android_notification,
            },
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ports::notify::Notification;
    use ports::pii_vault::TenantId;
    use std::collections::BTreeMap;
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
    fn message_carries_update_tag_and_high_priority() {
        let value = render_message("device-tok", &sample());
        let message = &value["message"];
        assert_eq!(message["token"], "device-tok");
        assert_eq!(message["notification"]["tag"], "CA123");
        assert_eq!(message["android"]["priority"], "high");
        assert_eq!(message["android"]["notification"]["tag"], "CA123");
        assert_eq!(message["data"]["update"], "true");
        assert_eq!(message["data"]["mode"], "interview");
        assert_eq!(
            message["notification"]["title"],
            "Incoming call — mode: Interview"
        );
    }

    #[test]
    fn alarm_payload_uses_alarms_channel_max_priority_and_distinct_tag() {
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
        assert_eq!(message["notification"]["tag"], "CA123-alarm");
        assert_eq!(message["android"]["priority"], "high");
        assert_eq!(message["android"]["notification"]["tag"], "CA123-alarm");
        assert_eq!(
            message["android"]["notification"]["channel_id"],
            ALARM_CHANNEL
        );
        assert_eq!(
            message["android"]["notification"]["notification_priority"],
            "PRIORITY_MAX"
        );
        assert_eq!(message["data"]["channel"], ALARM_CHANNEL);
        assert_eq!(message["data"]["call_sid"], "CA123");
        assert_eq!(message["data"]["urgency"], "high");
        assert_eq!(message["notification"]["title"], "Urgency alarm — High");
        let rendered = value.to_string();
        write_line(&format!("alarm payload: {rendered}"));
    }

    fn write_line(line: &str) {
        let _ = writeln!(std::io::stderr().lock(), "{line}");
    }
}
