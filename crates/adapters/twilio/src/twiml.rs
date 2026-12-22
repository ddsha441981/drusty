//! Typed TwiML builders for the Twilio adapter (T-010, OWASP A03).
//!
//! XML is rendered from typed structs with every attribute value escaped — no
//! raw string concatenation of untrusted values.

use std::collections::BTreeMap;

use ports::telephony::{InboundParams, TwiML};

/// `<Stream>` verb: bidirectional media websocket URL plus custom parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stream {
    /// WSS URL the provider's media stream connects to.
    pub url: String,
    /// Custom parameters delivered to the stream's `start` event.
    pub parameters: BTreeMap<String, String>,
}

/// `<Response><Connect><Stream …></Stream></Connect></Response>` document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectStream {
    /// The stream verb to connect on answer.
    pub stream: Stream,
}

impl ConnectStream {
    /// Renders the typed document to TwiML XML with escaped attribute values.
    pub fn to_twiml(&self) -> TwiML {
        let mut xml = String::from("<Response><Connect><Stream url=\"");
        push_escaped(&mut xml, &self.stream.url);
        xml.push_str("\">");
        for (name, value) in &self.stream.parameters {
            xml.push_str("<Parameter name=\"");
            push_escaped(&mut xml, name);
            xml.push_str("\" value=\"");
            push_escaped(&mut xml, value);
            xml.push_str("\"/>");
        }
        xml.push_str("</Stream></Connect></Response>");
        TwiML::new(xml)
    }
}

/// Builds the inbound-call TwiML document from port parameters.
pub fn inbound_connect_stream(params: &InboundParams) -> TwiML {
    ConnectStream {
        stream: Stream {
            url: params.stream_url.clone(),
            parameters: params.stream_params.clone(),
        },
    }
    .to_twiml()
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
    use super::*;
    use ports::telephony::CallSid;

    fn sample_params() -> InboundParams {
        InboundParams {
            call_sid: CallSid::new("CA123"),
            stream_url: "wss://gateway.test/gateway/media/CA123".to_owned(),
            stream_params: BTreeMap::from([
                ("session".to_owned(), "abc".to_owned()),
                ("tenant".to_owned(), "personal".to_owned()),
            ]),
        }
    }

    #[test]
    fn renders_expected_inbound_twiml() {
        let twiml = inbound_connect_stream(&sample_params());
        assert_eq!(
            twiml.as_str(),
            "<Response><Connect><Stream url=\"wss://gateway.test/gateway/media/CA123\">\
             <Parameter name=\"session\" value=\"abc\"/>\
             <Parameter name=\"tenant\" value=\"personal\"/>\
             </Stream></Connect></Response>"
        );
    }

    #[test]
    fn escapes_all_attribute_values() {
        let doc = ConnectStream {
            stream: Stream {
                url: "wss://x/a?b=1&c=2".to_owned(),
                parameters: BTreeMap::from([("tenant".to_owned(), "\"<&'>".to_owned())]),
            },
        };
        assert_eq!(
            doc.to_twiml().as_str(),
            "<Response><Connect><Stream url=\"wss://x/a?b=1&amp;c=2\">\
             <Parameter name=\"tenant\" value=\"&quot;&lt;&amp;&apos;&gt;\"/>\
             </Stream></Connect></Response>"
        );
    }

    #[test]
    fn injection_attempt_stays_escaped() {
        let doc = ConnectStream {
            stream: Stream {
                url: "wss://x".to_owned(),
                parameters: BTreeMap::from([(
                    "tenant".to_owned(),
                    "\"/><Dial><Number>+910000000000</Number></Dial>".to_owned(),
                )]),
            },
        };
        let xml = doc.to_twiml().into_string();
        assert!(!xml.contains("<Dial>"));
        assert!(xml.contains("&quot;/&gt;&lt;Dial&gt;"));
    }

    #[test]
    fn no_parameters_renders_empty_stream() {
        let doc = ConnectStream {
            stream: Stream {
                url: "wss://x".to_owned(),
                parameters: BTreeMap::new(),
            },
        };
        assert_eq!(
            doc.to_twiml().as_str(),
            "<Response><Connect><Stream url=\"wss://x\"></Stream></Connect></Response>"
        );
    }
}
