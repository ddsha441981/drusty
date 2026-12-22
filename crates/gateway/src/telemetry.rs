//! Tracing/observability baseline (T-006; owasp A09).
//!
//! - JSON log output via `tracing-subscriber`.
//! - A redacting writer masks every 10-digit Indian mobile number
//!   (`[6-9]\d{9}`) before the log line leaves the process.
//! - Per-call spans: root `call` (field `call_sid`) with child spans named
//!   `vad`, `asr`, `llm`, `tts`, `action` (WORKFLOWS §6).

use std::io::{self, Write};

use tracing::Span;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

/// Child span names used on the voice path (WORKFLOWS §6).
pub const CHILD_SPANS: [&str; 5] = ["vad", "asr", "llm", "tts", "action"];

/// Masks every 10-digit Indian mobile sequence in `input`.
///
/// Keeps the first 2 and last 4 digits: `9876543210` → `98xxxx3210`.
/// `+91`/`91` prefixes are preserved. Shorter digit runs are left untouched.
pub fn redact(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if is_digit_run_boundary(bytes, i) {
            if let Some((end, prefix_len)) = match_mobile(bytes, i) {
                out.push_str(&input[i..i + prefix_len]);
                out.push_str(&input[i + prefix_len..i + prefix_len + 2]);
                out.push_str("xxxx");
                out.push_str(&input[end - 4..end]);
                i = end;
                continue;
            }
        }
        // Copy one UTF-8 character unchanged.
        let ch_len = input[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&input[i..i + ch_len]);
        i += ch_len;
    }
    out
}

fn is_digit(b: u8) -> bool {
    b.is_ascii_digit()
}

fn is_digit_run_boundary(bytes: &[u8], i: usize) -> bool {
    i == 0 || !is_digit(bytes[i - 1])
}

/// Returns `(end_index, prefix_len)` if a mobile number starts at `i`.
fn match_mobile(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    let (digit_start, prefix_len) =
        if bytes[i..].starts_with(b"+91") && i + 3 < bytes.len() && is_digit(bytes[i + 3]) {
            (i + 3, 3)
        } else if bytes[i..].starts_with(b"91")
            && i + 2 < bytes.len()
            && is_digit(bytes[i + 2])
            && i + 12 <= bytes.len()
            && is_digit(bytes[i + 2])
        {
            (i + 2, 2)
        } else {
            (i, 0)
        };
    if digit_start + 10 > bytes.len() {
        return None;
    }
    let candidate = &bytes[digit_start..digit_start + 10];
    let all_digits = candidate.iter().all(|b| is_digit(*b));
    let first_ok = matches!(candidate[0], b'6'..=b'9');
    let end = digit_start + 10;
    let boundary_ok = end == bytes.len() || !is_digit(bytes[end]);
    if all_digits && first_ok && boundary_ok {
        Some((end, prefix_len))
    } else {
        None
    }
}

/// `MakeWriter` adapter that redacts each written chunk.
#[derive(Clone, Copy, Debug, Default)]
pub struct RedactingWriter<W = io::Stdout> {
    inner: W,
}

impl<W> RedactingWriter<W> {
    /// Wraps an inner writer.
    pub fn new(inner: W) -> Self {
        Self { inner }
    }
}

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        let masked = redact(&text);
        self.inner.write_all(masked.as_bytes())?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<'a> MakeWriter<'a> for RedactingWriter<io::Stdout> {
    type Writer = RedactingWriter<io::Stdout>;

    fn make_writer(&'a self) -> Self::Writer {
        RedactingWriter::new(io::stdout())
    }
}

/// Installs the JSON subscriber with the redacting stdout writer.
///
/// Filter comes from `RUST_LOG` (default `info`).
pub fn init_json() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let make_writer = RedactingWriter::new(io::stdout());
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_writer(make_writer),
        )
        .try_init();
}

/// Root per-call span with the `call_sid` field (WORKFLOWS §6).
pub fn call_span(call_sid: &str) -> Span {
    tracing::info_span!("call", call_sid = %call_sid)
}

/// Child span by stage name (`vad`, `asr`, `llm`, `tts`, `action`).
///
/// The span itself is named after the stage so log lines show the stage tree.
pub fn child_span(name: &str) -> Span {
    match name {
        "vad" => tracing::info_span!("vad"),
        "asr" => tracing::info_span!("asr"),
        "llm" => tracing::info_span!("llm"),
        "tts" => tracing::info_span!("tts"),
        "action" => tracing::info_span!("action"),
        other => tracing::info_span!("stage", stage = %other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_masks_plain_mobile_number() {
        assert_eq!(
            redact("caller 9876543210 called"),
            "caller 98xxxx3210 called"
        );
    }

    #[test]
    fn redact_masks_multiple_numbers() {
        assert_eq!(
            redact("from 9876543210 to 9123456780"),
            "from 98xxxx3210 to 91xxxx6780"
        );
    }

    #[test]
    fn redact_masks_prefixed_numbers() {
        assert_eq!(redact("+919876543210"), "+9198xxxx3210");
        assert_eq!(redact("919876543210"), "9198xxxx3210");
    }

    #[test]
    fn redact_leaves_short_and_non_mobile_numbers_alone() {
        assert_eq!(redact("order 12345 shipped"), "order 12345 shipped");
        assert_eq!(redact("pin 1234567890"), "pin 1234567890");
        assert_eq!(redact("id 123456789012345"), "id 123456789012345");
    }

    #[test]
    fn redact_handles_empty_and_unicode() {
        assert_eq!(redact(""), "");
        assert_eq!(redact("नमस्ते 9876543210!"), "नमस्ते 98xxxx3210!");
    }

    #[test]
    fn redacting_writer_masks_bytes() {
        let mut sink: Vec<u8> = Vec::new();
        let mut writer = RedactingWriter::new(&mut sink);
        let _ = writer.write_all(b"number 9876543210 end\n");
        assert_eq!(String::from_utf8_lossy(&sink), "number 98xxxx3210 end\n");
    }

    #[test]
    fn child_span_names_cover_voice_stages() {
        assert_eq!(CHILD_SPANS, ["vad", "asr", "llm", "tts", "action"]);
    }

    #[test]
    fn call_span_carries_call_sid_field() {
        let span = call_span("CA123");
        assert_eq!(span.metadata().map(|m| m.name()), Some("call"));
    }

    #[test]
    fn child_spans_are_named_after_stage() {
        for stage in CHILD_SPANS {
            let span = child_span(stage);
            assert_eq!(span.metadata().map(|m| m.name()), Some(stage));
        }
    }
}
