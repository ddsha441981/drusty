//! Incremental Server-Sent Events decoder for OpenAI-compatible streams (T-017).
//!
//! Pure buffer logic: bytes arrive in arbitrary network chunks, complete
//! `data:` payloads come out. Non-data lines (comments, `event:`, `id:`,
//! blank separators) are ignored per the SSE spec.

/// Decodes SSE text into `data:` payloads across arbitrary chunk boundaries.
#[derive(Debug, Default)]
pub struct Decoder {
    buffer: Vec<u8>,
}

impl Decoder {
    /// Creates an empty decoder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds a raw byte chunk and returns every complete `data:` payload.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buffer.extend_from_slice(chunk);
        let mut payloads = Vec::new();
        while let Some(newline) = self.buffer.iter().position(|&byte| byte == b'\n') {
            let mut line: Vec<u8> = self.buffer.drain(..=newline).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if let Some(payload) = parse_data_line(&line) {
                payloads.push(payload);
            }
        }
        payloads
    }
}

fn parse_data_line(line: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(line).ok()?;
    let rest = text.strip_prefix("data:")?;
    Some(rest.strip_prefix(' ').unwrap_or(rest).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_decoder_parses_data_lines_across_chunk_boundaries() {
        let mut decoder = Decoder::new();
        assert!(decoder.push(b"data: {\"a\":").is_empty());
        assert_eq!(
            decoder.push(b"1}\n\ndata: {\"b\":2}\n"),
            vec!["{\"a\":1}".to_owned(), "{\"b\":2}".to_owned()]
        );
    }

    #[test]
    fn sse_decoder_handles_crlf_and_no_space_prefix() {
        let mut decoder = Decoder::new();
        let payloads = decoder.push(b"data:{\"x\":1}\r\n\r\ndata: [DONE]\r\n");
        assert_eq!(payloads, vec!["{\"x\":1}".to_owned(), "[DONE]".to_owned()]);
    }

    #[test]
    fn sse_decoder_ignores_comments_and_non_data_fields() {
        let mut decoder = Decoder::new();
        let payloads = decoder.push(b": keep-alive\n\nevent: message\nid: 7\nretry: 1000\n\n");
        assert!(payloads.is_empty());
    }

    #[test]
    fn sse_decoder_keeps_partial_line_buffered() {
        let mut decoder = Decoder::new();
        assert!(decoder.push(b"data: no-newline-yet").is_empty());
        assert!(decoder.push(b"").is_empty());
        assert_eq!(
            decoder.push(b"\ndata: next\n"),
            vec!["no-newline-yet".to_owned(), "next".to_owned()]
        );
    }

    #[test]
    fn sse_decoder_handles_multiple_lines_in_one_chunk() {
        let mut decoder = Decoder::new();
        let payloads = decoder.push(b"data: a\ndata: b\ndata: c\n");
        assert_eq!(payloads, vec!["a", "b", "c"]);
    }
}
