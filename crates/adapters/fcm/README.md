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
