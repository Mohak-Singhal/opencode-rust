//! Composer opening, tab switching, key handling and shell output.

use super::Composer;
use super::jobs::busy_tab;
use crate::app::{App, Route, Toast};
use crate::keymap::{Match, Stroke};
use crate::ui::text::*;
use crate::util::locale;

impl App {
    /// `session.child.first` with a tab: open the composer on that tab (never closes it).
    pub fn open_composer_tab(&mut self, tab: &str) {
        // A tab that is not registered because there are no matching jobs opens on the first tab.
        let tab = if self.composer_tabs().iter().any(|(id, _)| *id == tab) {
            tab
        } else {
            "subagents"
        };
        if self.composer.as_ref().is_some_and(|c| c.tab == tab) {
            return;
        }
        let selected = if tab == "subagents" {
            self.subagent_entries()
                .iter()
                .position(|e| e.current)
                .unwrap_or(0)
        } else {
            0
        };
        self.composer = Some(Composer {
            tab: tab.into(),
            selected,
        });
        self.dirty = true;
    }

    /// A click on a composer tab label.
    pub fn composer_tab_click(&mut self, tab: &str) {
        if !self.composer_open() || !self.composer_tabs().iter().any(|(id, _)| *id == tab) {
            return;
        }
        let mut st = self.composer_state();
        if st.tab != tab {
            st.tab = tab.into();
            st.selected = 0;
        }
        self.composer = Some(st);
        self.dirty = true;
    }

    /// Without a tab: close an open picker, else open it on the first busy tab (2.4.1, #64972).
    pub fn toggle_composer(&mut self) {
        if self.composer.is_some() {
            self.composer = None;
        } else {
            let requested = self
                .session_id()
                .map(|sid| busy_tab(self.busy_counts(sid)))
                .unwrap_or("subagents");
            // If there are no running scripts, Scripts is absent and the picker falls back to Subagents.
            let tab = if self.composer_tabs().iter().any(|(id, _)| *id == requested) {
                requested
            } else {
                "subagents"
            };
            let selected = if tab == "subagents" {
                self.subagent_entries()
                    .iter()
                    .position(|e| e.current)
                    .unwrap_or(0)
            } else {
                0
            };
            self.composer = Some(Composer {
                tab: tab.into(),
                selected,
            });
        }
        self.dirty = true;
    }

    fn close_composer(&mut self) {
        self.composer = None;
        if let Some(p) = self.session().and_then(|s| s.parent_id.clone())
            && self.active_form().is_none()
        {
            self.navigate(Route::Session(p));
        }
    }

    /// Keys while the composer is open (`composer` mode, priority 1).
    pub fn composer_key(&mut self, s: &Stroke) -> bool {
        if !self.composer_open() {
            return false;
        }
        let mut st = self.composer_state();
        let kb = self.keybinds.clone();
        let is = |id: &str| kb.match_command(id, std::slice::from_ref(s)) == Match::Full;
        let tabs = self.composer_tabs();
        match (s.name.as_str(), s.ctrl) {
            ("left", false) | ("right", false) if tabs.len() > 1 => {
                let i = tabs.iter().position(|(id, _)| *id == st.tab).unwrap_or(0);
                let d: isize = if s.name == "left" { -1 } else { 1 };
                let n = tabs.len() as isize;
                st.tab = tabs[(((i as isize + d) % n + n) % n) as usize]
                    .0
                    .to_string();
                st.selected = 0;
                self.composer = Some(st);
                return true;
            }
            ("escape", _) | ("c", true) => {
                self.close_composer();
                return true;
            }
            ("a", true) if st.tab == "subagents" => {
                self.subagents_active = !self.subagents_active;
                st.selected = 0;
                self.composer = Some(st);
                return true;
            }
            _ => {}
        }
        let count = match st.tab.as_str() {
            "scripts" => self.script_entries().len(),
            "subagents" => self.subagent_entries().len(),
            "shell" => self.shell_entries().len(),
            _ => self.terminal_entries().len(),
        };
        let (up, down, select, kill) = match st.tab.as_str() {
            "scripts" => (
                "composer.script.up",
                "composer.script.down",
                "",
                "composer.script.cancel",
            ),
            "subagents" => (
                "composer.subagent.up",
                "composer.subagent.down",
                "composer.subagent.select",
                "composer.subagent.interrupt",
            ),
            "shell" => (
                "composer.shell.up",
                "composer.shell.down",
                "composer.shell.select",
                "composer.shell.kill",
            ),
            _ => (
                "composer.terminal.up",
                "composer.terminal.down",
                "composer.terminal.select",
                "",
            ),
        };
        if is(up) {
            if st.selected == 0 && st.tab != "terminals" {
                self.close_composer();
            } else {
                st.selected = if st.selected == 0 {
                    count.saturating_sub(1)
                } else {
                    st.selected - 1
                };
                self.composer = Some(st);
            }
            return true;
        }
        if is(down) {
            st.selected = if count == 0 {
                0
            } else if st.tab == "subagents" {
                (st.selected + 1).min(count - 1)
            } else {
                (st.selected + 1) % count
            };
            self.composer = Some(st);
            return true;
        }
        if is(select) {
            match st.tab.as_str() {
                "scripts" => {}
                "subagents" => {
                    if let Some(e) = self.subagent_entries().get(st.selected).cloned() {
                        self.composer = None;
                        self.navigate(Route::Session(e.id));
                    }
                }
                "shell" => {
                    if let Some((id, cmd)) = self.shell_entries().get(st.selected).cloned() {
                        self.open_shell_output(&id, &cmd);
                    }
                }
                _ => {
                    if let (Some((id, _)), Some(sid)) = (
                        self.terminal_entries().get(st.selected).cloned(),
                        self.session_id().map(|x| x.to_string()),
                    ) {
                        self.composer = None;
                        self.terminal_open = true;
                        if id == "new" {
                            self.new_terminal(&sid);
                        } else {
                            self.select_terminal(&sid, Some(&id));
                        }
                    }
                }
            }
            return true;
        }
        if !kill.is_empty() && is(kill) {
            match st.tab.as_str() {
                "scripts" => {
                    if let Some(entry) = self.script_entries().get(st.selected) {
                        let c = self.client.clone();
                        let id = entry.id.clone();
                        self.call(async move { c.job_cancel(&id).await }, |_, _| {});
                    }
                }
                "subagents" => {
                    // A running subagent is interrupted, and the jobs in its tree are cancelled.
                    if let Some(e) = self.subagent_entries().get(st.selected).cloned() {
                        if e.running {
                            let c = self.client.clone();
                            let id = e.id.clone();
                            self.call(async move { c.interrupt(&id, false).await }, |_, _| {});
                        }
                        for job in e.jobs {
                            let c = self.client.clone();
                            self.call(async move { c.job_cancel(&job).await }, |_, _| {});
                        }
                    }
                }
                _ => {
                    if let Some((id, _)) = self.shell_entries().get(st.selected).cloned() {
                        let c = self.client.clone();
                        let dir = self.location_dir();
                        self.call(
                            async move { c.shell_remove(&id, Some(&dir)).await },
                            |_, _| {},
                        );
                    }
                }
            }
            return true;
        }
        false
    }

    pub fn open_shell_output(&mut self, id: &str, command: &str) {
        let c = self.client.clone();
        let dir = self.location_dir();
        let shell = id.to_string();
        let cmd = command.to_string();
        let running = self.loc().is_some_and(|l| {
            l.shells
                .iter()
                .any(|s| s.id == shell && s.status == "running")
        });
        self.spawn(
            async move { c.shell_output(&shell, 0, Some(&dir)).await },
            move |app, r| {
                use crate::ui::dialog::{Dialog, Footer, FooterItem, Size, TextDialog};
                let t = app.theme().dialog().clone();
                // `DialogShellOutput`: the command (up to 3 rows), the omitted note, then the output.
                let mut pre: Vec<SLine> = wrap(
                    &[seg(cmd.clone(), fg(t.text.muted))],
                    (Size::XLarge.width() as usize)
                        .min(app.size.0.saturating_sub(2) as usize)
                        .saturating_sub(6),
                    crate::ui::text::Wrap::Word,
                )
                .into_iter()
                .take(3)
                .map(SLine::new)
                .collect();
                pre.push(SLine::blank());
                let mut lines = Vec::new();
                match r {
                    Ok(o) => {
                        if o.truncated {
                            pre.push(SLine::new(vec![seg(
                                "Earlier output omitted · showing recent output",
                                fg(t.text.muted),
                            )]));
                            pre.push(SLine::blank());
                        }
                        let text = locale::strip_ansi(&o.output)
                            .replace("\r\n", "\n")
                            .replace('\r', "\n");
                        if text.trim().is_empty() {
                            lines.push(SLine::new(vec![seg(
                                "No captured output. Output redirected to files is not shown here.",
                                fg(t.text.muted),
                            )]));
                        }
                        for l in text.lines() {
                            lines.push(SLine::new(vec![seg(l.to_string(), fg(t.text.base))]));
                        }
                    }
                    Err(_) => lines.push(SLine::new(vec![seg(
                        "Shell output is no longer available.",
                        fg(t.text.feedback.error.base),
                    )])),
                }
                let height = ((app.size.1 as f64 * 0.6).floor() as usize)
                    .saturating_sub(6)
                    .max(3);
                let mut td = TextDialog::new("Shell output", lines);
                td.pre = pre;
                td.title_extra = Some((
                    if running {
                        "Running".to_string()
                    } else {
                        "Exited".to_string()
                    },
                    false,
                ));
                td.header_gap = if app.size.0 < 60 { 1 } else { 2 };
                td.height = Some(height);
                td.scroll = usize::MAX / 2;
                td.footer = Some(Footer {
                    secondary: vec![
                        FooterItem::new("scroll", "↑/↓"),
                        FooterItem::new("follow", "end"),
                        FooterItem::new("back", "esc"),
                    ],
                    ..Default::default()
                });
                let mut d = Dialog::text("text", td);
                d.size = Size::XLarge;
                d.centered = true;
                app.open_dialog(d);
            },
        );
    }

    pub fn composer_toast_unavailable(&mut self) {
        self.toast(Toast::new("error", "Unable to load terminal"));
    }
}
