//! Command registry (palette + slash, spec §5.10) and command execution.

use super::{App, Route, Toast};
use crate::api::types::*;
use crate::state::cycle_variant;
use crate::ui::dialog::{
    Action, Body, DIALOG_INSET, Dialog, Footer, FooterItem, Opt, PromptDialog, Select, Size,
    TextDialog,
};
use crate::util::locale::{self, titlecase};
use serde_json::{Value, json};

mod dialogs;
mod helpers;
mod model_commands;
mod pickers;
mod registry;
mod run;
mod session_ops;
mod settings;

pub use settings::{SettingsRow, settings};

#[derive(Clone, Debug, Default)]
pub struct Cmd {
    pub id: String,
    pub title: String,
    pub group: &'static str,
    pub slash: Option<&'static str>,
    pub aliases: Vec<&'static str>,
    pub args: bool,
    pub palette: bool,
    pub suggested: bool,
    pub description: Option<String>,
}

fn cmd(id: &str, title: impl Into<String>, group: &'static str) -> Cmd {
    Cmd {
        id: id.into(),
        title: title.into(),
        group,
        palette: true,
        ..Default::default()
    }
}

impl Cmd {
    fn slash(mut self, s: &'static str) -> Cmd {
        self.slash = Some(s);
        self
    }
    fn aliases(mut self, a: &[&'static str]) -> Cmd {
        self.aliases = a.to_vec();
        self
    }
    fn args(mut self) -> Cmd {
        self.args = true;
        self
    }
    fn hidden(mut self) -> Cmd {
        self.palette = false;
        self
    }
    fn suggested(mut self, s: bool) -> Cmd {
        self.suggested = s;
        self
    }
}

/// `DialogDebug`: label column (10 + gap), word-wrapped values, the note and `copy enter` footer.
pub fn debug_dialog(app: &App, entries: &[(&str, String)], copied: bool) -> TextDialog {
    use crate::ui::text::{SLine, Wrap, fg, seg, wrap};
    let t = app.theme().dialog().clone();
    let w = (Size::Large.width() as usize)
        .min(app.size.0.saturating_sub(2) as usize)
        .saturating_sub(DIALOG_INSET * 2);
    let mut lines = Vec::new();
    for (k, v) in entries {
        let rows = wrap(
            &[seg(v.clone(), fg(t.text.base))],
            w.saturating_sub(11).max(1),
            Wrap::Word,
        );
        for (i, r) in rows.into_iter().enumerate() {
            let label = if i == 0 {
                format!("{k:<10} ")
            } else {
                " ".repeat(11)
            };
            lines.push(SLine::new(r).prefixed(&[seg(label, fg(t.text.muted))]));
        }
    }
    let copy = if copied {
        FooterItem::new("✓ copied", "enter").color(t.text.feedback.success.base)
    } else {
        FooterItem::new("copy", "enter")
    };
    TextDialog::new("Debug", lines).footer(Footer {
        children: vec![seg("Share this when reporting an issue.", fg(t.text.muted))],
        secondary: vec![],
        primary: vec![copy],
    })
}

/// The `/btw` answer (`Answer` in `feature-plugins/prompt/btw.tsx`).
pub fn btw_answer(app: &App, question: &str, answer: &str, copied: bool) -> Dialog {
    let base = app.theme().clone();
    let t = base.dialog().clone();
    let width = (Size::Large.width() as usize)
        .min(app.size.0.saturating_sub(2) as usize)
        .saturating_sub(DIALOG_INSET * 2)
        .max(1);
    let st = crate::theme::SyntaxStyle::from_theme(&base);
    let label = |id: &str| app.session_link_label(id);
    let links = crate::ui::markdown::SessionLinks::new(&label);
    let o = crate::ui::markdown::MdOpts {
        theme: &base,
        syntax: &st,
        conceal: true,
        fg: base.markdown.text,
        mono: false,
        links: Some(&links),
    };
    let lines = crate::ui::markdown::render(answer, width, &o);
    let links = links.take();
    let question_line = question.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut td = TextDialog::new("/btw", lines);
    td.title_extra = Some((question_line, true));
    td.header_gap = 2;
    td.band = Some(base.background.raised.high);
    // The scrollbox holds at most max(8, 60% of the terminal) rows, including its padding rows.
    let max = ((app.size.1 as f64 * 0.6).floor() as usize)
        .max(8)
        .saturating_sub(2);
    td.height = Some(max).filter(|m| td.lines.len() > *m);
    let copy = if copied {
        FooterItem::new("✓ copied", "").color(t.text.feedback.success.base)
    } else {
        FooterItem::new("copy", "c")
    };
    td.footer = Some(Footer {
        secondary: vec![copy, FooterItem::new("scroll", "j/k ↑/↓")],
        ..Default::default()
    });
    let mut d = Dialog::text("btw-answer", td);
    d.size = Size::Large;
    d.centered = true;
    // The labels its session links showed, so a change renders the answer again.
    d.data = json!({ "question": question, "answer": answer, "copied": copied, "links": links });
    d
}

/// `/copy`: the text of the latest assistant message or completed compaction with a summary
/// (whichever is later) before the revert point. `None` when there is none; empty text when the
/// assistant message has no text parts.
pub fn last_assistant_text(messages: &[Message], revert: Option<&str>) -> Option<String> {
    let m = messages
        .iter()
        .filter(|m| revert.is_none_or(|b| m.id.as_str() < b))
        .rev()
        .find(|m| {
            m.kind == "assistant"
                || (m.kind == "compaction"
                    && m.status.as_deref() == Some("completed")
                    && m.summary.as_deref().is_some_and(|s| !s.trim().is_empty()))
        })?;
    if m.kind == "compaction" {
        return Some(m.summary.as_deref().unwrap_or("").trim().to_string());
    }
    Some(
        m.content
            .iter()
            .filter_map(|c| {
                if let Content::Text { text, .. } = c {
                    Some(text.as_str())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string(),
    )
}

/// `path.join(cwd, "session-" + crypto.randomUUID() + ".<ext>")`.
pub(crate) fn export_path(cwd: &std::path::Path, ext: &str) -> std::path::PathBuf {
    cwd.join(format!("session-{}.{ext}", random_uuid()))
}

/// `crypto.randomUUID()`: a lowercase, hyphenated version 4 UUID.
pub(crate) fn random_uuid() -> String {
    let mut b: [u8; 16] = rand::random();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

#[cfg(test)]
thread_local! {
    /// Tests never start a browser; the URLs `open_url` was given are recorded here.
    pub static TEST_OPENED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub fn open_url(url: &str) {
    #[cfg(test)]
    {
        TEST_OPENED.with(|o| o.borrow_mut().push(url.to_string()));
        return;
    }
    #[cfg_attr(test, allow(unreachable_code))]
    let cmd = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(cmd)
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[cfg(test)]
mod command_dispatch_tests {
    #[test]
    fn unknown_and_early_model_commands_preserve_dirty_state() {
        let mut app = super::super::tests::app();
        app.dirty = false;
        assert!(!app.run_command("model.unknown", None));
        assert!(!app.dirty);
        app.store.location_mut("/work/proj").agents = Some(vec![]);
        assert!(app.run_command("agent.cycle", None));
        assert!(!app.dirty);
        assert!(app.run_command("model.list", None));
        assert!(app.dirty);
    }
}
