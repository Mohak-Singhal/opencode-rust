//! Prompt, export, and text dialog bodies, and button rows.

use super::footer::Footer;
use super::lines::pad;
use crate::theme::color::Rgba;
use crate::theme::resolve::Theme;
use crate::ui::text::{Click, SLine, Seg, fg, fg_bg};

/// Single-line text input dialog (`DialogPrompt`).
#[derive(Clone, Debug, Default)]
pub struct PromptDialog {
    pub title: String,
    pub placeholder: String,
    pub value: String,
    pub cursor: usize,
    pub description: Vec<(String, crate::theme::Rgba)>,
    /// While set, the input is locked and the body shows a spinner with this text.
    pub busy: Option<String>,
    /// Extra footer actions `(title, keybind id)` after "submit".
    pub actions: Vec<(String, String)>,
}

impl PromptDialog {
    pub fn new(title: &str, placeholder: &str, value: &str) -> PromptDialog {
        PromptDialog {
            title: title.into(),
            placeholder: if placeholder.is_empty() {
                "Enter text".into()
            } else {
                placeholder.into()
            },
            value: value.into(),
            cursor: value.len(),
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExportOptions {
    pub json: bool,
    pub thinking: bool,
    pub tools: bool,
    pub sanitize: bool,
    pub focus: usize,
}

impl Default for ExportOptions {
    fn default() -> Self {
        ExportOptions {
            json: false,
            thinking: true,
            tools: true,
            sanitize: false,
            focus: 0,
        }
    }
}

impl ExportOptions {
    /// Tab order of focusable controls.
    pub fn order(&self) -> Vec<&'static str> {
        if self.json {
            vec!["markdown", "json", "sanitize", "copy", "export"]
        } else {
            vec!["markdown", "json", "thinking", "tools", "copy", "export"]
        }
    }
    pub fn focused(&self) -> &'static str {
        let o = self.order();
        o[self.focus.min(o.len() - 1)]
    }
}

/// A text dialog in the shared layout: a header, free-form lines and an optional footer.
#[derive(Clone, Debug, Default)]
pub struct TextDialog {
    pub title: String,
    /// Text after the title (`DialogHeader` children), muted: `(text, grows)`. A growing text fills the
    /// row and is clipped (the `/btw` question); otherwise it sits right-aligned before `esc` (a status).
    pub title_extra: Option<(String, bool)>,
    /// Header gap between title, extra text and the close label (`gap`, 2 for headers with extras).
    pub header_gap: usize,
    /// Close label, `esc` by default.
    pub close_label: String,
    /// Fixed rows above the scrolling body.
    pub pre: Vec<SLine>,
    pub lines: Vec<SLine>,
    pub scroll: usize,
    /// Fixed height of the scrolling body (else up to the terminal height - 10).
    pub height: Option<usize>,
    /// Raised band behind the body that bleeds over the side padding (`DialogBleed`), with one blank
    /// row above and below the text.
    pub band: Option<Rgba>,
    pub footer: Option<Footer>,
    /// A single right-aligned button in the legacy footer (`Close` in the export result).
    pub button: Option<String>,
    /// Side padding, `DIALOG_INSET` by default (the fork dialog's pending view uses the list inset).
    pub inset: Option<usize>,
    /// The band's blank rows are part of `lines` and scroll with them (a scrollbox's padding).
    pub band_scrolls: bool,
    /// Rows inside the header box, under the title row (a source path).
    pub under_header: Vec<SLine>,
    /// Color of `title_extra` (muted by default).
    pub title_extra_color: Option<Rgba>,
    /// Fixed rows after the scrolling body (and its band), each group after a blank row.
    pub post: Vec<SLine>,
    /// A footer that renders nothing still takes its gap row (a legacy `DialogFooter` without actions).
    pub empty_footer_gap: bool,
    /// `DialogHeader titleView`: styled title segments drawn instead of the bold `title`.
    pub title_view: Option<Vec<Seg>>,
    /// Renders nothing inside the dialog box (a `<Show>` whose condition went false).
    pub empty: bool,
    /// A `DialogButtons` row in place of the footer (2.2.7: the update dialog).
    pub buttons: Option<Buttons>,
}

/// `DialogButtons`: right-aligned buttons, the active one highlighted; ←/shift+tab and →/tab move, wrapping.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Buttons {
    pub labels: Vec<String>,
    pub active: usize,
}

impl Buttons {
    /// The active button defaults to the last one.
    pub fn new(labels: Vec<String>) -> Buttons {
        let active = labels.len().saturating_sub(1);
        Buttons { labels, active }
    }
    pub fn step(&mut self, d: isize) {
        let n = self.labels.len() as isize;
        if n > 0 {
            self.active = (((self.active as isize + d) % n + n) % n) as usize;
        }
    }
}

/// The `DialogButtons` row: ` label ` boxes without gaps, right-aligned in `inner`; clicks resolve per button.
pub fn button_row(
    labels: &[String],
    active: usize,
    inset: usize,
    inner: usize,
    t: &Theme,
) -> SLine {
    let btns: Vec<Seg> = labels
        .iter()
        .enumerate()
        .map(|(i, label)| {
            let text = format!(" {label} ");
            if i == active {
                Seg::new(
                    text,
                    fg_bg(
                        t.text.action.primary.focused,
                        t.background.action.primary.focused,
                    ),
                )
            } else {
                Seg::new(text, fg(t.text.muted))
            }
        })
        .collect();
    let used: usize = btns.iter().map(|b| b.width()).sum();
    let mut segs = vec![pad(inset + inner.saturating_sub(used))];
    segs.extend(btns);
    SLine::new(segs).on_click(Some(Click::Custom("buttons".into())))
}

impl TextDialog {
    pub fn new(title: impl Into<String>, lines: Vec<SLine>) -> TextDialog {
        TextDialog {
            title: title.into(),
            lines,
            close_label: "esc".into(),
            header_gap: 0,
            ..Default::default()
        }
    }
    pub fn footer(mut self, f: Footer) -> TextDialog {
        self.footer = Some(f);
        self
    }
}
