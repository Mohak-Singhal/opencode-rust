//! `Converter::open_tag`: the markdown each opening tag starts.

use std::rc::Rc;

use super::text::{
    code_language, destination, inline_marker, is_inline_code, link_close, same_code, same_link,
    title,
};
use super::{
    CONTENT_BYTES, Code, Converter, Details, Frame, Item, Link, List, Marker, Shared, Table,
    is_block, is_heading, is_omitted, shared,
};
use crate::html::js;
use crate::html::parser::Attributes;

impl Converter {
    pub(super) fn open_tag(&mut self, name: &str, attributes: &Attributes) {
        self.depth += 1;
        if self.depth > 10_000 {
            self.stop_at_depth_limit();
        }
        if self.stopped {
            if is_omitted(name) {
                self.fallback_omitted_depth += 1;
            } else {
                self.pending_space = true;
            }
            return;
        }
        let Some(details) = self.push_open_frame(name, attributes) else {
            return;
        };

        if self.open_in_block_code(name, attributes) {
            return;
        }
        if name == "details" {
            self.open_details(attributes);
            return;
        }
        if name == "summary" {
            if let Some(details) = &details {
                details.borrow_mut().summary = true;
            }
            self.block();
            return;
        }
        if name == "pre" {
            self.suspend_link();
            let code = shared(Code {
                inline: false,
                text: String::new(),
                language: None,
            });
            self.top().code = Some(code.clone());
            self.active_code = Some(code);
            return;
        }
        if name == "code" {
            if is_inline_code(&self.active_code) {
                return;
            }
            let code = shared(Code {
                inline: true,
                text: String::new(),
                language: None,
            });
            self.top().code = Some(code.clone());
            self.active_code = Some(code);
            return;
        }
        if is_heading(name) {
            self.block();
            let level = (name.as_bytes()[1] - b'0') as usize;
            self.inline(&format!("{} ", "#".repeat(level)), false);
            return;
        }
        if is_block(name) {
            self.suspend_link();
            if name == "p" && self.last == Some(' ') {
                return;
            }
            self.block();
            return;
        }
        if name == "br" {
            self.pending_space = false;
            self.inline("  \n", false);
            self.needs_quote_prefix = self.quote_depth > 0;
            return;
        }
        if name == "hr" {
            self.block();
            self.inline("---", false);
            self.block();
            return;
        }
        if let Some(marker) = inline_marker(name) {
            self.open_inline_marker(marker);
            return;
        }
        if name == "a" {
            self.open_anchor(attributes);
            return;
        }
        if name == "img" {
            self.open_image(attributes);
            return;
        }
        if name == "blockquote" {
            self.suspend_link();
            self.block();
            self.quote_depth += 1;
            self.needs_quote_prefix = true;
            return;
        }
        if name == "ul" || name == "ol" {
            self.open_list(name, attributes);
            return;
        }
        if name == "li" {
            self.open_list_item(attributes);
            return;
        }
        self.open_table_tag(name, attributes);
    }

    /// Stops converting once nesting passes the depth limit.
    fn stop_at_depth_limit(&mut self) {
        if self.stack.last().is_some_and(|frame| frame.suppressed) {
            let visible_parent = self
                .stack
                .iter()
                .rposition(|frame| !frame.suppressed)
                .map(|index| index as i64)
                .unwrap_or(-1);
            self.fallback_suppressed_depth = visible_parent + 2;
        }
        self.active_code = None;
        self.stopped = true;
    }

    /// Pushes the frame for this tag. Returns the enclosing `<details>` state, or `None` when the tag is suppressed.
    fn push_open_frame(
        &mut self,
        name: &str,
        attributes: &Attributes,
    ) -> Option<Option<Shared<Details>>> {
        let suppressed =
            self.stack.last().is_some_and(|frame| frame.suppressed) || is_omitted(name);
        let mut frame = Frame {
            suppressed,
            ..Frame::default()
        };
        let hidden = attributes.has("hidden")
            || attributes
                .get("aria-hidden")
                .is_some_and(|value| js::to_lower_case(value) == "true")
            || name == "head";
        let details = self.active_details.clone();
        let closed_details = details.as_ref().is_some_and(|details| {
            let details = details.borrow();
            !details.open && !details.summary
        });
        if hidden || (closed_details && name != "summary") {
            frame.suppressed = true;
        }
        let suppressed = frame.suppressed;
        self.stack.push(frame);
        if suppressed { None } else { Some(details) }
    }

    /// Handles tags inside a fenced code block. Returns true when the tag was consumed.
    fn open_in_block_code(&mut self, name: &str, attributes: &Attributes) -> bool {
        if let Some(code) = self.active_code.clone()
            && !code.borrow().inline
        {
            if name == "br" {
                code.borrow_mut().text.push('\n');
            }
            if name == "code"
                && let Some(class) = attributes.get("class")
                && !class.is_empty()
            {
                code.borrow_mut().language = code_language(class);
            }
            return true;
        }
        false
    }

    fn open_details(&mut self, attributes: &Attributes) {
        let details = shared(Details {
            open: attributes.has("open"),
            summary: false,
            previous: self.active_details.clone(),
        });
        self.top().details = Some(details.clone());
        self.active_details = Some(details);
        self.block();
    }

    fn open_inline_marker(&mut self, marker: &str) {
        self.inline(marker, true);
        let marker = shared(Marker {
            index: self.output.len() as isize - 1,
            block: self.block_count,
            leading_space: false,
            previous: self.active_marker.clone(),
        });
        self.top().marker = Some(marker.clone());
        self.active_marker = Some(marker);
    }

    fn open_anchor(&mut self, attributes: &Attributes) {
        if self.active_link.is_some() && is_inline_code(&self.active_code) {
            self.close_link_around_inline_code();
        }
        if is_inline_code(&self.active_code) {
            self.open_link_around_inline_code(attributes);
            return;
        }
        if let Some(active) = self.active_link.clone() {
            if self.link_open {
                self.append(&link_close(&active), false);
            }
            let active = Some(active);
            if let Some(parent) = self.stack.iter().rposition(|candidate| {
                candidate.link.is_some() && same_link(&candidate.link, &active)
            }) {
                self.stack[parent].link = None;
            }
            self.active_link = None;
            self.link_open = false;
        }
        let link = anchor_link(attributes);
        self.top().link = Some(link.clone());
        self.active_link = Some(link);
        self.link_open = true;
        self.inline("[", true);
    }

    /// A new link starts while the open link wraps inline code: close the old link first.
    fn close_link_around_inline_code(&mut self) {
        let active_link = self.active_link.clone();
        let active_code = self.active_code.clone();
        let parent = self.stack.iter().rposition(|candidate| {
            candidate.link.is_some()
                && same_link(&candidate.link, &active_link)
                && same_code(&candidate.link_code, &active_code)
        });
        if let Some(parent) = parent {
            if let Some(code) = &active_code {
                self.finish_code(code);
            }
            if self.link_open
                && let Some(link) = &active_link
            {
                self.append(&link_close(link), false);
            }
            self.active_code = self.stack[parent].resumed_code.clone();
            self.stack[parent].link = None;
            self.stack[parent].link_code = None;
            self.active_link = None;
            self.link_open = false;
        }
    }

    fn open_link_around_inline_code(&mut self, attributes: &Attributes) {
        let code = self.active_code.clone().expect("inline code");
        self.top().resumed_code = Some(code.clone());
        if !code.borrow().text.is_empty() {
            self.finish_code(&code);
        }
        code.borrow_mut().text.clear();
        self.active_code = None;
        let link = anchor_link(attributes);
        self.top().link = Some(link.clone());
        self.active_link = Some(link);
        self.link_open = true;
        self.inline("[", true);
        let link_code = shared(Code {
            inline: true,
            text: String::new(),
            language: None,
        });
        self.top().link_code = Some(link_code.clone());
        self.active_code = Some(link_code);
    }

    fn open_image(&mut self, attributes: &Attributes) {
        let mut alt = String::new();
        for c in attributes.get("alt").unwrap_or("").chars() {
            if matches!(c, '\\' | ']') {
                alt.push('\\');
            }
            alt.push(c);
        }
        let close = format!(
            "]({}{})",
            destination(attributes.get("src").unwrap_or("")),
            title(attributes.get("title"))
        );
        let open = "![";
        let available =
            CONTENT_BYTES - self.output_bytes - js::byte_len(&format!("{open}{close}")) as i64;
        let value = format!("{open}{}{close}", js::slice_bytes(&alt, available.max(0)));
        self.inline(&value, true);
    }

    fn open_list(&mut self, name: &str, attributes: &Attributes) {
        self.suspend_link();
        let start = js::parse_int(attributes.get("start").unwrap_or("1"));
        let list = shared(List {
            ordered: name == "ol",
            next: if start.is_nan() { 1.0 } else { start },
            previous: self.active_list.clone(),
        });
        self.top().list = Some(list.clone());
        self.active_list = Some(list);
        self.block();
    }

    fn open_list_item(&mut self, attributes: &Attributes) {
        self.block();
        let value = js::parse_int(attributes.get("value").unwrap_or(""));
        let ordered = self
            .active_list
            .as_ref()
            .is_some_and(|list| list.borrow().ordered);
        if ordered
            && !value.is_nan()
            && let Some(list) = &self.active_list
        {
            list.borrow_mut().next = value;
        }
        let marker = if ordered {
            let list = self.active_list.clone().expect("ordered list");
            let mut list = list.borrow_mut();
            let current = list.next;
            list.next = current + 1.0;
            format!("{}.", js::number_to_string(current))
        } else {
            "-".to_string()
        };
        let parent_indent = self
            .active_item
            .as_ref()
            .map(|item| item.indent.clone())
            .unwrap_or_default();
        let parent_indent: String = parent_indent.chars().take(24).collect();
        let prefix = format!("{parent_indent}{marker} ");
        let item = Rc::new(Item {
            indent: " ".repeat(prefix.encode_utf16().count()),
            previous: self.active_item.clone(),
        });
        self.top().item = Some(item.clone());
        self.active_item = Some(item);
        self.pending_indent.clear();
        self.inline(&prefix, false);
    }

    /// Table and definition-list tags: `table`, `tr`, `th`/`td`, `caption`, `dt`, `dd`.
    fn open_table_tag(&mut self, name: &str, attributes: &Attributes) {
        if name == "table" {
            self.suspend_link();
            self.table_depth += 1;
            if self.table_depth == 1 {
                self.block();
                let table = shared(Table {
                    start: self.output.len(),
                    rows: Vec::new(),
                    row: None,
                    caption: None,
                    fallback: false,
                    previous: self.active_table.clone(),
                });
                self.top().table = Some(table.clone());
                self.active_table = Some(table);
            } else {
                self.pending_space = true;
            }
            return;
        }
        if name == "tr" {
            if self.table_depth != 1 {
                self.pending_space = true;
                return;
            }
            if let Some(table) = &self.active_table {
                table.borrow_mut().row = Some(Vec::new());
            }
            return;
        }
        if name == "th" || name == "td" {
            if self.table_depth != 1 {
                self.pending_space = true;
                return;
            }
            let span = attributes.get("colspan").is_some_and(|v| !v.is_empty())
                || attributes.get("rowspan").is_some_and(|v| !v.is_empty());
            if span && let Some(table) = &self.active_table {
                table.borrow_mut().fallback = true;
            }
            let start = self.output.len();
            self.top().cell = Some(start);
            self.active_cell = Some(start);
            return;
        }
        if name == "caption" {
            let start = self.output.len();
            self.top().caption = Some(start);
            return;
        }
        if name == "dt" {
            self.block();
            self.inline("**", false);
            return;
        }
        if name == "dd" {
            self.inline("\n: ", false);
        }
    }
}

fn anchor_link(attributes: &Attributes) -> Rc<Link> {
    Rc::new(Link {
        href: attributes.get("href").unwrap_or("").to_string(),
        title: attributes.get("title").map(str::to_string),
    })
}
