//! Line-by-line port of `packages/core/src/tool/html-markdown.ts`
//! (`convertHTMLToMarkdown`).

use std::cell::RefCell;
use std::rc::Rc;

use super::js;
use super::parser::{self, Attributes, Handler};

mod close;
mod open;
mod text;

use text::{escape_text, flush_text, link_close, prefix_lines};

pub const MAX_MARKDOWN_BYTES: i64 = 5 * 1024 * 1024;
const CONTENT_BYTES: i64 = MAX_MARKDOWN_BYTES - 64 * 1024;
const CHUNK_UNITS: usize = 64 * 1024;

type Shared<T> = Rc<RefCell<T>>;

fn shared<T>(value: T) -> Shared<T> {
    Rc::new(RefCell::new(value))
}

fn is_omitted(name: &str) -> bool {
    matches!(
        name,
        "script"
            | "style"
            | "noscript"
            | "iframe"
            | "object"
            | "embed"
            | "meta"
            | "link"
            | "template"
    )
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "address"
            | "article"
            | "aside"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "header"
            | "main"
            | "nav"
            | "p"
            | "section"
            | "summary"
    )
}

fn is_heading(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == 2 && bytes[0] == b'h' && (b'1'..=b'6').contains(&bytes[1])
}

#[derive(Debug)]
struct Link {
    href: String,
    title: Option<String>,
}

struct Marker {
    index: isize,
    block: u64,
    leading_space: bool,
    previous: Option<Shared<Marker>>,
}

struct Code {
    inline: bool,
    text: String,
    language: Option<String>,
}

struct List {
    ordered: bool,
    next: f64,
    previous: Option<Shared<List>>,
}

struct Item {
    indent: String,
    previous: Option<Rc<Item>>,
}

struct Table {
    start: usize,
    rows: Vec<Vec<String>>,
    row: Option<Vec<String>>,
    caption: Option<String>,
    fallback: bool,
    previous: Option<Shared<Table>>,
}

struct Details {
    open: bool,
    summary: bool,
    previous: Option<Shared<Details>>,
}

#[derive(Default)]
struct Frame {
    suppressed: bool,
    link: Option<Rc<Link>>,
    suspended_link: Option<Rc<Link>>,
    marker: Option<Shared<Marker>>,
    code: Option<Shared<Code>>,
    link_code: Option<Shared<Code>>,
    resumed_code: Option<Shared<Code>>,
    list: Option<Shared<List>>,
    item: Option<Rc<Item>>,
    table: Option<Shared<Table>>,
    cell: Option<usize>,
    caption: Option<usize>,
    details: Option<Shared<Details>>,
}

enum Chunk {
    Text(String),
    Raw(String),
}

impl Chunk {
    fn value(&self) -> &str {
        match self {
            Chunk::Text(value) | Chunk::Raw(value) => value,
        }
    }
}

struct Converter {
    output: Vec<Chunk>,
    stack: Vec<Frame>,
    pending_space: bool,
    pending_indent: String,
    last: Option<char>,
    quote_depth: i64,
    needs_quote_prefix: bool,
    block_count: u64,
    depth: i64,
    stopped: bool,
    output_bytes: i64,
    active_code: Option<Shared<Code>>,
    active_link: Option<Rc<Link>>,
    link_open: bool,
    active_marker: Option<Shared<Marker>>,
    active_list: Option<Shared<List>>,
    active_item: Option<Rc<Item>>,
    active_table: Option<Shared<Table>>,
    active_cell: Option<usize>,
    table_depth: i64,
    fallback_suppressed_depth: i64,
    fallback_omitted_depth: i64,
    active_details: Option<Shared<Details>>,
}

impl Converter {
    fn new() -> Self {
        Converter {
            output: Vec::new(),
            stack: Vec::new(),
            pending_space: false,
            pending_indent: String::new(),
            last: None,
            quote_depth: 0,
            needs_quote_prefix: false,
            block_count: 0,
            depth: 0,
            stopped: false,
            output_bytes: 0,
            active_code: None,
            active_link: None,
            link_open: false,
            active_marker: None,
            active_list: None,
            active_item: None,
            active_table: None,
            active_cell: None,
            table_depth: 0,
            fallback_suppressed_depth: 0,
            fallback_omitted_depth: 0,
            active_details: None,
        }
    }

    fn top(&mut self) -> &mut Frame {
        self.stack.last_mut().expect("frame pushed")
    }

    fn append(&mut self, value: &str, content: bool) {
        let limit = if content {
            CONTENT_BYTES
        } else {
            MAX_MARKDOWN_BYTES
        };
        if value.is_empty() || self.output_bytes >= limit {
            return;
        }
        let bytes = js::byte_len(value) as i64;
        let remaining = limit - self.output_bytes;
        let next = if bytes <= remaining {
            value
        } else {
            js::slice_bytes(value, remaining)
        };
        self.output_bytes += if bytes <= remaining {
            bytes
        } else {
            js::byte_len(next) as i64
        };
        if let Some(c) = next.chars().next_back() {
            self.last = Some(c);
        }
        self.output.push(Chunk::Text(next.to_string()));
    }

    fn append_raw(&mut self, value: &str) {
        let before = self.output.len();
        self.append(value, false);
        if self.output.len() > before
            && let Some(Chunk::Text(text)) = self.output.pop()
        {
            self.output.push(Chunk::Raw(text));
        }
    }

    fn take(&mut self, start: usize) -> String {
        if start >= self.output.len() {
            return String::new();
        }
        let value: String = self
            .output
            .drain(start..)
            .map(|chunk| chunk.value().to_string())
            .collect();
        self.output_bytes -= js::byte_len(&value) as i64;
        value
    }

    fn quote_prefix(&self) -> String {
        "> ".repeat(self.quote_depth.clamp(0, 8) as usize)
    }

    fn prefix_quote(&mut self) {
        if !self.needs_quote_prefix || self.quote_depth == 0 || self.active_cell.is_some() {
            return;
        }
        let prefix = self.quote_prefix();
        self.append(&prefix, false);
        self.needs_quote_prefix = false;
    }

    fn flush_space(&mut self) {
        if !self.pending_space {
            return;
        }
        if let Some(marker) = self.active_marker.clone() {
            let mut marker = marker.borrow_mut();
            if self.output.len() as isize == marker.index + 1
                && self.last != Some(' ')
                && self.last != Some('\n')
            {
                if marker.index >= 0
                    && let Some(Chunk::Text(value)) = self.output.get_mut(marker.index as usize)
                {
                    value.insert(0, ' ');
                }
                self.output_bytes += 1;
                marker.leading_space = true;
                self.pending_space = false;
                return;
            }
        }
        if let Some(last) = self.last
            && last != '\n'
            && last != ' '
        {
            self.append(" ", false);
        }
        self.pending_space = false;
    }

    fn inline(&mut self, value: &str, open: bool) {
        if open {
            self.flush_space();
        }
        self.prefix_quote();
        if !self.pending_indent.is_empty() {
            let indent = std::mem::take(&mut self.pending_indent);
            self.append(&indent, false);
        }
        if self.active_link.is_some() && !self.link_open {
            self.append("[", false);
            self.link_open = true;
        }
        self.append(value, false);
    }

    fn block(&mut self) {
        if self.link_open
            && let Some(link) = self.active_link.clone()
        {
            self.append(&link_close(&link), false);
            self.link_open = false;
        }
        self.pending_space = false;
        self.append("\n\n", false);
        self.block_count += 1;
        self.needs_quote_prefix = self.quote_depth > 0;
        self.pending_indent = self
            .active_item
            .as_ref()
            .map(|item| item.indent.clone())
            .unwrap_or_default();
    }

    /// `suspendLink(frame)` for the frame on top of the stack.
    fn suspend_link(&mut self) {
        let Some(link) = self.active_link.clone() else {
            return;
        };
        self.top().suspended_link = Some(link);
        self.block();
        self.active_link = None;
        self.link_open = false;
    }

    fn text(&mut self, value: &str) {
        if let Some(code) = &self.active_code {
            code.borrow_mut().text.push_str(value);
            return;
        }
        let is_space = |b: u8| matches!(b, b'\t' | b'\n' | 0x0c | b'\r' | b' ');
        let mut rest = value;
        while !rest.is_empty() {
            let bytes = rest.as_bytes();
            let space = is_space(bytes[0]);
            let mut end = 1;
            while end < bytes.len() && is_space(bytes[end]) == space {
                end += 1;
            }
            let part = &rest[..end];
            rest = &rest[end..];
            if space {
                self.pending_space = true;
                continue;
            }
            self.flush_space();
            self.prefix_quote();
            if !self.pending_indent.is_empty() {
                let indent = std::mem::take(&mut self.pending_indent);
                self.append(&indent, false);
            }
            if self.active_link.is_some() && !self.link_open {
                self.append("[", false);
                self.link_open = true;
            }
            let escaped = escape_text(part);
            self.append(&escaped, true);
        }
    }

    fn finish_code(&mut self, code: &Shared<Code>) {
        let (inline, text, language) = {
            let code = code.borrow();
            (code.inline, code.text.clone(), code.language.clone())
        };
        if inline && text.is_empty() {
            return;
        }
        let mut backticks = 0usize;
        let mut tildes = 0usize;
        let mut current_backticks = 0usize;
        let mut current_tildes = 0usize;
        for c in text.chars() {
            current_backticks = if c == '`' { current_backticks + 1 } else { 0 };
            current_tildes = if c == '~' { current_tildes + 1 } else { 0 };
            backticks = backticks.max(current_backticks);
            tildes = tildes.max(current_tildes);
        }
        if inline {
            let fence = "`".repeat((backticks + 1).max(1));
            self.flush_space();
            self.prefix_quote();
            let available = (CONTENT_BYTES - self.output_bytes - fence.len() as i64 * 2).max(0);
            let mut payload = js::slice_bytes(&text, available).to_string();
            while !payload.is_empty() {
                let edge = payload.starts_with([' ', '`']) || payload.ends_with([' ', '`']);
                let all_spaces = payload.chars().all(|c| c == ' ');
                let padding = if edge && !all_spaces { " " } else { "" };
                let bytes = js::byte_len(&payload) as i64;
                if bytes + padding.len() as i64 * 2 <= available {
                    self.append_raw(&format!("{fence}{padding}{payload}{padding}{fence}"));
                    return;
                }
                payload = js::slice_bytes(&payload, bytes - 1).to_string();
            }
            return;
        }
        if self.active_cell.is_some() {
            self.text(&text);
            return;
        }
        let marker = if backticks <= tildes { '`' } else { '~' };
        let length = 3.max(if marker == '`' { backticks } else { tildes } + 1);
        let fence: String = std::iter::repeat_n(marker, length).collect();
        self.block();
        let prefix = format!("{fence}{}\n", language.as_deref().unwrap_or(""));
        let quote = if self.quote_depth > 0 {
            self.quote_prefix()
        } else {
            String::new()
        };
        let mut payload = text;
        loop {
            let newline = if payload.ends_with('\n') { "" } else { "\n" };
            let candidate = format!("{prefix}{payload}{newline}{fence}");
            let value = if quote.is_empty() {
                candidate
            } else {
                prefix_lines(&candidate, &quote)
            };
            let value_bytes = js::byte_len(&value) as i64;
            if self.output_bytes + value_bytes <= CONTENT_BYTES {
                self.append_raw(&value);
                self.block();
                return;
            }
            if payload.is_empty() {
                return;
            }
            let excess = value_bytes - (CONTENT_BYTES - self.output_bytes).max(0);
            let keep = (js::byte_len(&payload) as i64 - excess).max(0);
            payload = js::slice_bytes(&payload, keep).to_string();
        }
    }

    fn on_text_event(&mut self, value: &str) {
        if self.stopped {
            if self.fallback_suppressed_depth == 0 && self.fallback_omitted_depth == 0 {
                self.text(value);
            }
            return;
        }
        if self.stack.last().is_some_and(|frame| frame.suppressed) {
            return;
        }
        self.text(value);
    }

    fn finish(self) -> String {
        let mut normalized: Vec<String> = Vec::new();
        let mut pending_text = String::new();
        for chunk in &self.output {
            match chunk {
                Chunk::Raw(raw) => {
                    flush_text(&mut pending_text, &mut normalized);
                    normalized.push(raw.clone());
                }
                Chunk::Text(text) => pending_text.push_str(text),
            }
        }
        flush_text(&mut pending_text, &mut normalized);
        let joined = normalized.concat();
        js::slice_bytes(js::trim(&joined), MAX_MARKDOWN_BYTES).to_string()
    }
}

impl Handler for Converter {
    fn on_open_tag(&mut self, name: &str, attributes: &Attributes) {
        self.open_tag(name, attributes);
    }
    fn on_text(&mut self, text: &str) {
        self.on_text_event(text);
    }
    fn on_close_tag(&mut self, name: &str) {
        self.close_tag(name);
    }
}

pub fn convert_html_to_markdown(html: &str) -> String {
    let converter = parser::parse(html, CHUNK_UNITS, Converter::new());
    converter.finish()
}
