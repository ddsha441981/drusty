//! Typed ExoML builders for the Exotel adapter (T-082, OWASP A03).
//!
//! Exotel's Programmable Voice markup is ExoML: a `<Flow>` root wrapping one
//! action verb (`<StartStream>`, `<StartPlay>`, …). XML is rendered from typed
//! structs with every attribute value escaped — no raw concatenation of
//! untrusted values.

use std::collections::BTreeMap;

use ports::telephony::{InboundParams, TwiML};

/// XML declaration prefixed to ExoML action documents.
pub const XML_DECL: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>";

/// Media content type for 8 kHz μ-law frames (gateway media format, F-06).
pub const MULAW_8K: &str = "audio/x-mulaw;rate=8000";

/// Exotel AgentStream stream direction for `<StartStream>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamType {
    /// Exotel → server only (transcription, monitoring).
    Unidirectional,
    /// Two-way audio (Voicebot / conversational bot).
    Bidirectional,
}

impl StreamType {
    fn as_str(self) -> &'static str {
        match self {
            Self::Unidirectional => "unidirectional",
            Self::Bidirectional => "bidirectional",
        }
    }
}

/// `<Flow><StartStream url="…" streamType="…" contentType="…"></StartStream></Flow>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartStream {
    /// WebSocket URL the AgentStream session connects to.
    pub url: String,
    /// Stream direction (bidirectional for the voice pipeline).
    pub stream_type: StreamType,
    /// Media content type attribute (`audio/x-mulaw;rate=8000`).
    pub content_type: String,
}

impl StartStream {
    /// Renders the typed document to ExoML XML with escaped attribute values.
    pub fn to_exoml(&self) -> TwiML {
        let mut xml = String::from(XML_DECL);
        xml.push_str("<Flow><StartStream url=\"");
        push_escaped(&mut xml, &self.url);
        xml.push_str("\" streamType=\"");
        xml.push_str(self.stream_type.as_str());
        xml.push_str("\" contentType=\"");
        push_escaped(&mut xml, &self.content_type);
        xml.push_str("\"></StartStream></Flow>");
        TwiML::new(xml)
    }
}

/// `<Flow><StartPlay url="…"></StartPlay></Flow>` — plays a WAV/MP3 URL on one leg.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartPlay {
    /// HTTPS URL of the audio file to play.
    pub url: String,
}

impl StartPlay {
    /// Renders the typed document to ExoML XML with escaped attribute values.
    pub fn to_exoml(&self) -> TwiML {
        let mut xml = String::from(XML_DECL);
        xml.push_str("<Flow><StartPlay url=\"");
        push_escaped(&mut xml, &self.url);
        xml.push_str("\"></StartPlay></Flow>");
        TwiML::new(xml)
    }
}

/// Builds the inbound-answer ExoML: a bidirectional `<StartStream>` at
/// `stream_url`, with `stream_params` appended as query parameters (Exotel
/// surfaces them as `start.custom_parameters`).
///
/// ExoML flows wrap exactly one action verb, so the consent greeting cannot
/// share this document; it is a separate `<StartSay>` action when wired.
pub fn inbound_stream(params: &InboundParams) -> TwiML {
    StartStream {
        url: with_query(&params.stream_url, &params.stream_params),
        stream_type: StreamType::Bidirectional,
        content_type: MULAW_8K.to_owned(),
    }
    .to_exoml()
}

/// Appends `params` to `url` as a percent-encoded query string.
pub fn with_query(url: &str, params: &BTreeMap<String, String>) -> String {
    if params.is_empty() {
        return url.to_owned();
    }
    let mut out = url.to_owned();
    let mut sep = if out.contains('?') {
        if out.ends_with('?') || out.ends_with('&') {
            None
        } else {
            Some('&')
        }
    } else {
        Some('?')
    };
    for (key, value) in params {
        if let Some(ch) = sep {
            out.push(ch);
        }
        push_percent_encoded(&mut out, key);
        out.push('=');
        push_percent_encoded(&mut out, value);
        sep = Some('&');
    }
    out
}

fn push_percent_encoded(out: &mut String, raw: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(char::from(byte));
            }
            other => {
                out.push('%');
                out.push(char::from(HEX[usize::from(other >> 4)]));
                out.push(char::from(HEX[usize::from(other & 0x0f)]));
            }
        }
    }
}

fn push_escaped(out: &mut String, raw: &str) {
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use ports::telephony::CallSid;

    use super::*;

    fn params(url: &str, extras: &[(&str, &str)]) -> InboundParams {
        InboundParams {
            call_sid: CallSid::new("a1b2c3"),
            stream_url: url.to_owned(),
            stream_params: extras
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            greeting: "Namaste".to_owned(),
        }
    }

    #[test]
    fn start_stream_renders_bidirectional_flow() {
        let doc = StartStream {
            url: "wss://gateway.test/exotel/media".to_owned(),
            stream_type: StreamType::Bidirectional,
            content_type: MULAW_8K.to_owned(),
        }
        .to_exoml();
        assert_eq!(
            doc.as_str(),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Flow><StartStream url=\"wss://gateway.test/exotel/media\" streamType=\"bidirectional\" contentType=\"audio/x-mulaw;rate=8000\"></StartStream></Flow>"
        );
    }

    #[test]
    fn start_stream_escapes_attribute_values() {
        let doc = StartStream {
            url: "wss://x.test/a?q=1&b=<tag>\"'".to_owned(),
            stream_type: StreamType::Unidirectional,
            content_type: MULAW_8K.to_owned(),
        }
        .to_exoml();
        assert!(doc.as_str().contains("q=1&amp;b=&lt;tag&gt;&quot;&apos;"));
        assert!(!doc.as_str().contains("b=<tag>"));
    }

    #[test]
    fn start_play_renders_flow() {
        let doc = StartPlay {
            url: "https://cdn.test/briefing.wav".to_owned(),
        }
        .to_exoml();
        assert!(doc.as_str().ends_with(
            "<Flow><StartPlay url=\"https://cdn.test/briefing.wav\"></StartPlay></Flow>"
        ));
    }

    #[test]
    fn with_query_appends_and_encodes_parameters() {
        let map = BTreeMap::from([
            ("alias".to_owned(), "CALLER-1".to_owned()),
            ("tenant".to_owned(), "personal".to_owned()),
            ("token".to_owned(), "a b&c".to_owned()),
        ]);
        assert_eq!(
            with_query("wss://gw.test/exotel/media", &map),
            "wss://gw.test/exotel/media?alias=CALLER-1&tenant=personal&token=a%20b%26c"
        );
        assert_eq!(
            with_query("wss://gw.test/exotel/media?x=1", &map),
            "wss://gw.test/exotel/media?x=1&alias=CALLER-1&tenant=personal&token=a%20b%26c"
        );
        assert_eq!(
            with_query("wss://gw.test/m", &BTreeMap::new()),
            "wss://gw.test/m"
        );
        assert!(with_query("wss://gw.test/m?", &map).starts_with("wss://gw.test/m?alias="));
    }

    #[test]
    fn inbound_stream_appends_stream_params_to_url() {
        let doc = inbound_stream(&params(
            "wss://gw.test/exotel/media",
            &[("tenant", "personal"), ("alias", "CALLER-2")],
        ));
        assert!(doc
            .as_str()
            .contains("url=\"wss://gw.test/exotel/media?alias=CALLER-2&amp;tenant=personal\""));
        assert!(doc.as_str().contains("streamType=\"bidirectional\""));
        assert!(!doc.as_str().contains("Namaste"));
    }

    #[test]
    fn inbound_stream_without_params_keeps_bare_url() {
        let doc = inbound_stream(&params("wss://gw.test/exotel/media", &[]));
        assert!(doc.as_str().contains("url=\"wss://gw.test/exotel/media\""));
    }
}
