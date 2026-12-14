//! The dialog host render: shared layout, hit regions, and cursor placement.

use super::bodies::{ExportOptions, PromptDialog, button_row};
use super::footer::{Footer, FooterItem, footer_band, footer_lines};
use super::lines::{header, image_lines, pad, select_lines, text_lines};
use super::{Body, DIALOG_INSET, Dialog};
use crate::keymap::Keybinds;
use crate::theme::resolve::Theme;
use crate::ui::text::{
    Click, SLine, SPINNER_FRAMES, SPINNER_GLYPH, Seg, Wrap, dim, draw_lines, fg, fg_bg, fill, seg,
    wrap,
};
use crate::util::locale;
use crate::util::locale::width as sw;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

/// Hit target of a rendered dialog.
#[derive(Clone, Debug, PartialEq)]
pub enum DialogHit {
    Option(usize),
    Action(String),
    Close,
    Ok,
    Confirm(bool),
    /// A `DialogButtons` button, by index.
    Button(usize),
    /// A session link in the dialog's text.
    SessionLink(String),
}

/// Render the dialog host (backdrop + panel). Returns panel rect, hits and cursor position.
/// `(panel, hits, toast anchor)` of [`render`].
pub type DialogRender = (Rect, Vec<(Rect, DialogHit)>, Option<(u16, u16)>);

/// Width, theme and options shared by the per-body line builders.
struct Layout<'r> {
    t: &'r Theme,
    kb: &'r Keybinds,
    /// Panel width.
    wu: usize,
    /// Content width inside the insets.
    inner: usize,
    narrow: bool,
    new_designs: bool,
}

impl Layout<'_> {
    fn header(&self, title: &str, right: &str) -> SLine {
        header(title, right, self.t, self.wu, self.new_designs)
    }
    /// The legacy single focused button, right-aligned (`paddingLeft/Right` around the label).
    fn button(&self, label: &str, padding: usize) -> SLine {
        let t = self.t;
        let text = format!("{}{label}{}", " ".repeat(padding), " ".repeat(padding));
        let bw = sw(&text);
        SLine::new(vec![
            pad(DIALOG_INSET + self.inner.saturating_sub(bw)),
            Seg::new(
                text,
                fg_bg(
                    t.text.action.primary.focused,
                    t.background.action.primary.focused,
                ),
            ),
        ])
        .on_click(Some(Click::Custom("ok".into())))
    }
    /// Muted word-wrapped paragraph, inset.
    fn paragraph(&self, v: &mut Vec<SLine>, text: String) {
        for l in wrap(&[seg(text, fg(self.t.text.muted))], self.inner, Wrap::Word) {
            v.push(ins(SLine::new(l)));
        }
    }
}

fn ins(l: SLine) -> SLine {
    l.prefixed(&[pad(DIALOG_INSET)])
}

pub fn render(
    buf: &mut Buffer,
    area: Rect,
    d: &mut Dialog,
    base: &Theme,
    kb: &Keybinds,
    new_designs: bool,
) -> DialogRender {
    let t = base.dialog();
    dim(buf, area, 150, base.background.base);
    if let Body::GoUpsell(g) = &d.body {
        let (panel, buttons) = super::super::go_upsell::render(buf, area, g, base);
        let hits = buttons
            .into_iter()
            .map(|(r, i)| {
                (
                    r,
                    DialogHit::Action(super::super::go_upsell::ACTIONS[i].to_string()),
                )
            })
            .collect();
        return (panel, hits, None);
    }
    let w = d.size.width().min(area.width.saturating_sub(2)).max(10);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let mut cursor = None;
    let wu = w as usize;
    let lay = Layout {
        t,
        kb,
        wu,
        inner: wu.saturating_sub(DIALOG_INSET * 2),
        narrow: area.width < 60,
        new_designs,
    };
    let lines: Vec<SLine> = match &mut d.body {
        Body::Select(sel) => select_lines(
            sel,
            wu,
            area.height as usize,
            area.width as usize,
            d.size,
            t,
            kb,
            new_designs,
            &mut cursor,
        ),
        Body::Alert { title, message } => alert_lines(&lay, title, message),
        Body::Help => help_lines(&lay),
        Body::Confirm {
            title,
            message,
            confirm,
        } => confirm_lines(&lay, title, message, *confirm),
        Body::Prompt(p) => prompt_lines(&lay, p, &mut cursor),
        Body::Export(e) => export_lines(&lay, e),
        Body::Text(td) => text_lines(td, wu, area, lay.narrow, t, new_designs),
        Body::Image(p) => image_lines(p, wu, area, t, new_designs),
        Body::Media(v) => super::lines::media_lines(v, wu, t, new_designs),
        Body::Choice(c) => {
            let (lines, at) = super::super::choice::lines(
                c,
                wu,
                area.height as usize,
                lay.narrow,
                t,
                new_designs,
            );
            cursor = at;
            lines
        }
        Body::GoUpsell(_) => Vec::new(),
    };
    let h = (lines.len() as u16 + 1).min(area.height);
    let y = if d.centered {
        area.y + area.height.saturating_sub(h) / 2
    } else {
        area.y + ((area.height as f64) / 4.0).round() as u16
    };
    // A dialog taller than the room below its top (a quarter down) runs off the bottom, as upstream's
    // `paddingTop: height / 4` box does, rather than moving up.
    let y = y.min(area.bottom().saturating_sub(1));
    let h = h.min(area.bottom().saturating_sub(y));
    let panel = Rect::new(x, y, w, h);
    fill(buf, panel, t.background.base.tui());
    let inner_rect = Rect::new(x, y + 1, w, h.saturating_sub(1));
    let hits = draw_with_hits(buf, inner_rect, &lines);
    let cursor = cursor.map(|(cx, cy)| (x + cx, inner_rect.y + cy));
    (panel, hits, cursor)
}

/// Draws the dialog lines and maps their click targets to dialog hits.
fn draw_with_hits(buf: &mut Buffer, inner_rect: Rect, lines: &[SLine]) -> Vec<(Rect, DialogHit)> {
    let mut hits = Vec::new();
    for (rect, click) in draw_lines(buf, inner_rect, lines, 0, SPINNER_FRAMES[0]) {
        if matches!(&click, Click::Custom(c) if c == "buttons")
            && let Some(line) = lines.get((rect.y - inner_rect.y) as usize)
        {
            // The first segment is the alignment padding; each later one is a button.
            let mut bx = rect.x + line.segs.first().map(|s| s.width()).unwrap_or(0) as u16;
            for (i, s) in line.segs.iter().skip(1).enumerate() {
                let bw = s.width() as u16;
                hits.push((
                    Rect::new(bx, rect.y, bw.min(rect.right().saturating_sub(bx)), 1),
                    DialogHit::Button(i),
                ));
                bx += bw;
            }
            continue;
        }
        let hit = match click {
            Click::Custom(c) if c == "ok" => DialogHit::Ok,
            Click::Custom(c) if c == "esc" => DialogHit::Close,
            Click::Custom(c) if c.starts_with("opt:") => {
                DialogHit::Option(c[4..].parse().unwrap_or(0))
            }
            Click::Custom(c) if c.starts_with("act:") => DialogHit::Action(c[4..].to_string()),
            Click::SessionLink(id) => DialogHit::SessionLink(id),
            _ => continue,
        };
        hits.push((rect, hit));
    }
    hits
}

fn alert_lines(lay: &Layout, title: &str, message: &str) -> Vec<SLine> {
    let mut v = vec![lay.header(title, "esc")];
    v.push(SLine::blank());
    lay.paragraph(&mut v, message.to_string());
    v.push(SLine::blank());
    v.push(lay.button("ok", 3));
    v.push(SLine::blank());
    v
}

fn help_lines(lay: &Layout) -> Vec<SLine> {
    let mut v = vec![lay.header("Help", "esc/enter")];
    v.push(SLine::blank());
    let text = format!(
        "Press {} to see all available actions and commands in any context.",
        lay.kb.shortcut("command.palette.show")
    );
    lay.paragraph(&mut v, text);
    v.push(SLine::blank());
    v.push(lay.button("ok", 3));
    v.push(SLine::blank());
    v
}

fn confirm_lines(lay: &Layout, title: &str, message: &str, confirm: bool) -> Vec<SLine> {
    let mut v = vec![lay.header(title, "esc")];
    v.push(SLine::blank());
    lay.paragraph(&mut v, message.to_string());
    v.push(SLine::blank());
    v.push(button_row(
        &["Cancel".to_string(), "Confirm".to_string()],
        usize::from(confirm),
        DIALOG_INSET,
        lay.inner,
        lay.t,
    ));
    v.push(SLine::blank());
    v
}

/// Prompt body; sets `cursor` to the input caret (panel-relative) unless busy.
fn prompt_lines(lay: &Layout, p: &PromptDialog, cursor: &mut Option<(u16, u16)>) -> Vec<SLine> {
    let (t, inner) = (lay.t, lay.inner);
    let mut v = vec![lay.header(&p.title, "esc")];
    if !lay.new_designs || p.description.is_empty() {
        v.push(SLine::blank());
    }
    for (text, c) in &p.description {
        for l in wrap(&[seg(text.clone(), fg(*c))], inner, Wrap::Word) {
            v.push(ins(SLine::new(l)));
        }
    }
    if !p.description.is_empty() {
        v.push(SLine::blank());
    }
    let iw = inner;
    let line = if p.value.is_empty() {
        vec![
            pad(DIALOG_INSET),
            seg(locale::take_width(&p.placeholder, iw), fg(t.text.muted)),
        ]
    } else {
        let start = sw(&p.value[..p.cursor]).saturating_sub(iw.saturating_sub(1));
        let shown: String =
            locale::take_width(&p.value.chars().skip(start).collect::<String>(), iw);
        vec![
            pad(DIALOG_INSET),
            seg(
                shown,
                fg(if p.busy.is_some() {
                    t.text.formfield.disabled
                } else {
                    t.text.formfield.base
                }),
            ),
        ]
    };
    let row = v.len();
    v.push(SLine::new(line));
    if p.busy.is_none() {
        *cursor = Some((
            (DIALOG_INSET + sw(&p.value[..p.cursor]).min(iw.saturating_sub(1))) as u16,
            row as u16,
        ));
    }
    if let Some(b) = &p.busy {
        v.push(SLine::blank());
        v.push(ins(SLine::new(vec![seg(
            format!("{SPINNER_GLYPH} {b}"),
            fg(t.text.muted),
        )])));
    }
    v.push(SLine::blank());
    match &p.busy {
        Some(_) => v.push(ins(SLine::new(vec![seg("processing…", fg(t.text.muted))]))),
        None => prompt_footer(lay, p, &mut v),
    }
    v.push(SLine::blank());
    v
}

fn prompt_footer(lay: &Layout, p: &PromptDialog, v: &mut Vec<SLine>) {
    let (t, kb, inner, narrow, new_designs) =
        (lay.t, lay.kb, lay.inner, lay.narrow, lay.new_designs);
    let mut f = Footer::default();
    let submit = kb.shortcut("dialog.prompt.submit");
    if !submit.is_empty() {
        f.secondary.push(FooterItem::new("submit", submit));
    }
    for (title, id) in &p.actions {
        let key = kb.shortcut(id);
        if !key.is_empty() {
            f.secondary.push(FooterItem::new(title.clone(), key));
        }
    }
    if new_designs && !f.is_empty() {
        v.extend(footer_band(&f, inner, DIALOG_INSET, narrow, t));
    } else {
        v.extend(
            footer_lines(&f, inner, narrow, t, new_designs)
                .into_iter()
                .map(ins),
        );
    }
}

fn export_lines(lay: &Layout, e: &ExportOptions) -> Vec<SLine> {
    let (t, inner) = (lay.t, lay.inner);
    let mut v = vec![lay.header("Export session", "esc")];
    v.push(SLine::blank());
    let ff = &t.text.formfield;
    // Only the focused control is highlighted; the mark alone shows what is checked.
    let mark = |id: &str, checked: bool| {
        if e.focused() == id {
            ff.focused
        } else if checked {
            ff.selected
        } else {
            t.text.muted
        }
    };
    let label = |id: &str| {
        if e.focused() == id {
            ff.focused
        } else {
            ff.base
        }
    };
    v.push(ins(SLine::new(vec![
        seg("Export as:", fg(t.text.base)),
        pad(2),
        seg(
            if e.json { "○" } else { "◉" },
            fg(mark("markdown", !e.json)),
        ),
        pad(1),
        seg("Markdown", fg(label("markdown"))),
        pad(3),
        seg(if e.json { "◉" } else { "○" }, fg(mark("json", e.json))),
        pad(1),
        seg("JSON", fg(label("json"))),
    ])));
    let check = |b: bool| if b { "[x]" } else { "[ ]" };
    let row = |id: &str, checked: bool, text: &str| {
        ins(SLine::new(vec![
            seg(check(checked), fg(mark(id, checked))),
            pad(1),
            seg(text.to_string(), fg(label(id))),
        ]))
    };
    if e.json {
        v.push(SLine::blank());
        v.push(row("sanitize", e.sanitize, "Sanitize sensitive data"));
    } else {
        v.push(SLine::blank());
        v.push(row("thinking", e.thinking, "Include thinking"));
        v.push(SLine::blank());
        v.push(row("tools", e.tools, "Include tools"));
    }
    v.push(SLine::blank());
    let btn = |id: &str, text: &str| {
        let focused = e.focused() == id;
        let (f, b) = if focused {
            (
                t.text.action.primary.focused,
                t.background.action.primary.focused,
            )
        } else {
            (t.text.action.primary.base, t.background.action.primary.base)
        };
        Seg::new(format!("    {text}    "), fg_bg(f, b))
    };
    let copy = btn("copy", "Copy");
    let export = btn("export", "Export");
    let used = copy.width() + 1 + export.width();
    v.push(SLine::new(vec![
        pad(DIALOG_INSET + inner.saturating_sub(used)),
        copy,
        pad(1),
        export,
    ]));
    v.push(SLine::blank());
    v
}
