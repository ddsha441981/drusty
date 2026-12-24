//! Exotel AgentStream WebSocket protocol codec (T-089, feature `client`).
//!
//! AgentStream is Exotel's bidirectional media stream: snake_case JSON text
//! frames carrying base64 16-bit little-endian PCM at 8 kHz, 20 ms per frame
//! (160 samples = 320 bytes), as observed on the trial sandbox (T-082).
//!
//! Provider → server events: `connected`, `start`, `media`, `mark`, `dtmf`,
//! `stop`. Server → provider messages rendered here: `media` (audio) and
//! `mark` (playback marker). Every value on the wire is a string; parsing is
//! tolerant of missing optional fields and never panics on malformed input.

use std::collections::BTreeMap;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde_json::Value;

/// Canonical AgentStream sample rate in Hz (mono 16-bit signed PCM).
pub const SAMPLE_RATE_HZ: u32 = 8_000;

/// Samples in one 20 ms frame at [`SAMPLE_RATE_HZ`].
pub const FRAME_SAMPLES: usize = 160;

/// Parsed provider → server AgentStream event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Protocol handshake frame sent on connect (ignored by the gateway).
    Connected,
    /// Stream start carrying identifiers, audio format and custom parameters.
    Start(StartFrame),
    /// Audio frame with decoded PCM16 samples.
    Media(MediaFrame),
    /// Playback marker acknowledged by Exotel.
    Mark(MarkFrame),
    /// Keypad digit pressed by the caller.
    Dtmf(DtmfFrame),
    /// Stream stop; the call media leg is ending.
    Stop {
        /// Stream identifier, when present.
        stream_sid: Option<String>,
    },
}

/// Fields of the `start` event used for session bootstrap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartFrame {
    /// Provider stream identifier.
    pub stream_sid: String,
    /// Exotel call identifier (`start.call_sid`).
    pub call_sid: String,
    /// Sample rate declared in `media_format.sample_rate` (must be 8000).
    pub sample_rate: u32,
    /// Query parameters from the `StreamUrl` echoed as `custom_parameters`.
    pub custom_parameters: BTreeMap<String, String>,
}

/// Decoded `media` event: mono PCM16 samples at 8 kHz.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFrame {
    /// Provider stream identifier.
    pub stream_sid: String,
    /// Decoded little-endian PCM16 samples (160 samples = 20 ms).
    pub samples: Vec<i16>,
}

/// Parsed `mark` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkFrame {
    /// Stream identifier, when present.
    pub stream_sid: Option<String>,
    /// Marker name.
    pub name: String,
}

/// Parsed `dtmf` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DtmfFrame {
    /// Stream identifier, when present.
    pub stream_sid: Option<String>,
    /// Keypad digit.
    pub digit: String,
}

/// AgentStream frame parse failure; malformed input never panics.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Frame text is not valid JSON or has wrong field types.
    #[error("agentstream frame is not valid json: {0}")]
    Json(String),
    /// A required field is absent or empty.
    #[error("agentstream frame missing required field: {0}")]
    MissingField(&'static str),
    /// Event name is not part of the AgentStream protocol.
    #[error("unknown agentstream event: {0}")]
    UnknownEvent(String),
    /// `media.payload` is empty, not valid base64, or has an odd byte length.
    #[error("invalid agentstream media payload")]
    InvalidPayload,
    /// `media_format.sample_rate` is not the supported 8 kHz.
    #[error("unsupported agentstream sample rate: {0} Hz")]
    UnsupportedSampleRate(u32),
}

/// Parses one AgentStream text frame. Unknown events are reported as
/// [`Error::UnknownEvent`] so the caller can warn and skip them.
pub fn parse_event(text: &str) -> Result<Event, Error> {
    let value: Value = serde_json::from_str(text).map_err(|err| Error::Json(err.to_string()))?;
    let Some(object) = value.as_object() else {
        return Err(Error::Json("frame is not an object".to_owned()));
    };
    let Some(event) = object.get("event").and_then(Value::as_str) else {
        return Err(Error::Json("event must be a string".to_owned()));
    };
    match event {
        "connected" => Ok(Event::Connected),
        "start" => parse_start(&value),
        "media" => parse_media(&value),
        "mark" => parse_mark(&value),
        "dtmf" => parse_dtmf(&value),
        "stop" => Ok(Event::Stop {
            stream_sid: optional_stream_sid(&value),
        }),
        other => Err(Error::UnknownEvent(other.to_owned())),
    }
}

fn nested<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    Some(current)
}

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn optional_stream_sid(value: &Value) -> Option<String> {
    non_empty_str(value.get("stream_sid"))
}

fn parse_start(value: &Value) -> Result<Event, Error> {
    let start = value
        .get("start")
        .filter(|inner| inner.is_object())
        .ok_or(Error::MissingField("start"))?;
    let stream_sid = non_empty_str(start.get("stream_sid"))
        .or_else(|| optional_stream_sid(value))
        .ok_or(Error::MissingField("start.stream_sid"))?;
    let call_sid =
        non_empty_str(start.get("call_sid")).ok_or(Error::MissingField("start.call_sid"))?;
    let rate_value = nested(start, &["media_format", "sample_rate"])
        .ok_or(Error::MissingField("start.media_format.sample_rate"))?;
    let sample_rate = parse_rate(rate_value)?;
    if sample_rate != SAMPLE_RATE_HZ {
        return Err(Error::UnsupportedSampleRate(sample_rate));
    }
    let custom_parameters = parse_custom_parameters(start.get("custom_parameters"))?;
    Ok(Event::Start(StartFrame {
        stream_sid,
        call_sid,
        sample_rate,
        custom_parameters,
    }))
}

fn parse_rate(value: &Value) -> Result<u32, Error> {
    if let Some(text) = value.as_str() {
        return text
            .trim()
            .parse::<u32>()
            .map_err(|_| Error::Json("sample_rate is not a number".to_owned()));
    }
    if let Some(number) = value.as_u64() {
        return u32::try_from(number).map_err(|_| Error::UnsupportedSampleRate(u32::MAX));
    }
    Err(Error::Json("sample_rate is not a number".to_owned()))
}

fn parse_custom_parameters(value: Option<&Value>) -> Result<BTreeMap<String, String>, Error> {
    let Some(value) = value else {
        return Ok(BTreeMap::new());
    };
    let Some(object) = value.as_object() else {
        return Err(Error::Json(
            "custom_parameters must be an object".to_owned(),
        ));
    };
    let mut params = BTreeMap::new();
    for (key, raw) in object {
        let text = raw
            .as_str()
            .ok_or_else(|| Error::Json("custom_parameters values must be strings".to_owned()))?;
        params.insert(key.clone(), text.to_owned());
    }
    Ok(params)
}

fn parse_media(value: &Value) -> Result<Event, Error> {
    let media = value
        .get("media")
        .filter(|inner| inner.is_object())
        .ok_or(Error::MissingField("media"))?;
    let payload = media
        .get("payload")
        .ok_or(Error::MissingField("media.payload"))?;
    let payload = payload.as_str().ok_or(Error::InvalidPayload)?;
    if payload.is_empty() {
        return Err(Error::InvalidPayload);
    }
    let stream_sid = optional_stream_sid(value)
        .or_else(|| non_empty_str(media.get("stream_sid")))
        .ok_or(Error::MissingField("stream_sid"))?;
    let bytes = STANDARD
        .decode(payload)
        .map_err(|_| Error::InvalidPayload)?;
    let samples = pcm16_le(&bytes)?;
    Ok(Event::Media(MediaFrame {
        stream_sid,
        samples,
    }))
}

fn pcm16_le(bytes: &[u8]) -> Result<Vec<i16>, Error> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(2) {
        return Err(Error::InvalidPayload);
    }
    let (pairs, _remainder) = bytes.as_chunks::<2>();
    let samples = pairs
        .iter()
        .map(|[low, high]| i16::from_le_bytes([*low, *high]))
        .collect();
    Ok(samples)
}

fn parse_mark(value: &Value) -> Result<Event, Error> {
    let name =
        non_empty_str(nested(value, &["mark", "name"])).ok_or(Error::MissingField("mark.name"))?;
    Ok(Event::Mark(MarkFrame {
        stream_sid: optional_stream_sid(value),
        name,
    }))
}

fn parse_dtmf(value: &Value) -> Result<Event, Error> {
    let digit = non_empty_str(nested(value, &["dtmf", "digit"]))
        .ok_or(Error::MissingField("dtmf.digit"))?;
    Ok(Event::Dtmf(DtmfFrame {
        stream_sid: optional_stream_sid(value),
        digit,
    }))
}

/// Encodes PCM16 samples as a server → provider `media` frame (little-endian
/// bytes, base64, `stream_sid` for the active stream).
pub fn encode_media(stream_sid: &str, samples: &[i16]) -> String {
    let mut bytes = Vec::with_capacity(samples.len().saturating_mul(2));
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    let payload = STANDARD.encode(bytes);
    serde_json::json!({
        "event": "media",
        "stream_sid": stream_sid,
        "media": { "payload": payload },
    })
    .to_string()
}

/// Encodes a server → provider `mark` frame for playback tracking.
pub fn encode_mark(stream_sid: &str, name: &str) -> String {
    serde_json::json!({
        "event": "mark",
        "stream_sid": stream_sid,
        "mark": { "name": name },
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE_CONNECTED: &str = r#"{"event":"connected","sequence_number":"0","stream_sid":"ad93c142b0e25e925cb18f4ede191"}"#;
    const FIXTURE_START: &str = r#"{"event":"start","sequence_number":"1","stream_sid":"ad93c142b0e25e925cb18f4ede191","start":{"stream_sid":"ad93c142b0e25e925cb18f4ede191","call_sid":"bb94d213f1969097ec81301342a01a","account_sid":"solo616","from":"+919800000000","to":"08040270204","media_format":{"encoding":"base64","sample_rate":"8000","bit_rate":"128kbps"},"custom_parameters":{"alias":"CALLER-8","masked":"91xxxxxx3210","session":"sess-1","tenant":"personal"}}}"#;
    const STREAM_SID: &str = "ad93c142b0e25e925cb18f4ede191";
    const CALL_SID: &str = "bb94d213f1969097ec81301342a01a";

    fn base64_pcm(samples: &[i16]) -> String {
        let mut bytes = Vec::new();
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        STANDARD.encode(bytes)
    }

    #[test]
    fn parses_connected_and_stop_fixtures() {
        assert_eq!(parse_event(FIXTURE_CONNECTED), Ok(Event::Connected));
        assert_eq!(
            parse_event(r#"{"event":"stop","stream_sid":"s1","stop":{"reason":"callended"}}"#),
            Ok(Event::Stop {
                stream_sid: Some("s1".to_owned())
            })
        );
        assert_eq!(
            parse_event(r#"{"event":"stop"}"#),
            Ok(Event::Stop { stream_sid: None })
        );
    }

    #[test]
    fn parses_start_fixture_with_query_params() {
        let parsed = parse_event(FIXTURE_START);
        assert_eq!(
            parsed,
            Ok(Event::Start(StartFrame {
                stream_sid: STREAM_SID.to_owned(),
                call_sid: CALL_SID.to_owned(),
                sample_rate: 8_000,
                custom_parameters: BTreeMap::from([
                    ("alias".to_owned(), "CALLER-8".to_owned()),
                    ("masked".to_owned(), "91xxxxxx3210".to_owned()),
                    ("session".to_owned(), "sess-1".to_owned()),
                    ("tenant".to_owned(), "personal".to_owned()),
                ]),
            }))
        );
    }

    #[test]
    fn start_without_custom_parameters_or_top_level_stream_sid_is_accepted() {
        let frame = r#"{"event":"start","start":{"stream_sid":"s1","call_sid":"c1","media_format":{"sample_rate":"8000"}}}"#;
        assert_eq!(
            parse_event(frame),
            Ok(Event::Start(StartFrame {
                stream_sid: "s1".to_owned(),
                call_sid: "c1".to_owned(),
                sample_rate: 8_000,
                custom_parameters: BTreeMap::new(),
            }))
        );
        let numeric_rate = r#"{"event":"start","start":{"stream_sid":"s1","call_sid":"c1","media_format":{"sample_rate":8000}}}"#;
        assert!(matches!(parse_event(numeric_rate), Ok(Event::Start(_))));
    }

    #[test]
    fn start_rejects_non_8k_sample_rate() {
        let frame = r#"{"event":"start","start":{"stream_sid":"s1","call_sid":"c1","media_format":{"sample_rate":"16000"}}}"#;
        assert_eq!(
            parse_event(frame),
            Err(Error::UnsupportedSampleRate(16_000))
        );
    }

    #[test]
    fn media_round_trips_160_samples_to_observed_frame_size() {
        let samples: Vec<i16> = (0..160)
            .map(|index| i16::try_from(index * 200 - 16000).unwrap_or(0))
            .collect();
        let encoded = encode_media(STREAM_SID, &samples);
        let value: Value = serde_json::from_str(&encoded).unwrap_or(Value::Null);
        assert_eq!(value["event"], "media");
        assert_eq!(value["stream_sid"], STREAM_SID);
        let payload = value["media"]["payload"].as_str().unwrap_or_default();
        // 320 bytes PCM16 → 428 base64 chars (T-082 observed payload_b64_len).
        assert_eq!(payload.len(), 428);
        let parsed = parse_event(&encoded);
        assert_eq!(
            parsed,
            Ok(Event::Media(MediaFrame {
                stream_sid: STREAM_SID.to_owned(),
                samples,
            }))
        );
    }

    #[test]
    fn parses_media_fixture_pcm16_le() {
        let payload = base64_pcm(&[0, 1, -1, i16::MAX, i16::MIN]);
        let frame = format!(
            r#"{{"event":"media","sequence_number":"2","stream_sid":"{STREAM_SID}","media":{{"chunk":"1","timestamp":"20","payload":"{payload}"}}}}"#
        );
        assert_eq!(
            parse_event(&frame),
            Ok(Event::Media(MediaFrame {
                stream_sid: STREAM_SID.to_owned(),
                samples: vec![0, 1, -1, i16::MAX, i16::MIN],
            }))
        );
    }

    #[test]
    fn parses_mark_and_dtmf() {
        assert_eq!(
            parse_event(r#"{"event":"mark","stream_sid":"s1","mark":{"name":"greeting-done"}}"#),
            Ok(Event::Mark(MarkFrame {
                stream_sid: Some("s1".to_owned()),
                name: "greeting-done".to_owned(),
            }))
        );
        assert_eq!(
            parse_event(r#"{"event":"dtmf","stream_sid":"s1","dtmf":{"digit":"5"}}"#),
            Ok(Event::Dtmf(DtmfFrame {
                stream_sid: Some("s1".to_owned()),
                digit: "5".to_owned(),
            }))
        );
    }

    #[test]
    fn malformed_frames_are_rejected_without_panic() {
        assert!(matches!(parse_event("not json"), Err(Error::Json(_))));
        assert!(matches!(parse_event(""), Err(Error::Json(_))));
        assert!(matches!(parse_event("null"), Err(Error::Json(_))));
        assert!(matches!(parse_event("[]"), Err(Error::Json(_))));
        assert!(matches!(parse_event(r#"{"event":1}"#), Err(Error::Json(_))));
        assert_eq!(
            parse_event(r#"{"event":"unknown","stream_sid":"s"}"#),
            Err(Error::UnknownEvent("unknown".to_owned()))
        );
        assert_eq!(
            parse_event(r#"{"event":"start"}"#),
            Err(Error::MissingField("start"))
        );
        assert_eq!(
            parse_event(r#"{"event":"start","start":{"stream_sid":"s1"}}"#),
            Err(Error::MissingField("start.call_sid"))
        );
        assert_eq!(
            parse_event(
                r#"{"event":"start","start":{"call_sid":"c1","media_format":{"sample_rate":"8000"}}}"#
            ),
            Err(Error::MissingField("start.stream_sid"))
        );
        assert_eq!(
            parse_event(r#"{"event":"start","start":{"stream_sid":"s1","call_sid":"c1"}}"#),
            Err(Error::MissingField("start.media_format.sample_rate"))
        );
        assert!(matches!(
            parse_event(
                r#"{"event":"start","start":{"stream_sid":"s1","call_sid":"c1","media_format":{"sample_rate":"abc"}}}"#
            ),
            Err(Error::Json(_))
        ));
        assert!(matches!(
            parse_event(
                r#"{"event":"start","start":{"stream_sid":"s1","call_sid":"c1","media_format":{"sample_rate":"8000"},"custom_parameters":{"tenant":7}}}"#
            ),
            Err(Error::Json(_))
        ));
        assert!(matches!(
            parse_event(
                r#"{"event":"start","start":{"stream_sid":"s1","call_sid":"c1","media_format":{"sample_rate":"8000"},"custom_parameters":[]}}"#
            ),
            Err(Error::Json(_))
        ));
        assert_eq!(
            parse_event(r#"{"event":"media","stream_sid":"s1"}"#),
            Err(Error::MissingField("media"))
        );
        assert_eq!(
            parse_event(r#"{"event":"media","stream_sid":"s1","media":{}}"#),
            Err(Error::MissingField("media.payload"))
        );
        assert_eq!(
            parse_event(r#"{"event":"media","stream_sid":"s1","media":{"payload":""}}"#),
            Err(Error::InvalidPayload)
        );
        assert_eq!(
            parse_event(r#"{"event":"media","stream_sid":"s1","media":{"payload":"!!!"}}"#),
            Err(Error::InvalidPayload)
        );
        let odd = STANDARD.encode([1_u8, 2, 3]);
        assert_eq!(
            parse_event(&format!(
                r#"{{"event":"media","stream_sid":"s1","media":{{"payload":"{odd}"}}}}"#
            )),
            Err(Error::InvalidPayload)
        );
        let even = STANDARD.encode([1_u8, 2]);
        assert_eq!(
            parse_event(&format!(
                r#"{{"event":"media","media":{{"payload":"{even}"}}}}"#
            )),
            Err(Error::MissingField("stream_sid"))
        );
        assert_eq!(
            parse_event(r#"{"event":"mark","stream_sid":"s1","mark":{}}"#),
            Err(Error::MissingField("mark.name"))
        );
        assert_eq!(
            parse_event(r#"{"event":"dtmf","stream_sid":"s1","dtmf":{}}"#),
            Err(Error::MissingField("dtmf.digit"))
        );
        for garbage in ["{", "}", "\u{0}", &"[".repeat(100)] {
            assert!(parse_event(garbage).is_err());
        }
    }

    #[test]
    fn encodes_mark_frame() {
        let value: Value =
            serde_json::from_str(&encode_mark("s1", "greeting-done")).unwrap_or(Value::Null);
        assert_eq!(value["event"], "mark");
        assert_eq!(value["stream_sid"], "s1");
        assert_eq!(value["mark"]["name"], "greeting-done");
    }
}
