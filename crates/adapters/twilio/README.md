# twilio

Twilio telephony adapter (implements ports::Telephony).

Enable the `client` feature (default-off) for the environment-backed config
(`TWILIO_ACCOUNT_SID`, `TWILIO_AUTH_TOKEN`), `X-Twilio-Signature` validation,
typed TwiML builders and the `ports::Telephony` implementation.

Architecture spec: `references/architecture-spec.md` §1–§3.

## TwiML builders

- `twiml::inbound_connect_stream` — `<Connect><Stream …>` for screened calls
  (T-010).
- `twiml::dial_client` — `<Dial><Client>{identity}</Client></Dial>`, the
  owner loop-guard answer: rings the companion app over data, never a PSTN
  `<Number>` (T-014/ADR-003).
- `twiml::Conference` + `conference_name` / `caller_conference` /
  `owner_conference` — takeover bridge named `call-{call_sid}`: caller joins
  waiting (`startConferenceOnEnter=false`), owner joins starting/ending it
  (`startConferenceOnEnter=true`, `endConferenceOnExit=true`) (T-014, wired
  in T-048).
- `twiml::failsafe` (`Failsafe`) — `<Dial timeout="20"><Client>owner-app</Client></Dial><Record transcribe="false" action="/telephony/voicemail"/>`
  for the failsafe `FallbackUrl`; `twiml::voicemail_ack` →
  `<Response><Hangup/></Response>` for the record action (T-015).

`Client::dial_app_twiml` renders the loop-guard answer; `dial_app_identity`,
`hangup` and `play_to_owner_leg` remain `Unsupported` until the REST-backed
takeover/whisper tickets (T-048/T-050).
