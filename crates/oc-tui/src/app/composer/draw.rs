//! Composer drawer rows.

use super::TAB_CLICK;
use crate::app::App;
use crate::theme::Theme;
use crate::ui::text::*;
use crate::util::locale::{self, width as sw};
use ratatui::style::{Modifier, Style};

impl App {
    /// Composer lines (rendered above the prompt).
    pub fn composer_lines(&self, t: &Theme, width: usize) -> Vec<SLine> {
        let st = self.composer_state();
        let kb = &self.keybinds;
        let bg = t.background.raised.base;
        let bar = Seg::new("┃", Style::default().fg(t.border.tui()).bg(bg.tui()));
        let inner = width.saturating_sub(4);
        let mut body: Vec<SLine> = Vec::new();
        let tabs = self.composer_tabs();
        let mut head: Vec<Seg> = vec![seg(" ", fg(t.text.base))];
        if tabs.len() > 1 {
            for (i, (id, label)) in tabs.iter().enumerate() {
                if i > 0 {
                    head.push(seg("  ", fg(t.text.base)));
                }
                // A tab label switches to its tab on click (2.3.0).
                let click = Click::Custom(format!("{TAB_CLICK}{id}"));
                if *id == st.tab {
                    head.push(Seg::new(*label, bold(fg(t.text.base))).on_click(click));
                } else {
                    head.push(seg(*label, fg(t.text.muted)).on_click(click));
                }
            }
        } else {
            head.push(Seg::new(tabs[0].1, bold(fg(t.text.base))));
        }
        let used: usize = head.iter().map(|s| s.width()).sum();
        head.push(seg(
            " ".repeat(inner.saturating_sub(used + 3)),
            fg(t.text.base),
        ));
        head.push(seg("esc", fg(t.text.muted)));
        body.push(SLine::new(head));
        body.push(SLine::blank());
        let row = |text: String, right: Option<&str>, selected: bool, current: bool| -> SLine {
            let (f, b, bold_) = if selected {
                (
                    t.text.action.primary.focused,
                    t.background.action.primary.focused,
                    true,
                )
            } else if current {
                (
                    t.text.action.primary.selected,
                    t.background.action.primary.selected,
                    false,
                )
            } else {
                (
                    t.text.action.primary.base,
                    t.background.action.primary.base,
                    false,
                )
            };
            let mut st = fg(f);
            if b.a > 0 {
                st = st.bg(b.tui());
            }
            if bold_ {
                st = st.add_modifier(Modifier::BOLD);
            }
            let rw = right.map(sw).unwrap_or(0);
            let text = locale::truncate_width(&text, inner.saturating_sub(2 + rw + 1));
            let mut segs = vec![Seg::new(" ", st), Seg::new(text.clone(), st)];
            let used = 1 + sw(&text);
            segs.push(Seg::new(
                " ".repeat(inner.saturating_sub(used + rw + 1)),
                st,
            ));
            if let Some(r) = right {
                segs.push(Seg::new(
                    r.to_string(),
                    if selected { st } else { fg(t.text.muted) },
                ));
            }
            segs.push(Seg::new(" ", st));
            SLine::new(segs)
        };
        let mut list: Vec<SLine> = Vec::new();
        let mut hints: Vec<(String, String)> = Vec::new();
        match st.tab.as_str() {
            "scripts" => {
                let entries = self.script_entries();
                if entries.is_empty() {
                    list.push(SLine::new(vec![seg(
                        " No running scripts",
                        fg(t.text.muted),
                    )]));
                }
                for (i, entry) in entries.iter().enumerate() {
                    list.push(row(
                        entry.label.clone(),
                        Some(&Self::script_elapsed(entry.started_at)),
                        i == st.selected,
                        false,
                    ));
                }
                if !entries.is_empty() {
                    hints.push(("cancel".into(), kb.shortcut("composer.script.cancel")));
                }
            }
            "subagents" => {
                let entries = self.subagent_entries();
                if entries.is_empty() {
                    list.push(SLine::new(vec![seg(
                        if self.subagents_active {
                            " No active subagents"
                        } else {
                            " No inactive subagents"
                        },
                        fg(t.text.muted),
                    )]));
                }
                for (i, e) in entries.iter().enumerate() {
                    list.push(row(
                        format!("{}{}: {}", e.prefix, e.agent, e.title),
                        if e.running { Some("Running") } else { None },
                        i == st.selected,
                        e.current,
                    ));
                }
                if entries.get(st.selected).is_some_and(|e| e.active()) {
                    hints.push((
                        "interrupt".into(),
                        kb.shortcut("composer.subagent.interrupt"),
                    ));
                }
                hints.push((
                    format!(
                        "show {}",
                        if self.subagents_active {
                            "inactive"
                        } else {
                            "active"
                        }
                    ),
                    "ctrl+a".into(),
                ));
            }
            "shell" => {
                let entries = self.shell_entries();
                if entries.is_empty() {
                    list.push(SLine::new(vec![seg(
                        " No shell commands",
                        fg(t.text.muted),
                    )]));
                }
                for (i, (_, cmd)) in entries.iter().enumerate() {
                    list.push(row(cmd.clone(), None, i == st.selected, false));
                }
                if !entries.is_empty() {
                    hints.push(("output".into(), kb.shortcut("composer.shell.select")));
                    hints.push(("kill".into(), kb.shortcut("composer.shell.kill")));
                }
            }
            _ => {
                let visible = self.terminal_visible();
                for (i, (id, title)) in self.terminal_entries().iter().enumerate() {
                    list.push(row(
                        title.clone(),
                        None,
                        i == st.selected,
                        visible.as_deref() == Some(id.as_str()),
                    ));
                }
            }
        }
        let start = st.selected.saturating_sub(4);
        body.extend(list.into_iter().skip(start).take(5));
        body.push(SLine::blank());
        let mut foot: Vec<Seg> = vec![seg(" ", fg(t.text.base))];
        for (label, key) in &hints {
            if foot.len() > 1 {
                foot.push(seg("  ", fg(t.text.base)));
            }
            foot.push(Seg::new(label.clone(), bold(fg(t.text.base))));
            foot.push(seg(format!(" {key}"), fg(t.text.muted)));
        }
        if tabs.len() > 1 {
            if foot.len() > 1 {
                foot.push(seg("  ", fg(t.text.base)));
            }
            foot.push(Seg::new("tabs", bold(fg(t.text.base))));
            foot.push(seg(" ←/→", fg(t.text.muted)));
        }
        body.push(SLine::new(foot));
        let mut out = vec![SLine::new(vec![bar.clone()]).with_bg(Some(bg.tui()))];
        for l in body {
            out.push(
                l.prefixed(&[bar.clone(), seg(" ", fg(t.text.base))])
                    .with_bg(Some(bg.tui())),
            );
        }
        out.push(SLine::new(vec![bar]).with_bg(Some(bg.tui())));
        out
    }
}
