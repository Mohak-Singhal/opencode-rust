//! Drawing the prompt box and the autocomplete popup.

use super::{pad, s};
use crate::app::App;
use crate::theme::Theme;
use crate::ui::text::{Click, SLine, draw_lines, fill, put};
use crate::util::locale::{self, width as sw};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

impl App {
    pub(super) fn frame_index(&self) -> usize {
        (self.start.elapsed().as_millis() / 40) as usize
    }

    pub(in crate::app) fn render_prompt(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        _t: &Theme,
        lines: (Vec<SLine>, Option<(u16, u16)>),
        cursor: &mut Option<(u16, u16)>,
    ) {
        let (lines, c) = lines;
        self.prompt_rect = area;
        for (i, l) in lines.iter().enumerate() {
            if i as u16 >= area.height {
                break;
            }
            let row = Rect::new(area.x, area.y + i as u16, area.width, 1);
            if let Some(bg) = l.bg {
                fill(
                    buf,
                    Rect::new(area.x + 1, row.y, area.width.saturating_sub(1), 1),
                    bg,
                );
            }
            let mut ln = l.clone();
            ln.bg = None;
            // The footer's live work count opens the composer.
            let hits = draw_lines(buf, row, &[ln], 0, "");
            self.hits.extend(hits);
        }
        let rows: Vec<(usize, crate::ui::images::ImageRow)> = lines
            .iter()
            .take(area.height as usize)
            .enumerate()
            .filter_map(|(i, l)| l.image.clone().map(|r| (i, r)))
            .collect();
        if !rows.is_empty() {
            self.draw_strip_rows(buf, area, &rows, area);
        }
        // The footer's `◎ goal` item opens the goal dialog.
        if let Some(last) = lines.last()
            && lines.len() as u16 <= area.height
        {
            let mut x = area.x as usize;
            for sg in &last.segs {
                if sg.text.starts_with("◎ goal") {
                    let y = area.y + lines.len() as u16 - 1;
                    self.hits.push((
                        Rect::new(x as u16, y, sg.width() as u16, 1),
                        Click::Custom(super::super::goal::CLICK.into()),
                    ));
                    break;
                }
                x += sg.width();
            }
        }
        if self.dialogs.is_empty() && self.prompt_focusable() && !self.right_focus {
            *cursor = c.map(|(x, y)| (area.x + x, area.y + y));
        }
        // Autocomplete popup above the prompt.
        if let Some(ac) = self.autocomplete.clone() {
            self.draw_autocomplete(buf, area, &ac);
        }
    }

    fn prompt_focusable(&self) -> bool {
        self.active_permission().is_none()
            && self.active_form().is_none()
            && self.location_missing().is_none()
    }

    fn draw_autocomplete(
        &mut self,
        buf: &mut Buffer,
        anchor: Rect,
        ac: &super::super::Autocomplete,
    ) {
        let t = self.theme().clone();
        let count = ac.items.len();
        let h = 10.min(count.max(1)).min((anchor.y as usize).max(1)) as u16;
        let rect = Rect::new(anchor.x, anchor.y.saturating_sub(h), anchor.width, h);
        let bg = t.background.raised.high.tui();
        // The scrollbox paints the background; the split border's cells keep what is underneath.
        fill(
            buf,
            Rect::new(
                rect.x + 1,
                rect.y,
                rect.width.saturating_sub(2),
                rect.height,
            ),
            bg,
        );
        let inner_w = anchor.width.saturating_sub(2) as usize;
        let mut lines: Vec<SLine> = Vec::new();
        if count == 0 {
            let text = match ac.mode.as_str() {
                "command" => "No matching commands",
                "directory" => {
                    if ac.loading {
                        "Searching…"
                    } else if ac.error {
                        "Could not search directories. Keep typing to try again."
                    } else {
                        "No matching directories"
                    }
                }
                _ => {
                    if ac.loading {
                        "Searching…"
                    } else if ac.error {
                        "Could not search files. Keep typing to try again."
                    } else {
                        "No matching files, agents, or references"
                    }
                }
            };
            let c = if ac.error {
                t.text.feedback.error.base
            } else {
                t.text.muted
            };
            lines.push(SLine::new(vec![pad(1), s(text, c)]));
        }
        let start = ac.selected.saturating_sub(h as usize - 1);
        for (i, item) in ac.items.iter().enumerate().skip(start).take(h as usize) {
            let selected = i == ac.selected;
            let (fgc, bgc) = if selected {
                (
                    t.text.action.primary.focused,
                    Some(t.background.action.primary.focused),
                )
            } else {
                (t.text.base, None)
            };
            let label = item.label.clone();
            let lw = label.as_ref().map(|l| sw(l) + 2).unwrap_or(0);
            // `contentWidth`: the popup width - 4, less the label and its 2-cell spacer.
            let display = locale::truncate_middle_width(
                &item.display,
                (anchor.width as usize).saturating_sub(4 + lw).max(1),
            );
            let mut segs = vec![pad(1), s(display.clone(), fgc)];
            if let Some(d) = &item.description {
                // The description shrinks (`flexShrink 1`, `minWidth 0`, no wrap): it is clipped, without an ellipsis,
                // to what the row (between its 1-cell paddings) leaves after the name, the spacer and the label.
                let room = inner_w.saturating_sub(2 + sw(&display) + lw);
                let desc = crate::ui::text::clip(
                    &[s(
                        format!(" {}", locale::collapse_ws(d)),
                        if selected { fgc } else { t.text.muted },
                    )],
                    room,
                );
                segs.extend(desc);
            }
            if let Some(l) = label {
                let used: usize = segs.iter().map(|x| x.width()).sum();
                segs.push(pad(inner_w.saturating_sub(used + sw(&l) + 1)));
                segs.push(s(l, if selected { fgc } else { t.text.muted }));
            }
            let mut line = SLine::new(segs);
            if let Some(b) = bgc {
                line = line.with_bg(Some(b.tui()));
            }
            lines.push(line);
        }
        for y in rect.y..rect.bottom() {
            let border = Style::default()
                .fg(t.border.tui())
                .remove_modifier(ratatui::style::Modifier::all());
            put(buf, rect.x, y, "┃", border, 1);
            put(buf, rect.right().saturating_sub(1), y, "┃", border, 1);
        }
        draw_lines(
            buf,
            Rect::new(
                rect.x + 1,
                rect.y,
                rect.width.saturating_sub(2),
                rect.height,
            ),
            &lines,
            0,
            "",
        );
    }
}
