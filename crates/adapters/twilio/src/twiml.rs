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

/// `<Response>[<Say>…</Say>]<Connect><Stream …></Stream></Connect></Response>` document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectStream {
    /// Optional greeting spoken before the stream connects (ADR-009 consent line).
    pub greeting: Option<String>,
    /// The stream verb to connect on answer.
    pub stream: Stream,
}

impl ConnectStream {
    /// Renders the typed document to TwiML XML with escaped attribute values.
    pub fn to_twiml(&self) -> TwiML {
        let mut xml = String::from("<Response>");
        if let Some(greeting) = self.greeting.as_deref().filter(|text| !text.is_empty()) {
            xml.push_str("<Say language=\"hi-IN\">");
            push_escaped(&mut xml, greeting);
            xml.push_str("</Say>");
        }
        xml.push_str("<Connect><Stream url=\"");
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

/// Builds the inbound-call TwiML document from port parameters: consent
/// greeting (`<Say language="hi-IN">`) then the media stream connect.
pub fn inbound_connect_stream(params: &InboundParams) -> TwiML {
    ConnectStream {
        greeting: Some(params.greeting.clone()),
        stream: Stream {
            url: params.stream_url.clone(),
            parameters: params.stream_params.clone(),
        },
    }
    .to_twiml()
}

/// `<Dial><Client>` verb: rings the owner's companion-app VoIP identity over
/// data — never a PSTN `<Number>` dial (ADR-003 loop guard).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialClient {
    /// Companion-app client identity to ring.
    pub identity: String,
}

impl DialClient {
    /// Renders `<Response><Dial><Client>{identity}</Client></Dial></Response>`.
    pub fn to_twiml(&self) -> TwiML {
        let mut xml = String::from("<Response><Dial><Client>");
        push_escaped(&mut xml, &self.identity);
        xml.push_str("</Client></Dial></Response>");
        TwiML::new(xml)
    }
}

/// Builds the loop-guard TwiML that routes an inbound call straight to the
/// owner's app leg (no screening, no media stream).
pub fn dial_client(identity: &ports::telephony::AppIdentity) -> TwiML {
    DialClient {
        identity: identity.as_str().to_owned(),
    }
    .to_twiml()
}

/// `<Conference>` verb joining a call leg into a named bridge (takeover, T-048).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conference {
    /// Conference room name.
    pub name: String,
    /// Whether the conference starts when this leg enters.
    pub start_on_enter: bool,
    /// Whether the conference ends when this leg exits.
    pub end_on_exit: bool,
}

impl Conference {
    /// Renders `<Response><Dial><Conference …>{name}</Conference></Dial></Response>`.
    pub fn to_twiml(&self) -> TwiML {
        let mut xml = String::from("<Response><Dial><Conference startConferenceOnEnter=\"");
        xml.push_str(bool_attr(self.start_on_enter));
        xml.push_str("\" endConferenceOnExit=\"");
        xml.push_str(bool_attr(self.end_on_exit));
        xml.push_str("\">");
        push_escaped(&mut xml, &self.name);
        xml.push_str("</Conference></Dial></Response>");
        TwiML::new(xml)
    }
}

fn bool_attr(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

/// Conference bridge name for a call's takeover — derived from the call sid.
pub fn conference_name(call_sid: &ports::telephony::CallSid) -> String {
    format!("call-{}", call_sid.as_str())
}

/// TwiML joining the caller leg into the takeover bridge; waits for the owner.
pub fn caller_conference(call_sid: &ports::telephony::CallSid) -> TwiML {
    Conference {
        name: conference_name(call_sid),
        start_on_enter: false,
        end_on_exit: true,
    }
    .to_twiml()
}

/// TwiML joining the owner leg into the takeover bridge; starts and ends it.
pub fn owner_conference(call_sid: &ports::telephony::CallSid) -> TwiML {
    Conference {
        name: conference_name(call_sid),
        start_on_enter: true,
        end_on_exit: true,
    }
    .to_twiml()
}

/// Failsafe `FallbackUrl` document (T-015, T-052): ring the app VoIP leg,
/// then capture voicemail — never a PSTN dial of the owner (ADR-003).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failsafe {
    /// Companion-app client identity to ring first.
    pub identity: String,
    /// Seconds `<Dial>` waits before falling through to `<Record>`.
    pub timeout_secs: u32,
    /// Action URL posted when the voicemail recording ends.
    pub voicemail_action: String,
}

impl Failsafe {
    /// Renders `<Response><Dial timeout="…"><Client>…</Client></Dial><Record …/></Response>`.
    pub fn to_twiml(&self) -> TwiML {
        let mut xml = String::from("<Response><Dial timeout=\"");
        xml.push_str(&self.timeout_secs.to_string());
        xml.push_str("\"><Client>");
        push_escaped(&mut xml, &self.identity);
        xml.push_str("</Client></Dial><Record transcribe=\"false\" action=\"");
        push_escaped(&mut xml, &self.voicemail_action);
        xml.push_str("\"/></Response>");
        TwiML::new(xml)
    }
}

/// Builds the failsafe fallback TwiML for the given app identity.
pub fn failsafe(
    identity: &ports::telephony::AppIdentity,
    timeout_secs: u32,
    voicemail_action: &str,
) -> TwiML {
    Failsafe {
        identity: identity.as_str().to_owned(),
        timeout_secs,
        voicemail_action: voicemail_action.to_owned(),
    }
    .to_twiml()
}

/// Acknowledgement TwiML returned to the `<Record>` action webhook.
pub fn voicemail_ack() -> TwiML {
    TwiML::new("<Response><Hangup/></Response>")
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
            greeting: "Namaste, ye call ek AI assistant dwara record ki ja rahi hai. Main kaise madad kar sakta hoon?".to_owned(),
        }
    }

    #[test]
    fn renders_expected_inbound_twiml() {
        let twiml = inbound_connect_stream(&sample_params());
        assert_eq!(
            twiml.as_str(),
            "<Response><Say language=\"hi-IN\">Namaste, ye call ek AI assistant dwara record ki ja rahi hai. Main kaise madad kar sakta hoon?</Say><Connect><Stream url=\"wss://gateway.test/gateway/media/CA123\">\
             <Parameter name=\"session\" value=\"abc\"/>\
             <Parameter name=\"tenant\" value=\"personal\"/>\
             </Stream></Connect></Response>"
        );
    }

    #[test]
    fn escapes_all_attribute_values() {
        let doc = ConnectStream {
            greeting: None,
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
            greeting: None,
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
    fn dial_client_renders_client_verb_and_never_pstn_number() {
        let xml = dial_client(&ports::telephony::AppIdentity::new("owner-app")).into_string();
        assert_eq!(
            xml,
            "<Response><Dial><Client>owner-app</Client></Dial></Response>"
        );
        assert!(!xml.contains("<Number>"));
        assert!(!xml.contains("<Connect>"));
    }

    #[test]
    fn dial_client_escapes_identity() {
        let xml = DialClient {
            identity: "<Number>+910000</Number>".to_owned(),
        }
        .to_twiml()
        .into_string();
        assert_eq!(
            xml,
            "<Response><Dial><Client>&lt;Number&gt;+910000&lt;/Number&gt;</Client></Dial></Response>"
        );
    }

    #[test]
    fn caller_conference_waits_for_owner_in_named_bridge() {
        let xml = caller_conference(&CallSid::new("CA123")).into_string();
        assert_eq!(
            xml,
            "<Response><Dial><Conference startConferenceOnEnter=\"false\" endConferenceOnExit=\"true\">call-CA123</Conference></Dial></Response>"
        );
    }

    #[test]
    fn owner_conference_starts_and_ends_bridge() {
        let xml = owner_conference(&CallSid::new("CA123")).into_string();
        assert_eq!(
            xml,
            "<Response><Dial><Conference startConferenceOnEnter=\"true\" endConferenceOnExit=\"true\">call-CA123</Conference></Dial></Response>"
        );
    }

    #[test]
    fn failsafe_dials_app_then_records_voicemail() {
        let xml = failsafe(
            &ports::telephony::AppIdentity::new("owner-app"),
            20,
            "/telephony/voicemail",
        )
        .into_string();
        assert_eq!(
            xml,
            "<Response><Dial timeout=\"20\"><Client>owner-app</Client></Dial><Record transcribe=\"false\" action=\"/telephony/voicemail\"/></Response>"
        );
        assert!(!xml.contains("<Number>"));
    }

    #[test]
    fn failsafe_escapes_identity_and_action() {
        let xml = Failsafe {
            identity: "a<b>&\"c".to_owned(),
            timeout_secs: 5,
            voicemail_action: "/vm?a=1&b=\"2\"".to_owned(),
        }
        .to_twiml()
        .into_string();
        assert_eq!(
            xml,
            "<Response><Dial timeout=\"5\"><Client>a&lt;b&gt;&amp;&quot;c</Client></Dial><Record transcribe=\"false\" action=\"/vm?a=1&amp;b=&quot;2&quot;\"/></Response>"
        );
    }

    #[test]
    fn voicemail_ack_hangs_up() {
        assert_eq!(voicemail_ack().as_str(), "<Response><Hangup/></Response>");
    }

    #[test]
    fn no_parameters_renders_empty_stream() {
        let doc = ConnectStream {
            greeting: None,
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
    #[test]
    fn greeting_escape_stays_in_say_text() {
        let doc = ConnectStream {
            greeting: Some("AI <record> & \"quoted\"".to_owned()),
            stream: Stream {
                url: "wss://x".to_owned(),
                parameters: BTreeMap::new(),
            },
        };
        let xml = doc.to_twiml().into_string();
        assert_eq!(
            xml,
            "<Response><Say language=\"hi-IN\">AI &lt;record&gt; &amp; &quot;quoted&quot;</Say><Connect><Stream url=\"wss://x\"></Stream></Connect></Response>"
        );
        assert!(!xml.contains("<record>"));
    }

    #[test]
    fn empty_greeting_skips_say_verb() {
        let doc = ConnectStream {
            greeting: Some(String::new()),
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
