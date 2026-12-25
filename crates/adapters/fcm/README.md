# fcm

Firebase Cloud Messaging notification adapter (implements `ports::Notify`, T-047).

Architecture spec: `references/architecture-spec.md` §1–§3.

## Features

- default: empty skeleton.
- `mock`: `FakeFcm` — in-memory recording double with `set_failing` for chaos tests.
- `client`: HTTP v1 `Client` + `Config` (`FCM_PROJECT_ID`, `FCM_ACCESS_TOKEN`, `FCM_DEVICE_TOKEN` through env; `Debug` redacts tokens) + `render_message` payload builder. `Client::send` POSTs to `https://fcm.googleapis.com/v1/projects/{project}/messages:send` with bearer auth and a 5 s timeout; non-2xx maps to `ports::notify::Error::Rejected`.

## Payload / Android update semantics (for T-069)

- `notification.tag` and `android.notification.tag` are both set to `call_sid`, so a `ModeDetected` push replaces the greeting notification in place.
- `android.priority = "high"`; the app owns channel ids/actions (T-069).
- `data` is string-only: `event` (`call_greeting` | `mode_detected`), `update` (`false` | `true`), `call_sid`, `alias`, optional `label`, `masked`, and `mode` on updates. No raw phone numbers or credentials are ever placed in payloads or logs.

## Urgency alarm channel semantics (T-053)

- Policy alarm pushes carry `data.channel = "alarms"` (`ports::notify::ALARM_CHANNEL`) and `data.event = "urgency_alarm"`.
- When `data.channel == "alarms"`, `render_message` sets `android.notification.channel_id = "alarms"`, `android.notification.notification_priority = "PRIORITY_MAX"` and uses the distinct tag `{call_sid}-alarm` (both `notification.tag` and `android.notification.tag`) so the alarm does not replace the incoming-call notification. `notification.data.call_sid` remains the real call id.
- Android 8+ requires the app to create a notification channel with id `alarms` before FCM can render it (T-069, companion app); DND break-through uses that channel's high-importance configuration.
- Normal `call_greeting`/`mode_detected` pushes keep `android.notification.tag = call_sid` for in-place updates.
- Tests: `cargo test -p fcm --all-features` (`payload::tests::alarm_payload_uses_alarms_channel_max_priority_and_distinct_tag`).
