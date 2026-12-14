//! Diff viewer keys and commands, diff source/base selection, and the help dialog.

use super::{DIFF_IDS, DiffLayout, MIN_SPLIT_WIDTH, patch_order, source_label};
use crate::app::App;
use crate::keymap::{Match, Stroke};
use crate::ui::dialog::{Dialog, Opt, Select, Size};
use crate::ui::text::{SLine, Seg, bold, fg, seg};

impl App {
    /// Keys while the diff viewer has focus.
    pub fn diff_key(&mut self, seq: &[Stroke]) -> crate::keymap::Match {
        let kb = self.keybinds.clone();
        let mut prefix = false;
        for id in DIFF_IDS {
            match kb.match_command(id, seq) {
                Match::Full => {
                    if *id == "diff.toggle_fullscreen" && self.active_panel().is_none() {
                        continue;
                    }
                    self.diff_command(id);
                    return Match::Full;
                }
                Match::Prefix => prefix = true,
                Match::None => {}
            }
        }
        if prefix { Match::Prefix } else { Match::None }
    }

    pub(super) fn diff_scroll_to(&mut self, line: usize) {
        if let Some(d) = self.diff.as_mut() {
            d.scroll = line.min(d.total.saturating_sub(d.viewport));
        }
    }

    pub fn diff_command(&mut self, id: &str) {
        let Some(d) = self.diff.clone() else { return };
        let page = d.viewport.max(1);
        let order = patch_order(&d.files);
        match id {
            "diff.close" => self.close_diff(),
            "diff.down" => self.diff_scroll_to(d.scroll + 1),
            "diff.up" => self.diff_scroll_to(d.scroll.saturating_sub(1)),
            "diff.page.down" => self.diff_scroll_to(d.scroll + page),
            "diff.page.up" => self.diff_scroll_to(d.scroll.saturating_sub(page)),
            "diff.half_page.down" => self.diff_scroll_to(d.scroll + page / 2),
            "diff.half_page.up" => self.diff_scroll_to(d.scroll.saturating_sub(page / 2)),
            "diff.first" => self.diff_scroll_to(0),
            "diff.last" => self.diff_scroll_to(usize::MAX),
            "diff.next_hunk" => {
                if let Some(h) = d.hunk_starts.iter().find(|h| **h > d.scroll) {
                    self.diff_scroll_to(*h);
                }
            }
            "diff.previous_hunk" => {
                if let Some(h) = d.hunk_starts.iter().rev().find(|h| **h < d.scroll) {
                    self.diff_scroll_to(*h);
                }
            }
            "diff.next_file" | "diff.previous_file" => {
                if order.is_empty() {
                    return;
                }
                let cur = d.selected.or_else(|| self.diff_current_file(&d));
                let next = match cur.and_then(|c| order.iter().position(|f| *f == c)) {
                    None => order[0],
                    Some(p) if id == "diff.next_file" => order[(p + 1).min(order.len() - 1)],
                    Some(p) => order[p.saturating_sub(1)],
                };
                if let Some(dv) = self.diff.as_mut() {
                    dv.selected = Some(next);
                    dv.exhausted = None;
                }
                let single = self.diff_single();
                match d.file_starts.iter().find(|(f, _)| *f == next) {
                    Some((_, start)) if !single => self.diff_scroll_to(*start),
                    _ => self.diff_scroll_to(0),
                }
            }
            "diff.toggle_file_tree" => {
                if d.layout.compact() {
                    return;
                }
                let v = !self.diff_tree_enabled();
                self.config.set("diffs.tree", Some(serde_json::json!(v)));
            }
            "diff.single_patch" => {
                let single = self.diff_single();
                let cur = d
                    .selected
                    .or_else(|| self.diff_current_file(&d))
                    .or_else(|| order.first().copied());
                if let Some(dv) = self.diff.as_mut() {
                    dv.selected = cur;
                }
                self.config
                    .set("diffs.single", Some(serde_json::json!(!single)));
                self.diff_scroll_to(0);
            }
            "diff.switch_source" => self.open_diff_source(),
            "diff.toggle_view" => {
                if !self.diff_split_available(&d.layout) {
                    return;
                }
                let current = self.diff_view_split(&d.layout);
                let next = if current { "unified" } else { "split" };
                if let Some(dv) = self.diff.as_mut() {
                    dv.view = Some(next.into());
                }
                self.config.set("diffs.view", Some(serde_json::json!(next)));
            }
            "diff.toggle_fullscreen" => {
                if self.active_panel().is_none() {
                    return;
                }
                let before = self.panel_presentation();
                self.toggle_panel_fullscreen();
                let after = self.panel_presentation();
                // A narrow terminal forces full screen and ignores the toggle; only a real toggle is remembered.
                if after != before {
                    self.config.set(
                        "diffs.fullscreen",
                        Some(serde_json::json!(
                            after == super::super::panel::Presentation::Fullscreen
                        )),
                    );
                }
            }
            "diff.mark_reviewed" => {
                let cur = d.selected.or_else(|| self.diff_current_file(&d));
                if cur.is_some() && cur == d.exhausted {
                    return;
                }
                if let Some(i) = cur
                    && let Some(f) = d.files.get(i)
                {
                    let name = f.file.clone();
                    let single = self.diff_single();
                    if let Some(dv) = self.diff.as_mut() {
                        let reviewed = dv.reviewed.contains(&name);
                        if reviewed {
                            dv.reviewed.remove(&name);
                        } else {
                            dv.reviewed.insert(name);
                        }
                        let p = order.iter().position(|x| *x == i);
                        let next = if single && !reviewed {
                            p.and_then(|p| order.get(p + 1)).copied().unwrap_or(i)
                        } else {
                            i
                        };
                        dv.selected = Some(next);
                        dv.exhausted = if single && !reviewed && next == i {
                            Some(i)
                        } else {
                            None
                        };
                    }
                }
            }
            "diff.help" => self.open_diff_help(),
            _ => {}
        }
        self.dirty = true;
    }

    fn diff_pane_width(&self, l: &DiffLayout) -> usize {
        let tree = if self.diff_tree_shown(l) {
            Self::diff_tree_width(l)
        } else {
            0
        };
        l.width.saturating_sub(tree + l.inset() * 2) as usize
    }

    fn diff_split_available(&self, l: &DiffLayout) -> bool {
        self.diff_pane_width(l) >= MIN_SPLIT_WIDTH
    }

    pub(super) fn diff_view_split(&self, l: &DiffLayout) -> bool {
        if !self.diff_split_available(l) {
            return false;
        }
        let stored = self
            .diff
            .as_ref()
            .and_then(|d| d.view.clone())
            .or_else(|| self.config.str("diffs.view").map(|s| s.to_string()));
        stored.as_deref() != Some("unified")
    }

    pub fn open_diff_source(&mut self) {
        let Some(d) = &self.diff else { return };
        let mut sources = vec!["branch", "committed", "working"];
        if d.session.is_some() {
            sources.push("turn");
        }
        let mut opts: Vec<Opt> = sources
            .iter()
            .map(|s| {
                let (l, desc) = source_label(s);
                Opt::new(format!("{l:<11}"), *s).desc(desc)
            })
            .collect();
        let base = d.selected_base.clone().or(d.base.clone());
        opts.push(
            Opt::new(format!("{:<11}", "Base"), "base")
                .desc(base.unwrap_or_else(|| "Choose…".into())),
        );
        let mut s = Select::new("Diff source", opts);
        s.render_filter = false;
        s.skip_filter = true;
        s.current = Some(d.mode.clone());
        self.open_dialog(Dialog::select("diff-source", s, Size::Medium));
    }

    pub fn diff_source_selected(&mut self, v: &str) {
        self.dialogs.clear();
        if v == "base" {
            let dir = self
                .diff
                .as_ref()
                .map(|d| d.location.clone())
                .unwrap_or_default();
            let c = self.client.clone();
            let mut s = Select::new("Base branch", vec![]);
            s.placeholder = "Search local and remote branches".into();
            s.skip_filter = true;
            s.footer_text = Some((
                "Remembered until the TUI exits".into(),
                self.theme().dialog().text.muted,
            ));
            s.empty = Some("Loading branches…".into());
            s.current = self.diff.as_ref().and_then(|d| d.selected_base.clone());
            self.open_dialog(Dialog::select("diff-base", s, Size::Medium));
            self.spawn(
                async move { c.vcs_branches("", 100, Some(&dir)).await },
                |app, r| {
                    let t = app.theme().dialog().clone();
                    let Some(sel) = app
                        .dialogs
                        .last_mut()
                        .filter(|d| d.purpose == "diff-base")
                        .and_then(|d| d.sel())
                    else {
                        return;
                    };
                    match r {
                        Ok(list) => {
                            sel.options =
                                list.into_iter().map(|b| Opt::new(b.clone(), b)).collect();
                            sel.empty = Some("No branches found".into());
                        }
                        Err(_) => {
                            sel.empty = Some(
                                "Could not load branches. Reopen the picker to try again.".into(),
                            );
                            sel.empty_color = Some(t.text.feedback.error.base);
                        }
                    }
                    app.dirty = true;
                },
            );
            return;
        }
        self.diff_memory = Some(v.to_string());
        if let Some(d) = self.diff.as_mut() {
            d.mode = v.to_string();
            d.scroll = 0;
        }
        self.load_diff();
    }

    pub fn diff_base_selected(&mut self, v: &str) {
        self.dialogs.clear();
        if let Some(d) = self.diff.as_mut() {
            d.selected_base = Some(v.to_string());
        }
        self.load_diff();
    }

    pub(super) fn open_diff_help(&mut self) {
        let kb = &self.keybinds;
        let t = self.theme().dialog().clone();
        let short = |ids: &[&str]| {
            ids.iter()
                .map(|i| kb.shortcut(i))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" / ")
        };
        let all = |id: &str| {
            kb.get(id)
                .iter()
                .map(|s| crate::keymap::format_sequence(s, &kb.leader_text))
                .collect::<Vec<_>>()
                .join(" / ")
        };
        let single = self.diff_single();
        let layout = self.diff.as_ref().map(|d| d.layout).unwrap_or_default();
        let mut view = vec![
            (short(&["diff.toggle_view"]), "Split / unified"),
            (short(&["diff.single_patch"]), "All files / single file"),
        ];
        if !layout.compact() {
            view.push((short(&["diff.toggle_file_tree"]), "Show / hide file tree"));
        }
        view.push((short(&["diff.switch_source"]), "Switch diff source"));
        if layout.panel {
            view.push((
                short(&["diff.toggle_fullscreen"]),
                "Full screen / split view",
            ));
        }
        view.push((all("diff.close"), "Close diff viewer"));
        let groups: Vec<(&str, Vec<(String, &str)>)> = vec![
            (
                "Review",
                vec![
                    (all("diff.next_file"), "Next file"),
                    (all("diff.previous_file"), "Previous file"),
                    (
                        short(&["diff.mark_reviewed"]),
                        if single {
                            "Review + next / reopen"
                        } else {
                            "Review + collapse / reopen"
                        },
                    ),
                    (
                        short(&["diff.next_hunk", "diff.previous_hunk"]),
                        "Next / previous change",
                    ),
                    ("right-click".into(), "File menu (heading or tree)"),
                ],
            ),
            (
                "Scroll",
                vec![
                    (short(&["diff.down", "diff.up"]), "Down / up"),
                    (
                        short(&["diff.half_page.down", "diff.half_page.up"]),
                        "Half page down / up",
                    ),
                    (short(&["diff.page.down", "diff.page.up"]), "Page down / up"),
                    (short(&["diff.first", "diff.last"]), "First / last"),
                ],
            ),
            ("View", view),
        ];
        let mut lines = Vec::new();
        for (gi, (title, rows)) in groups.into_iter().enumerate() {
            if gi > 0 {
                lines.push(SLine::blank());
            }
            lines.push(SLine::new(vec![Seg::new(title, bold(fg(t.text.base)))]));
            for (k, label) in rows {
                let k = if k.is_empty() {
                    "unbound".to_string()
                } else {
                    k
                };
                lines.push(SLine::new(vec![
                    seg(format!("{k:<17}"), fg(t.text.base)),
                    seg("  ", fg(t.text.base)),
                    seg(label, fg(t.text.muted)),
                ]));
            }
        }
        let mut td = crate::ui::dialog::TextDialog::new("Diff shortcuts", lines);
        td.close_label = "esc close".into();
        td.height = Some(
            td.lines
                .len()
                .min((self.size.1 as usize).saturating_sub(6))
                .max(1),
        );
        let mut d = Dialog::text("text", td);
        d.centered = true;
        self.open_dialog(d);
    }
}
