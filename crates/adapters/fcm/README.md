# fcm

Firebase Cloud Messaging notification adapter (implements `ports::Notify`, T-047).

Architecture spec: `references/architecture-spec.md` §1–§3.

## Features

- default: empty skeleton.
- `mock`: `FakeFcm` — in-memory recording double with `set_failing` for chaos tests.
- `client`: HTTP v1 `Client` + `Config` (`FCM_PROJECT_ID`, `FCM_ACCESS_TOKEN`, `FCM_DEVICE_TOKEN` through env; `Debug` redacts tokens) + `render_message` payload builder. `Client::send` POSTs to `https://fcm.googleapis.com/v1/projects/{project}/messages:send` with bearer auth and a 5 s timeout; non-2xx maps to `ports::notify::Error::Rejected`.

## Payload / Android update semantics (T-069)

- Messages are **data-only** (`message.data` + `android.priority = "high"`) so the Android companion app always receives them in `FirebaseMessagingService.onMessageReceived` — even while backgrounded — and owns channel ids, action buttons and in-place updates. A top-level `notification` block would make the Firebase SDK draw the tray notification itself without actions.
- `data.tag` is `call_sid`, so a `ModeDetected` push replaces the greeting notification in place.
- `data` is string-only: `title`, `body`, `tag`, `event` (`call_greeting` | `mode_detected` | `urgency_alarm` | digest events), `update` (`false` | `true`), `call_sid`, `alias`, optional `label`, `masked`, and `mode` on updates. No raw phone numbers or credentials are ever placed in payloads or logs.

## Urgency alarm channel semantics (T-053/T-069)

- Policy alarm pushes carry `data.channel = "alarms"` (`ports::notify::ALARM_CHANNEL`) and `data.event = "urgency_alarm"`.
- When `data.channel == "alarms"`, `render_message` uses the distinct tag `{call_sid}-alarm` so the alarm does not replace the incoming-call notification; `data.call_sid` remains the real call id. The companion app draws it on its `alarms` notification channel (high importance, DND bypass when the owner grants notification-policy access).
- Normal `call_greeting`/`mode_detected` pushes keep `data.tag = call_sid` for in-place updates on the `calls` channel.
- Tests: `cargo test -p fcm --all-features` (`payload::tests::message_is_data_only_with_title_body_and_call_sid_tag`, `payload::tests::alarm_data_uses_alarm_channel_and_distinct_tag`).
