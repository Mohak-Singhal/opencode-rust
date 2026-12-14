//! Server-sent event parsing.

/// One dispatched SSE event.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SseEvent {
    pub event: String,
    pub data: String,
    pub id: Option<String>,
    pub retry: Option<u64>,
}

/// Minimal WHATWG event-stream parser.
#[derive(Debug, Default)]
pub struct SseParser {
    buffer: String,
    pending: Vec<u8>,
    event: String,
    data: Vec<String>,
    id: Option<String>,
    retry: Option<u64>,
    has_fields: bool,
}

impl SseParser {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        self.pending.extend_from_slice(bytes);
        // Only decode complete UTF-8 prefixes.
        let valid = match std::str::from_utf8(&self.pending) {
            Ok(_) => self.pending.len(),
            Err(e) => e.valid_up_to(),
        };
        let text = String::from_utf8_lossy(&self.pending[..valid]).into_owned();
        self.pending.drain(..valid);
        self.buffer.push_str(&text);
        let mut events = Vec::new();
        while let Some(pos) = self.buffer.find(['\n', '\r']) {
            let mut line: String = self.buffer[..pos].to_string();
            let mut consumed = pos + 1;
            if self.buffer.as_bytes()[pos] == b'\r' {
                if pos + 1 == self.buffer.len() {
                    // Might be \r\n split across chunks; wait.
                    break;
                }
                if self.buffer.as_bytes()[pos + 1] == b'\n' {
                    consumed += 1;
                }
            }
            self.buffer.drain(..consumed);
            if line.is_empty() {
                if self.has_fields {
                    events.push(SseEvent {
                        event: std::mem::take(&mut self.event),
                        data: std::mem::take(&mut self.data).join("\n"),
                        id: self.id.clone(),
                        retry: self.retry.take(),
                    });
                    self.has_fields = false;
                }
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            let (field, value) = match line.find(':') {
                Some(i) => {
                    let value = line.split_off(i + 1);
                    line.pop();
                    (
                        line,
                        value.strip_prefix(' ').map(String::from).unwrap_or(value),
                    )
                }
                None => (line, String::new()),
            };
            match field.as_str() {
                "event" => {
                    self.event = value;
                    self.has_fields = true;
                }
                "data" => {
                    self.data.push(value);
                    self.has_fields = true;
                }
                "id" => {
                    if !value.contains('\0') {
                        self.id = Some(value);
                        self.has_fields = true;
                    }
                }
                "retry" => {
                    if let Ok(ms) = value.parse::<u64>() {
                        self.retry = Some(ms);
                    }
                }
                _ => {}
            }
        }
        events
    }
}
