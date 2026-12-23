//! FCM HTTP v1 message rendering (T-047).
//!
//! `call_sid` is set as both `notification.tag` and the Android notification
//! tag so a `ModeDetected` push with `data.update = "true"` updates the same
//! notification in place (Android update semantics, T-069).

use ports::notify::Notification;
use serde_json::{json, Value};

/// Renders one `Notification` as an FCM HTTP v1 `messages:send` body.
pub fn render_message(device_token: &str, notification: &Notification) -> Value {
    json!({
        "message": {
            "token": device_token,
            "notification": {
                "title": notification.title,
                "body": notification.body,
                "tag": notification.call_sid,
            },
            "data": notification.data,
            "android": {
                "priority": "high",
                "notification": {
                    "tag": notification.call_sid,
                },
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
}
