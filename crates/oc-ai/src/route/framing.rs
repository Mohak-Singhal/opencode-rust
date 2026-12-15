//! Byte stream → protocol frames (`packages/ai/src/route/framing.ts`,
//! `protocols/bedrock-event-stream.ts`).

use crate::error::AIError;
use crate::json::encode;
use serde_json::Value;

/// Framing kinds.
#[derive(Debug, Clone, PartialEq)]
pub enum Framing {
    /// SSE, drops `[DONE]`.
    Sse,
    /// SSE retaining `[DONE]`.
    SseWithDone,
    /// SSE restricted to the given event names.
    SseEvents(Vec<String>),
    /// NDJSON lines.
    Lines,
    /// Whole body as one frame.
    Document,
    /// AWS event stream (Bedrock). The string is the route id used in diagnostics.
    AwsEventStream(String),
}

/// One decoded frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    /// Text frame (SSE data / NDJSON line / document).
    Text(String),
    /// Structured frame (AWS event stream: `{<eventType>: payload, rawBody}` or `{exception, rawBody}`).
    Json(Value),
}

impl Frame {
    /// Original wire representation used for error bodies.
    pub fn raw(&self) -> String {
        match self {
            Frame::Text(s) => s.clone(),
            Frame::Json(v) => v
                .get("rawBody")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| encode(v)),
        }
    }
}

/// Incremental framer.
pub enum Framer {
    Sse(SseParser),
    Lines(LineBuffer),
    Document(Vec<u8>),
    Aws(AwsEventStreamDecoder),
}

impl Framer {
    pub fn new(framing: &Framing) -> Self {
        match framing {
            Framing::Sse => Framer::Sse(SseParser::new(None, false)),
            Framing::SseWithDone => Framer::Sse(SseParser::new(None, true)),
            Framing::SseEvents(events) => Framer::Sse(SseParser::new(Some(events.clone()), false)),
            Framing::Lines => Framer::Lines(LineBuffer::default()),
            Framing::Document => Framer::Document(Vec::new()),
            Framing::AwsEventStream(route) => Framer::Aws(AwsEventStreamDecoder::new(route)),
        }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Frame>, AIError> {
        match self {
            Framer::Sse(p) => Ok(p.push(bytes).into_iter().map(Frame::Text).collect()),
            Framer::Lines(l) => Ok(l.push(bytes).into_iter().map(Frame::Text).collect()),
            Framer::Document(buf) => {
                buf.extend_from_slice(bytes);
                Ok(vec![])
            }
            Framer::Aws(d) => d.push(bytes),
        }
    }

    pub fn finish(&mut self) -> Result<Vec<Frame>, AIError> {
        match self {
            Framer::Sse(p) => Ok(p.finish().into_iter().map(Frame::Text).collect()),
            Framer::Lines(l) => Ok(l.finish().into_iter().map(Frame::Text).collect()),
            Framer::Document(buf) => {
                Ok(vec![Frame::Text(String::from_utf8_lossy(buf).into_owned())])
            }
            Framer::Aws(d) => d.finish(),
        }
    }
}

/// Decode a full body with the framing (tests / non-streaming use).
pub fn frame_all(framing: &Framing, body: &[u8]) -> Result<Vec<Frame>, AIError> {
    let mut framer = Framer::new(framing);
    let mut frames = framer.push(body)?;
    frames.extend(framer.finish()?);
    Ok(frames)
}

// ---------------------------------------------------------------------------------------------
// SSE (WHATWG event stream parsing)
// ---------------------------------------------------------------------------------------------

/// Incremental UTF-8 decoder that keeps split multibyte sequences across chunks.
#[derive(Default)]
struct Utf8Decoder {
    pending: Vec<u8>,
}

impl Utf8Decoder {
    fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut out = String::new();
        let mut consumed = 0;
        loop {
            match std::str::from_utf8(&self.pending[consumed..]) {
                Ok(text) => {
                    out.push_str(text);
                    consumed = self.pending.len();
                    break;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    out.push_str(
                        std::str::from_utf8(&self.pending[consumed..consumed + valid])
                            .expect("validated UTF-8 prefix"),
                    );
                    consumed += valid;
                    match error.error_len() {
                        Some(length) => {
                            out.push('\u{fffd}');
                            consumed += length;
                        }
                        // Keep an incomplete suffix even when an earlier byte in this chunk was invalid.
                        None => break,
                    }
                }
            }
        }
        self.pending.drain(..consumed);
        out
    }
    fn finish(&mut self) -> String {
        let out = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        out
    }
}

pub struct SseParser {
    decoder: Utf8Decoder,
    buffer: String,
    data: String,
    has_data: bool,
    event: String,
    events: Option<Vec<String>>,
    include_done: bool,
    started: bool,
    last_cr: bool,
}

impl SseParser {
    pub fn new(events: Option<Vec<String>>, include_done: bool) -> Self {
        Self {
            decoder: Utf8Decoder::default(),
            buffer: String::new(),
            data: String::new(),
            has_data: false,
            event: String::new(),
            events,
            include_done,
            started: false,
            last_cr: false,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let text = self.decoder.push(bytes);
        self.feed(&text)
    }

    pub fn finish(&mut self) -> Vec<String> {
        let rest = self.decoder.finish();
        let mut out = self.feed(&rest);
        // A trailing line without terminator is processed; an incomplete event is dropped (WHATWG).
        if !self.buffer.is_empty() {
            let line = std::mem::take(&mut self.buffer);
            self.line(&line, &mut out);
        }
        out
    }

    fn feed(&mut self, text: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut chars = text;
        if !self.started && !chars.is_empty() {
            self.started = true;
            if let Some(stripped) = chars.strip_prefix('\u{feff}') {
                chars = stripped;
            }
        }
        for ch in chars.chars() {
            if self.last_cr {
                self.last_cr = false;
                if ch == '\n' {
                    continue;
                }
            }
            match ch {
                '\r' => {
                    self.last_cr = true;
                    let line = std::mem::take(&mut self.buffer);
                    self.line(&line, &mut out);
                }
                '\n' => {
                    let line = std::mem::take(&mut self.buffer);
                    self.line(&line, &mut out);
                }
                c => self.buffer.push(c),
            }
        }
        out
    }

    fn line(&mut self, line: &str, out: &mut Vec<String>) {
        if line.is_empty() {
            self.dispatch(out);
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.find(':') {
            Some(idx) => {
                let value = &line[idx + 1..];
                (&line[..idx], value.strip_prefix(' ').unwrap_or(value))
            }
            None => (line, ""),
        };
        match field {
            "data" => {
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.has_data = true;
            }
            "event" => self.event = value.to_string(),
            _ => {}
        }
    }

    fn dispatch(&mut self, out: &mut Vec<String>) {
        let data = std::mem::take(&mut self.data);
        let has_data = std::mem::replace(&mut self.has_data, false);
        let event = std::mem::take(&mut self.event);
        if !has_data {
            return;
        }
        let event = if event.is_empty() {
            "message".to_string()
        } else {
            event
        };
        let allowed = self
            .events
            .as_ref()
            .map(|set| set.contains(&event))
            .unwrap_or(true);
        if allowed
            && !data.is_empty()
            && data != "null"
            && data != ": keepalive"
            && (data != "[DONE]"
                || self.include_done
                || (self.events.is_some() && event != "message"))
        {
            out.push(data);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Lines
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
pub struct LineBuffer {
    decoder: Utf8Decoder,
    buffer: String,
    /// Prefix of the unfinished line already checked for delimiters.
    scanned: usize,
    started: bool,
}

impl LineBuffer {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let text = self.decoder.push(bytes);
        let text = if !self.started && !text.is_empty() {
            self.started = true;
            text.strip_prefix('\u{feff}').unwrap_or(&text)
        } else {
            &text
        };
        self.buffer.push_str(text);
        let mut out = Vec::new();
        let mut start = 0;
        let mut search = self.scanned;
        while let Some(offset) = self.buffer[search..].find(['\n', '\r']) {
            let pos = search + offset;
            let line = &self.buffer[start..pos];
            if line_has_content(line) {
                out.push(line.to_string());
            }
            start = pos
                + if self.buffer[pos..].starts_with("\r\n") {
                    2
                } else {
                    1
                };
            search = start;
        }
        // Compact once per input chunk, rather than shifting every subsequent line each time.
        self.buffer.drain(..start);
        self.scanned = self.buffer.len();
        out
    }
    pub fn finish(&mut self) -> Vec<String> {
        let rest = self.decoder.finish();
        self.buffer.push_str(&rest);
        let line = std::mem::take(&mut self.buffer);
        self.scanned = 0;
        self.started = false;
        if line_has_content(&line) {
            vec![line]
        } else {
            vec![]
        }
    }
}

/// `line.trim().length > 0` in the JavaScript framing pipeline. NEL is content; BOM is whitespace.
fn line_has_content(line: &str) -> bool {
    line.chars().any(|ch| {
        !matches!(
            ch,
            '\u{0009}'..='\u{000d}'
                | '\u{0020}'
                | '\u{00a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    })
}

mod aws;

pub use aws::{AwsEventStreamDecoder, AwsMessage, decode_aws_message, encode_aws_message};

#[cfg(test)]
mod tests {
    use super::*;

    fn sse(framing: Framing, input: &str) -> Vec<String> {
        frame_all(&framing, input.as_bytes())
            .unwrap()
            .into_iter()
            .map(|f| match f {
                Frame::Text(s) => s,
                _ => unreachable!(),
            })
            .collect()
    }

    #[test]
    fn sse_basic() {
        let input = "data: {\"a\":1}\n\n: comment\n\ndata: [DONE]\n\ndata: null\n\nevent: ping\ndata: x\r\n\r\ndata: a\ndata: b\n\n";
        assert_eq!(sse(Framing::Sse, input), vec!["{\"a\":1}", "x", "a\nb"]);
        assert_eq!(
            sse(Framing::SseWithDone, input),
            vec!["{\"a\":1}", "[DONE]", "x", "a\nb"]
        );
        assert_eq!(
            sse(Framing::SseEvents(vec!["ping".into()]), input),
            vec!["x"]
        );
    }

    #[test]
    fn sse_split_chunks() {
        let mut parser = SseParser::new(None, false);
        let mut out = parser.push(b"da");
        out.extend(parser.push(b"ta: h\xc3"));
        out.extend(parser.push(b"\xa9llo\n"));
        out.extend(parser.push(b"\n"));
        assert_eq!(out, vec!["héllo"]);
    }

    #[test]
    fn lines_preserve_output_for_every_chunk_boundary() {
        let input = "alpha\r\n\n  \rβeta\n終わり\rtail";
        let expected = vec!["alpha", "βeta", "終わり", "tail"];
        // Each split includes byte boundaries inside UTF-8 and between CR and LF.
        for split in 0..=input.len() {
            let mut parser = LineBuffer::default();
            let mut out = parser.push(&input.as_bytes()[..split]);
            out.extend(parser.push(&input.as_bytes()[split..]));
            out.extend(parser.finish());
            assert_eq!(out, expected, "split {split}");
        }
        let mut parser = LineBuffer::default();
        let mut out = Vec::new();
        for byte in input.as_bytes() {
            out.extend(parser.push(std::slice::from_ref(byte)));
        }
        out.extend(parser.finish());
        assert_eq!(out, expected);
    }

    #[test]
    fn lines_keep_a_large_unfinished_line_and_split_unicode() {
        let prefix = "x".repeat(32 * 1024);
        let mut parser = LineBuffer::default();
        for chunk in prefix.as_bytes().chunks(7) {
            assert!(parser.push(chunk).is_empty());
        }
        assert!(parser.push(&[0xe2, 0x82]).is_empty());
        assert_eq!(parser.push(&[0xac, b'\n']), vec![format!("{prefix}€")]);
        assert!(parser.finish().is_empty());
        assert_eq!(parser.push(b"reused\n"), vec!["reused"]);
    }

    #[test]
    fn lines_match_text_decoder_bom_and_javascript_whitespace() {
        let input = "\u{feff}first\n\u{0085}\n\u{feff}\n\u{feff}later\n";
        let expected = vec!["first", "\u{0085}", "\u{feff}later"];
        for split in 0..=input.len() {
            let mut parser = LineBuffer::default();
            let mut out = parser.push(&input.as_bytes()[..split]);
            out.extend(parser.push(&input.as_bytes()[split..]));
            out.extend(parser.finish());
            assert_eq!(out, expected, "split {split}");
        }
    }

    #[test]
    fn utf8_decoder_keeps_partial_suffix_after_invalid_bytes() {
        let mut decoder = Utf8Decoder::default();
        assert_eq!(decoder.push(&[0xff, 0xe2, 0x82]), "\u{fffd}");
        assert_eq!(decoder.push(&[0xac]), "€");
        assert!(decoder.finish().is_empty());
        let mut parser = LineBuffer::default();
        assert!(parser.push(b"tail\xe2\x82").is_empty());
        assert_eq!(parser.finish(), vec!["tail\u{fffd}"]);
        assert!(parser.finish().is_empty());
    }

    #[test]
    fn aws_roundtrip() {
        let msg = encode_aws_message(
            &[
                (":event-type", "messageStop"),
                (":content-type", "application/json"),
                (":message-type", "event"),
            ],
            br#"{"p":"abc","stopReason":"end_turn"}"#,
        );
        let mut d = AwsEventStreamDecoder::new("bedrock-converse");
        let mut frames = d.push(&msg[..10]).unwrap();
        frames.extend(d.push(&msg[10..]).unwrap());
        frames.extend(d.finish().unwrap());
        assert_eq!(frames.len(), 1);
        let Frame::Json(v) = &frames[0] else { panic!() };
        assert_eq!(v["messageStop"]["stopReason"], "end_turn");
        assert!(v["messageStop"].get("p").is_none());
        let mut d = AwsEventStreamDecoder::new("bedrock-converse");
        d.push(&msg[..10]).unwrap();
        let err = d.finish().unwrap_err();
        assert!(err.message.contains("10 buffered bytes"));
    }
}
