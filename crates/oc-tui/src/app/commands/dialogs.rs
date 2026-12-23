//! Theme, settings, timeline, fork, queue, stash, MCP, status, and debug dialogs.

use super::{debug_dialog, settings};
use crate::app::{App, Route, Toast};
use crate::ui::dialog::{Action, Dialog, Opt, Select, Size, TextDialog};
use crate::util::locale;
use serde_json::json;

impl App {
    pub fn open_theme_dialog(&mut self) {
        let names = self.themes.names();
        let opts: Vec<Opt> = names
            .iter()
            .map(|n| Opt::new(n.clone(), n.clone()))
            .collect();
        let mut s = Select::new("Themes", opts);
        s.placeholder = "Search themes".into();
        s.search_in_title = true;
        s.current = Some(self.themes.active.clone());
        self.theme_preview_initial = Some(self.themes.active.clone());
        self.open_dialog(Dialog::select("theme", s, Size::Medium));
    }

    pub fn open_settings(&mut self, focus: Option<&str>) {
        let mut opts = Vec::new();
        for (cat, title, path, values, labels, default) in settings() {
            let value = self.config.get(path).cloned().unwrap_or(default);
            let footer = if path == "theme.name" {
                self.themes.active.clone()
            } else if path == "scroll.speed" {
                format!("{:.2}", value.as_f64().unwrap_or(3.0))
            } else if path == "leader.timeout" {
                format!("{} ms", value.as_f64().unwrap_or(2000.0) as i64)
            } else if path == "attention.volume" {
                format!(
                    "{}%",
                    (value.as_f64().unwrap_or(0.4) * 100.0).round() as i64
                )
            } else if let Some(i) = values.iter().position(|v| *v == value) {
                labels.get(i).map(|s| s.to_string()).unwrap_or_else(|| {
                    value
                        .as_str()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| value.to_string())
                })
            } else {
                value
                    .as_str()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| value.to_string())
            };
            opts.push(Opt::new(title, path).cat(cat).foot(footer));
        }
        let mut s = Select::new("Settings", opts);
        s.search_in_title = true;
        s.current = Some(focus.unwrap_or("theme.name").to_string());
        s.hints = vec![("change".into(), "←/→".into())];
        s.actions = vec![Action::key("left"), Action::key("right")];
        let mut d = Dialog::select("settings", s, Size::Medium);
        if let Some(sel) = d.sel() {
            sel.focus_current_option();
        }
        self.open_dialog(d);
    }

    /// Step a setting value (`left`/`right`).
    pub fn change_setting(&mut self, path: &str, dir: i64) {
        let Some((_, _, _, values, _, default)) = settings().into_iter().find(|s| s.2 == path)
        else {
            return;
        };
        let current = self.config.get(path).cloned().unwrap_or(default);
        let next = match path {
            "theme.name" => {
                let names = self.themes.names();
                let i = names
                    .iter()
                    .position(|n| *n == self.themes.active)
                    .unwrap_or(0) as i64;
                let n = names.len() as i64;
                let name = names[(((i + dir) % n + n) % n) as usize].clone();
                self.set_theme(&name, true);
                return;
            }
            "scroll.speed" => json!(
                ((current.as_f64().unwrap_or(3.0) + 0.25 * dir as f64).clamp(0.25, 10.0) * 100.0)
                    .round()
                    / 100.0
            ),
            "leader.timeout" => {
                json!((current.as_f64().unwrap_or(2000.0) as i64 + 250 * dir).clamp(250, 10000))
            }
            "attention.volume" => json!(
                ((current.as_f64().unwrap_or(0.4) + 0.1 * dir as f64).clamp(0.0, 1.0) * 10.0)
                    .round()
                    / 10.0
            ),
            _ => {
                let i = values.iter().position(|v| *v == current).unwrap_or(0) as i64;
                let n = values.len() as i64;
                values[(((i + dir) % n + n) % n) as usize].clone()
            }
        };
        self.config.set(path, Some(next.clone()));
        if path == "theme.mode" {
            let mode = next.as_str().unwrap_or("system");
            self.themes.lock = crate::theme::Mode::parse(mode);
            if let Some(m) = self.themes.lock {
                self.themes.set_mode(m);
            }
            self.reload_theme();
        }
        if path == "leader.timeout" {
            self.keybinds = self.config.keybinds();
        }
        if path == "session.permissions" {
            self.autoaccept = next == json!("autoaccept");
        }
        // Rebuild the settings dialog keeping the selection.
        let selected = self
            .dialogs
            .last_mut()
            .and_then(|d| d.sel().map(|s| s.selected));
        self.open_settings(Some(path));
        if let (Some(sel), Some(i)) = (self.dialogs.last_mut().and_then(|d| d.sel()), selected) {
            sel.selected = i;
        }
    }

    pub(super) fn open_timeline(&mut self) {
        let Some(sid) = self.session_id().map(|s| s.to_string()) else {
            return;
        };
        let opts: Vec<Opt> = self
            .store
            .messages(&sid)
            .iter()
            .rev()
            .filter(|m| m.kind == "user")
            .map(|m| {
                Opt::new(m.text_str().replace('\n', " "), m.id.clone())
                    .foot(locale::time(m.time.created))
            })
            .collect();
        let cursor = self.store.message_cursor.get(&sid).and_then(|c| c.clone());
        let muted = self.theme().text.muted;
        let mut s = Select::new("Timeline", opts);
        s.search_in_title = true;
        if cursor.is_some() {
            let empty_now = s.options.is_empty();
            s.empty = Some("Loading session history…".into());
            s.empty_color = Some(muted);
            s.no_match = Some(
                if empty_now {
                    "Loading session history…"
                } else {
                    "No matches yet…"
                }
                .into(),
            );
            if !empty_now {
                s.footer_text = Some(("Loading session history…".into(), muted));
            }
        }
        self.open_dialog(Dialog::select("timeline", s, Size::Large));
        // Progressive timeline loading (#71471): open immediately with loaded prompts, then fetch
        // older pages in the background and merge them preserving the filter and selection.
        if let Some(mut next_cursor) = cursor {
            let c = self.client.clone();
            let target_sid = sid.clone();
            self.spawn(
                async move {
                    let mut older = Vec::new();
                    for _ in 0..50 {
                        let page = c
                            .messages_refs(&target_sid, 100, Some(&next_cursor))
                            .await?;
                        for v in page.data {
                            if let Some(m) = crate::api::types::Message::from_value(v) {
                                older.push(m);
                            }
                        }
                        match page.cursor.next {
                            Some(cur) if !cur.is_empty() && cur != next_cursor => {
                                next_cursor = cur;
                            }
                            _ => {
                                return Ok((older, None));
                            }
                        }
                    }
                    Ok((older, Some(next_cursor)))
                },
                move |app, r| {
                    let mut added = false;
                    match r {
                        Ok((older, remaining)) => {
                            if !older.is_empty() {
                                app.store.prepend_messages(&sid, older, remaining);
                                added = true;
                            } else {
                                app.store.message_cursor.insert(sid.clone(), remaining);
                            }
                        }
                        Err(e) => app.toast_error(&e),
                    }
                    let rebuilt = if added && app.session_id() == Some(sid.as_str()) {
                        Some(
                            app.store
                                .messages(&sid)
                                .iter()
                                .rev()
                                .filter(|m| m.kind == "user")
                                .map(|m| {
                                    Opt::new(m.text_str().replace('\n', " "), m.id.clone())
                                        .foot(locale::time(m.time.created))
                                })
                                .collect::<Vec<_>>(),
                        )
                    } else {
                        None
                    };
                    if let Some(d) = app.dialogs.last_mut()
                        && d.purpose == "timeline"
                        && let Some(sel) = d.sel()
                    {
                        let keep_value = sel.selected_value();
                        sel.empty = None;
                        sel.no_match = None;
                        sel.footer_text = None;
                        if let Some(new_opts) = rebuilt {
                            sel.options = new_opts;
                            if let Some(val) = keep_value
                                && let Some(pos) = sel
                                    .visible()
                                    .iter()
                                    .position(|i| sel.options[*i].value == val)
                            {
                                sel.selected = pos;
                            }
                        }
                        app.dirty = true;
                    }
                },
            );
        }
    }

    pub fn open_fork(&mut self, message: Option<String>) {
        let Some(sid) = self.session_id().map(|s| s.to_string()) else {
            return;
        };
        if let Some(m) = message {
            self.fork(&sid, Some(m));
            return;
        }
        let mut opts = vec![Opt::new("Full session", "full")];
        opts.extend(
            self.store
                .messages(&sid)
                .iter()
                .rev()
                .filter(|m| m.kind == "user")
                .map(|m| {
                    Opt::new(m.text_str().replace('\n', " "), m.id.clone())
                        .foot(locale::time(m.time.created))
                }),
        );
        self.open_dialog(Dialog::select(
            "fork",
            Select::new("Fork session", opts),
            Size::Large,
        ));
    }

    pub fn fork(&mut self, sid: &str, before: Option<String>) {
        // The pending view (`DialogFork`): the "Fork session" header and a spinner at the list inset.
        let spin = if self.config.animations() {
            format!("{} Forking session…", crate::ui::text::SPINNER_GLYPH)
        } else {
            "⋯ Forking session…".to_string()
        };
        let muted = self.theme().text.muted;
        let mut td = TextDialog::new(
            "Fork session",
            vec![crate::ui::text::SLine::new(vec![crate::ui::text::seg(
                spin,
                crate::ui::text::fg(muted),
            )])],
        );
        td.inset = Some(crate::ui::dialog::DIALOG_LIST_INSET);
        let mut d = Dialog::text("fork-pending", td);
        d.size = Size::Large;
        self.dialogs.clear();
        self.open_dialog(d);
        let message = before.as_ref().and_then(|b| {
            self.store
                .messages(sid)
                .iter()
                .find(|m| &m.id == b && m.kind == "user")
                .cloned()
        });
        let sid = sid.to_string();
        match message {
            // `restorePrompt(message, { allowMissing: false })`: a fork without its prompt is not what was asked for.
            Some(message) => self.restore_prompt(&message, false, move |app, r| match r {
                Ok(prompt) => app.fork_with(&sid, before, Some(prompt)),
                Err(e) => {
                    app.toast(Toast::new("error", crate::api::error_message(&e)).duration(5000));
                    app.dialogs.clear();
                }
            }),
            None => self.fork_with(&sid, before, None),
        }
    }

    fn fork_with(
        &mut self,
        sid: &str,
        before: Option<String>,
        prompt: Option<crate::state::PromptInfo>,
    ) {
        let c = self.client.clone();
        let s = sid.to_string();
        self.spawn(
            async move { c.session_fork(&s, before.as_deref()).await },
            move |app, r| {
                let info = match r {
                    Ok(info) => info,
                    Err(e) => {
                        app.toast(
                            Toast::new("error", crate::api::error_message(&e)).duration(5000),
                        );
                        app.dialogs.clear();
                        return;
                    }
                };
                let id = info.id.clone();
                app.store.remember(info);
                app.navigate(Route::Session(id));
                if let Some(p) = prompt {
                    app.history.reset();
                    app.editor.set(&p);
                }
                app.dialogs.clear();
                app.toast(Toast::new("success", "Forked session").duration(4000));
            },
        );
    }

    pub(super) fn open_queued(&mut self) {
        let opts: Vec<Opt> = self
            .queued_prompts()
            .iter()
            .map(|i| {
                Opt::new(
                    i.payload
                        .get("text")
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .replace('\n', " "),
                    i.id.clone(),
                )
            })
            .collect();
        let mut s = Select::new("Queued prompts", opts);
        s.actions = vec![
            Action::new("queued_prompt.undo", "undo"),
            Action::new("queued_prompt.delete", "delete"),
        ];
        self.open_dialog(Dialog::select("queued", s, Size::Medium));
    }

    pub(super) fn open_stash(&mut self) {
        let now = locale::now_ms();
        let opts: Vec<Opt> = self
            .stash
            .entries
            .iter()
            .enumerate()
            .rev()
            .map(|(i, e)| {
                let first = e
                    .prompt
                    .text
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let diff = (now - e.timestamp) / 1000;
                let when = if diff < 60 {
                    "just now".to_string()
                } else if diff < 3600 {
                    format!("{}m ago", diff / 60)
                } else if diff < 86400 {
                    format!("{}h ago", diff / 3600)
                } else if diff < 86400 * 7 {
                    format!("{}d ago", diff / 86400)
                } else {
                    locale::datetime(e.timestamp)
                };
                let lines = e.prompt.text.lines().count();
                let mut o = Opt::new(locale::truncate(&first, 50), i.to_string()).desc(when);
                if lines > 1 {
                    o.footer = Some(format!("~{lines} lines"));
                }
                o
            })
            .collect();
        let mut s = Select::new("Stash", opts);
        s.actions = vec![Action::new("stash.delete", "delete")];
        self.open_dialog(Dialog::select("stash", s, Size::Medium));
    }

    pub(super) fn open_mcp_dialog(&mut self) {
        self.open_mcp_dialog_at(None);
    }

    /// `DialogMcp`, with `initialServer` focused (`focusTarget`).
    pub(crate) fn open_mcp_dialog_at(&mut self, focus: Option<&str>) {
        let mut servers = self.loc().and_then(|l| l.mcp.clone()).unwrap_or_default();
        servers.sort_by(|a, b| a.name.cmp(&b.name));
        let t = self.theme().clone();
        let opts: Vec<Opt> = servers
            .iter()
            .map(|s| {
                let (footer, color) = match s.status.status.as_str() {
                    "pending" | "loading" => ("Connecting …", t.text.muted),
                    "connected" => ("Connected ✓", t.text.feedback.success.base),
                    "failed" => ("Failed !", t.text.feedback.error.base),
                    "needs_auth" => ("Sign in required →", t.text.feedback.warning.base),
                    _ => ("Disabled ○", t.text.muted),
                };
                let mut o = Opt::new(s.name.clone(), s.name.clone()).foot(footer);
                o.footer_color = Some(color);
                o
            })
            .collect();
        let mut sel = Select::new("MCP servers", opts);
        sel.search_in_title = true;
        sel.actions = vec![Action::new("dialog.mcp.toggle", "toggle")];
        if let Some(name) = focus
            && let Some(i) = sel
                .visible()
                .iter()
                .position(|i| sel.options[*i].value == name)
        {
            sel.selected = i;
            sel.center = true;
        }
        self.open_dialog(Dialog::select("mcp", sel, Size::Medium));
    }

    pub(super) fn open_status(&mut self) {
        let t = self.theme().clone();
        let servers = self.loc().and_then(|l| l.mcp.clone()).unwrap_or_default();
        let mut lines = Vec::new();
        use crate::ui::text::{SLine, Seg, bold, fg, seg};
        if servers.is_empty() {
            lines.push(SLine::new(vec![seg("No MCP servers", fg(t.text.base))]));
        } else {
            lines.push(SLine::new(vec![seg(
                format!(
                    "{} MCP server{}",
                    servers.len(),
                    if servers.len() == 1 { "" } else { "s" }
                ),
                fg(t.text.base),
            )]));
            for s in &servers {
                let (c, text) = match s.status.status.as_str() {
                    "connected" => (t.text.feedback.success.base, "Connected".to_string()),
                    "failed" => (
                        t.text.feedback.error.base,
                        s.status.error.clone().unwrap_or_default(),
                    ),
                    "disabled" => (t.text.muted, "Disabled in configuration".to_string()),
                    "needs_auth" => (
                        t.text.feedback.warning.base,
                        format!(
                            "Needs authentication: {}",
                            s.status.error.clone().unwrap_or_default()
                        ),
                    ),
                    other => (t.text.muted, other.to_string()),
                };
                lines.push(SLine::new(vec![
                    seg("• ", fg(c)),
                    Seg::new(s.name.clone(), bold(fg(t.text.base))),
                    seg(format!(" {text}"), fg(t.text.muted)),
                ]));
            }
        }
        self.open_dialog(Dialog::text("text", TextDialog::new("Status", lines)));
    }

    /// `DialogDebug` rows: (label, value).
    pub fn debug_entries(&self) -> Vec<(&'static str, String)> {
        let model = self
            .current_model()
            .map(|m| format!("{}/{}", m.provider_id, m.id));
        vec![
            (
                "Version",
                format!("{} ({})", self.opts.version, self.opts.channel),
            ),
            ("Date", locale::iso(locale::now_ms())),
            ("OS", crate::util::system::describe_os()),
            ("Terminal", crate::util::system::describe_terminal()),
            (
                "Session ID",
                self.session_id()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "n/a".into()),
            ),
            ("Model", model.unwrap_or_else(|| "n/a".into())),
        ]
    }

    pub fn open_debug(&mut self) {
        let entries = self.debug_entries();
        let text: String = entries
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut d = Dialog::text("debug", debug_dialog(self, &entries, false));
        d.size = Size::Large;
        d.data = json!({ "text": text, "entries": entries.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>() });
        self.open_dialog(d);
    }
}
