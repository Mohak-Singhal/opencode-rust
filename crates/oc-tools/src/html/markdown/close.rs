//! `Converter::close_tag`: the markdown each closing tag finishes.

use super::text::{escape_pipes, inline_marker, link_close, same_link, squash};
use super::{Chunk, Code, Converter, Frame, Shared, is_block, is_heading, is_omitted};

impl Converter {
    pub(super) fn close_tag(&mut self, name: &str) {
        self.depth -= 1;
        if self.stopped {
            if self.fallback_omitted_depth > 0 && is_omitted(name) {
                self.fallback_omitted_depth -= 1;
            }
            if self.fallback_suppressed_depth > 0 && self.depth < self.fallback_suppressed_depth {
                self.fallback_suppressed_depth = 0;
            }
            return;
        }
        let Some(frame) = self.stack.pop() else {
            return;
        };
        if frame.suppressed {
            return;
        }
        if let Some(link_code) = &frame.link_code {
            self.close_link_code(&frame, link_code);
            return;
        }
        if let Some(code) = &self.active_code
            && !code.borrow().inline
            && frame.code.is_none()
        {
            return;
        }
        if let Some(code) = &frame.code {
            self.active_code = None;
            self.finish_code(code);
            if let Some(link) = &frame.suspended_link {
                self.active_link = Some(link.clone());
            }
            return;
        }
        if name == "summary" {
            if let Some(details) = &self.active_details {
                details.borrow_mut().summary = false;
            }
            self.block();
            return;
        }
        if name == "details" {
            self.active_details = frame
                .details
                .as_ref()
                .and_then(|details| details.borrow().previous.clone());
            self.block();
            return;
        }
        if name == "dt" {
            self.inline("**", false);
            return;
        }
        if name == "dd" {
            self.block();
            return;
        }
        if let Some(marker) = inline_marker(name) {
            self.close_inline_marker(&frame, marker);
            return;
        }
        if name == "a" {
            self.close_anchor(&frame);
            return;
        }
        if is_heading(name) || is_block(name) {
            self.block();
            if let Some(link) = &frame.suspended_link {
                self.active_link = Some(link.clone());
            }
            return;
        }
        if name == "blockquote" {
            self.quote_depth -= 1;
            self.block();
            if let Some(link) = &frame.suspended_link {
                self.active_link = Some(link.clone());
            }
            return;
        }
        if name == "li" {
            self.active_item = frame.item.as_ref().and_then(|item| item.previous.clone());
            self.block();
            return;
        }
        if name == "ul" || name == "ol" {
            self.active_list = frame
                .list
                .as_ref()
                .and_then(|list| list.borrow().previous.clone());
            self.block();
            if let Some(link) = &frame.suspended_link {
                self.active_link = Some(link.clone());
            }
            return;
        }
        if (name == "th" || name == "td") && self.table_depth == 1 {
            self.close_table_cell(&frame);
            return;
        }
        if name == "tr" {
            self.close_table_row();
            return;
        }
        if name == "caption"
            && let Some(start) = frame.caption
            && self.active_table.is_some()
        {
            let caption = squash(&self.take(start));
            if let Some(table) = &self.active_table {
                table.borrow_mut().caption = Some(caption);
            }
            return;
        }
        if name == "table" {
            self.table_depth -= 1;
            if self.table_depth == 0 {
                self.close_outer_table(&frame);
                return;
            }
            self.pending_space = true;
        }
    }

    /// Closes a link that wraps inline code (`[`code`](href)`).
    fn close_link_code(&mut self, frame: &Frame, link_code: &Shared<Code>) {
        if !same_link(&self.active_link, &frame.link) || !self.link_open {
            if let Some(resumed) = &frame.resumed_code {
                let text = link_code.borrow().text.clone();
                resumed.borrow_mut().text.push_str(&text);
            }
            self.active_code = frame.resumed_code.clone();
            if same_link(&self.active_link, &frame.link) {
                self.active_link = None;
            }
            self.link_open = false;
            return;
        }
        self.active_code = None;
        self.finish_code(link_code);
        if self.link_open
            && let Some(link) = &frame.link
        {
            self.append(&link_close(link), false);
        }
        self.active_link = None;
        self.link_open = false;
        self.active_code = frame.resumed_code.clone();
    }

    fn close_inline_marker(&mut self, frame: &Frame, marker: &str) {
        let trailing_space = self.pending_space;
        self.pending_space = false;
        if let Some(frame_marker) = &frame.marker {
            self.active_marker = frame_marker.borrow().previous.clone();
            let (index, block, leading_space) = {
                let m = frame_marker.borrow();
                (m.index, m.block, m.leading_space)
            };
            if block != self.block_count || self.output.len() as isize == index + 1 {
                if index >= 0
                    && let Some(chunk) = self.output.get_mut(index as usize)
                {
                    *chunk = Chunk::Text(String::new());
                }
                self.pending_space = trailing_space || leading_space;
                return;
            }
        }
        self.inline(marker, false);
        self.pending_space = trailing_space
            || frame
                .marker
                .as_ref()
                .is_some_and(|marker| marker.borrow().leading_space);
    }

    fn close_anchor(&mut self, frame: &Frame) {
        if let Some(link) = &frame.link
            && (same_link(&self.active_link, &frame.link) || self.active_link.is_none())
        {
            self.active_link = Some(link.clone());
            if self.link_open || self.last.is_some_and(|last| last != '\n') {
                self.append(&link_close(link), false);
            }
            self.link_open = false;
            self.active_link = None;
        }
    }

    fn close_table_cell(&mut self, frame: &Frame) {
        self.active_cell = None;
        if let Some(start) = frame.cell {
            let value = escape_pipes(&squash(&self.take(start)));
            if let Some(table) = &self.active_table
                && let Some(row) = table.borrow_mut().row.as_mut()
            {
                row.push(value);
            }
        }
    }

    fn close_table_row(&mut self) {
        if self.table_depth != 1 {
            return;
        }
        if let Some(table) = &self.active_table {
            let mut table = table.borrow_mut();
            if let Some(row) = table.row.take() {
                table.rows.push(row);
            }
        }
        self.pending_space = true;
    }

    /// Emits the finished outermost table, as a pipe table or as plain rows when it is irregular.
    fn close_outer_table(&mut self, frame: &Frame) {
        let table = frame.table.clone();
        self.active_table = table
            .as_ref()
            .and_then(|table| table.borrow().previous.clone());
        if let Some(table) = table {
            let start = table.borrow().start;
            let loose = squash(&self.take(start));
            let (rows, caption, fallback) = {
                let table = table.borrow();
                (table.rows.clone(), table.caption.clone(), table.fallback)
            };
            let width = rows.first().map(Vec::len).unwrap_or(0);
            let rectangular = width > 0 && rows.iter().all(|row| row.len() == width);
            if !loose.is_empty() {
                self.append(&loose, false);
                self.block();
            }
            if let Some(caption) = caption.filter(|caption| !caption.is_empty()) {
                self.append(&caption, false);
                self.block();
            }
            if !fallback && rectangular {
                self.append_pipe_table(&rows, width);
            } else {
                for (index, row) in rows.iter().enumerate() {
                    if index > 0 {
                        self.block();
                    }
                    self.append(&row.join(" | "), false);
                }
            }
        }
        self.block();
        if let Some(link) = &frame.suspended_link {
            self.active_link = Some(link.clone());
        }
    }

    fn append_pipe_table(&mut self, rows: &[Vec<String>], width: usize) {
        let quote = if self.quote_depth > 0 {
            self.quote_prefix()
        } else {
            String::new()
        };
        let prefix = format!("{quote}{}", self.pending_indent);
        self.pending_indent.clear();
        let header = format!(
            "{prefix}| {} |\n{prefix}|{}",
            rows[0].join(" | "),
            " --- |".repeat(width)
        );
        self.append(&header, false);
        for row in &rows[1..] {
            let line = format!("\n{prefix}| {} |", row.join(" | "));
            self.append(&line, false);
        }
    }
}
