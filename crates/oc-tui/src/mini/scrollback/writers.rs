//! Entry appends, turn summary, image entries and static entry writers.

use super::grouping::{entry_look, same_entry_group, separator_rows};
use super::render::{render_entry, scrollback_image_size, static_body, text_rows, turn_summary};
use super::{Commit, ScrollbackStream, Sink};
use crate::mini::cell::{Buffer, Glyph};
use crate::mini::entry_body::{BodyOptions, entry_body, entry_can_stream, entry_done, entry_flags};
use crate::mini::markdown::blit;
use crate::mini::tool::EntryBody;
use crate::mini::types::*;

impl ScrollbackStream {
    /// `append(commit)`.
    pub fn append(&mut self, sink: &mut dyn Sink, commit: StreamCommit) {
        if self.destroyed {
            return;
        }
        let same = same_entry_group(self.tail.as_ref(), &commit);
        if !same || commit.image.is_some() {
            let done = self.finish_active(sink, false);
            self.mark_rendered(done);
        }
        if let Some(summary) = &commit.summary {
            self.write_spacer(sink, 1);
            let c = turn_summary(
                sink.width(),
                &summary.agent,
                &summary.model,
                &summary.duration,
                &self.theme,
                self.mono,
            );
            sink.commit(c);
            self.mark_rendered(Some(commit.clone()));
            self.tail = Some(commit);
            return;
        }
        if commit.image.is_some() && self.image_preview && !self.mono {
            self.write_image(sink, &commit);
            self.tail = Some(commit);
            return;
        }
        let body = entry_body(
            &commit,
            BodyOptions {
                shell_output: Some(self.shell_output),
                mono: self.mono,
            },
        );
        if body == EntryBody::None {
            if entry_done(&commit) {
                let done = self.finish_active(sink, false);
                self.mark_rendered(done);
            }
            self.tail = Some(commit);
            return;
        }
        if !matches!(body, EntryBody::Structured(_))
            && (entry_can_stream(&commit, &body)
                || (commit.kind == EntryKind::Tool
                    && commit.phase == Phase::Final
                    && matches!(body, EntryBody::Markdown(_))))
        {
            self.write_streaming(sink, &commit, &body);
            if entry_done(&commit) {
                let done = self.finish_active(sink, entry_flags(&commit).trailing_newline);
                self.mark_rendered(done);
            }
            self.tail = Some(commit);
            return;
        }
        if same {
            let done = self.finish_active(sink, false);
            self.mark_rendered(done);
        }
        let rows = separator_rows(self.rendered.as_ref(), &commit, &body);
        let spaced = if rows > 0 {
            rows
        } else if self.rendered.is_none() && self.wrote {
            1
        } else {
            0
        };
        self.write_spacer(sink, spaced);
        let body = static_body(&commit, body, spaced);
        let c = self.entry_writer(sink, &commit, &body);
        sink.commit(c);
        self.mark_rendered(Some(commit.clone()));
        self.tail = Some(commit);
    }

    /// `complete(trailingNewline)`.
    pub fn complete(&mut self, sink: &mut dyn Sink, trailing: bool) {
        let done = self.finish_active(sink, trailing);
        self.mark_rendered(done);
    }

    /// `writeTurnSummary`.
    pub fn write_turn_summary(
        &mut self,
        sink: &mut dyn Sink,
        agent: &str,
        model: &str,
        duration: &str,
    ) {
        let commit = StreamCommit {
            kind: EntryKind::System,
            text: format!("{agent} · {model} · {duration}"),
            phase: Phase::Final,
            source: Source::System,
            summary: Some(TurnSummary {
                agent: agent.into(),
                model: model.into(),
                duration: duration.into(),
            }),
            ..Default::default()
        };
        self.append(sink, commit);
    }

    /// `writeImage(commit)`: the caption (the entry's text, plus `No preview` when the image can't be decoded), then
    /// the image fitted at the left edge into the terminal width and the rows above the footer, never larger than
    /// its own pixels.
    fn write_image(&mut self, sink: &mut dyn Sink, commit: &StreamCommit) {
        let body = entry_body(
            commit,
            BodyOptions {
                shell_output: None,
                mono: self.mono,
            },
        );
        let EntryBody::Text(text) = &body else { return };
        let picture = commit
            .image
            .as_deref()
            .and_then(crate::graphics::decode::data_uri_bytes)
            .and_then(|b| crate::graphics::decode::decode(&b).ok())
            .map(std::sync::Arc::new);
        let width = sink.width().max(1);
        let (fg, attrs) = entry_look(commit, &self.theme.entry);
        let caption = text_rows(
            &format!(
                "{text}{}",
                if picture.is_some() {
                    ""
                } else {
                    "\nNo preview"
                }
            ),
            fg,
            attrs,
            width,
            0,
        );
        let mut images = vec![];
        if let Some(p) = &picture
            && let Some((caps, term, footer)) = sink.graphics()
        {
            let (w, h) = scrollback_image_size(
                &caps,
                term,
                footer,
                width,
                caption.height as usize,
                p.width,
                p.height,
            );
            if w > 0 && h > 0 {
                let pixels = |cells: u32, total: u32, px: Option<u32>| {
                    px.map(|px| {
                        ((cells as f64 * px as f64 / total.max(1) as f64).round() as u32).max(1)
                    })
                    .unwrap_or(0)
                };
                let res = caps.resolution.filter(|_| term.0 > 0 && term.1 > 0);
                images.push(crate::graphics::snapshot::SnapImage {
                    picture: p.clone(),
                    x: 0,
                    y: caption.height,
                    width: w as u16,
                    height: h as u16,
                    pixel_width: pixels(w, term.0 as u32, res.map(|r| r.0)),
                    pixel_height: pixels(h, term.1 as u32, res.map(|r| r.1)),
                });
            }
        }
        let rows = caption.height + images.first().map(|i| i.height).unwrap_or(0);
        let mut buf = Buffer::new(width as u16, rows);
        blit(&mut buf, &caption, 0, 0);
        for im in &images {
            for y in im.y..im.y + im.height {
                for x in im.x..(im.x + im.width).min(buf.width) {
                    let i = y as usize * buf.width as usize + x as usize;
                    buf.cells[i].glyph = Glyph::Text(" ".into());
                }
            }
        }
        let spaced = separator_rows(self.rendered.as_ref(), commit, &body);
        let spaced = if spaced > 0 {
            spaced
        } else if self.rendered.is_none() && self.wrote {
            1
        } else {
            0
        };
        self.write_spacer(sink, spaced);
        let flags = entry_flags(commit);
        sink.commit(Commit {
            buf,
            row_columns: width,
            start_on_new_line: flags.start_on_new_line,
            trailing_newline: flags.trailing_newline,
            images,
        });
        self.mark_rendered(Some(commit.clone()));
    }

    /// `entryWriter({commit, body, theme, opts})`: a static snapshot.
    fn entry_writer(&self, sink: &dyn Sink, commit: &StreamCommit, body: &EntryBody) -> Commit {
        let width = sink.width().max(1);
        let flags = entry_flags(commit);
        let tail = sink.tail_column();
        let first = if !flags.start_on_new_line && tail > 0 && tail < width {
            tail
        } else {
            0
        };
        let buf = render_entry(commit, body, &self.theme, width, first, self.mono, true);
        Commit {
            buf,
            row_columns: width,
            start_on_new_line: flags.start_on_new_line,
            trailing_newline: flags.trailing_newline,
            images: vec![],
        }
    }
}
