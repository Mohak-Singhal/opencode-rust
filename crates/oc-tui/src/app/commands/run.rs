//! Command execution: `run_command` dispatch by command id.

use super::{last_assistant_text, open_url};
use crate::app::{App, Route, Toast};
use crate::ui::dialog::{Body, Dialog, Opt, PromptDialog, Select, Size};
use crate::util::locale;
use serde_json::json;

impl App {
    /// Run a command by id. Returns false when it did not handle the request.
    pub fn run_command(&mut self, id: &str, args: Option<String>) -> bool {
        let sid = self.session_id().map(|s| s.to_string());
        match id {
            "command.palette.show" => self.open_palette(),
            "session.list" => self.open_session_list(),
            "session.new" | "session.clear" => {
                if id == "session.clear"
                    && let Some(s) = &sid
                {
                    let root = self.store.root(s);
                    self.close_tab(&root);
                }
                self.dialogs.clear();
                self.navigate(Route::Home);
            }
            "open.menu" => self.open_open_dialog(),
            id if id.starts_with("model.")
                || id.starts_with("agent.")
                || id.starts_with("variant.")
                || id.starts_with("speed.") =>
            {
                if let Some(handled) = self.run_model_command(id) {
                    return handled;
                }
            }
            "mcp.list" => self.open_mcp_dialog(),
            "usage.show" => self.open_usage(),
            "provider.connect" => self.open_integrations(true, None, false),
            "opencode.settings" => self.open_settings(None),
            "opencode.status" => self.open_status(),
            "opencode.update" => self.open_update(false),
            super::super::update::NOTIFICATION_CLICK => self.update_notification_click(),
            "opencode.debug" => self.open_debug(),
            "server.pair" | "location.reload" if id == "location.reload" => {
                self.toast(Toast::new("info", "Reloading configuration…").duration(30000));
                let c = self.client.clone();
                self.call(async move { c.location_reload().await }, |app, _| {
                    app.toast(Toast::new("success", "Configuration reloaded"));
                });
            }
            "server.pair" => self.open_pair(),
            "service.restart" => {
                let Some(service) = self.opts.service.clone() else {
                    return false;
                };
                self.dialogs.clear();
                self.toast(Toast::new("info", "Restarting service…").duration(30000));
                // Resolves once the replacement service is healthy; the event stream
                // reattaches through the reconnect loop.
                let c = self.client.clone();
                self.call(
                    async move {
                        let endpoint = (service.restart)().await?;
                        c.set_endpoint(&endpoint);
                        Ok(())
                    },
                    |app, _| app.toast(Toast::new("success", "Service restarted")),
                );
            }
            "theme.switch" => self.open_theme_dialog(),
            "theme.switch_mode" => {
                let other = self.themes.effective_mode().other();
                if !self.themes.supports(other) {
                    return false;
                }
                self.themes.lock = Some(other);
                self.themes.set_mode(other);
                self.config.set("theme.mode", Some(json!(other.as_str())));
                self.reload_theme();
            }
            "theme.mode.lock" => {
                if self.themes.lock.is_some() {
                    self.themes.lock = None;
                    self.config.set("theme.mode", Some(json!("system")));
                } else {
                    let m = self.themes.effective_mode();
                    self.themes.lock = Some(m);
                    self.config.set("theme.mode", Some(json!(m.as_str())));
                }
            }
            "help.show" => self.open_dialog(Dialog::new("help", Body::Help)),
            "docs.open" => {
                open_url("https://opencode.ai/docs");
                self.dialogs.clear();
            }
            "app.exit" => self.quit = true,
            "app.console" | "app.debug" => {}
            "terminal.suspend" => {
                #[cfg(unix)]
                {
                    self.suspend_requested = true;
                }
            }
            "terminal.title.toggle" => {
                let v = !self.config.terminal_title();
                self.config.set("terminal.title", Some(json!(v)));
            }
            "app.toggle.animations" => {
                let v = !self.config.animations();
                self.config.set("animations", Some(json!(v)));
            }
            "app.toggle.file_context" => {
                let v = !self.config.prompt_editor();
                self.config.set("prompt.editor", Some(json!(v)));
            }
            "app.toggle.diffwrap" => {
                let v = if self.config.diffs_wrap() == "none" {
                    "word"
                } else {
                    "none"
                };
                self.config.set("diffs.wrap", Some(json!(v)));
            }
            "app.toggle.paste_summary" => {
                let v = if self.config.prompt_paste() == "full" {
                    "compact"
                } else {
                    "full"
                };
                self.config.set("prompt.paste", Some(json!(v)));
            }
            "session.tab.close" => {
                if let Some(s) = sid {
                    let root = self.store.root(&s);
                    self.close_tab(&root);
                }
            }
            "session.tab.reopen" => {
                if let Some(t) = self.closed_tabs.pop() {
                    self.navigate(Route::Session(t));
                }
            }
            "session.tab.next" | "session.tab.previous" => {
                if self.tabs.is_empty() {
                    return false;
                }
                let cur = sid.map(|s| self.store.root(&s));
                let i = cur.and_then(|c| self.tabs.iter().position(|t| *t == c));
                let n = self.tabs.len() as isize;
                let next = match i {
                    Some(i) => {
                        (((i as isize) + if id.ends_with("next") { 1 } else { -1 }) % n + n) % n
                    }
                    None => 0,
                };
                let t = self.tabs[next as usize].clone();
                self.navigate(Route::Session(t));
            }
            _ if id.starts_with("session.tab.select.") => {
                let n: usize = id
                    .rsplit('.')
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(1);
                match self.tabs.get(n - 1).cloned() {
                    Some(t) => self.navigate(Route::Session(t)),
                    None => return false,
                }
            }
            _ if id.starts_with("session.quick_switch.") => {
                let n: usize = id
                    .rsplit('.')
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(1);
                let slots: Vec<String> = self
                    .pins
                    .pinned
                    .iter()
                    .filter(|p| {
                        self.store
                            .sessions
                            .get(*p)
                            .is_some_and(|s| s.parent_id.is_none())
                    })
                    .take(9)
                    .cloned()
                    .collect();
                match slots.get(n - 1).cloned() {
                    Some(t) => self.navigate(Route::Session(t)),
                    None => return false,
                }
            }
            "session.rename" => {
                let Some(s) = sid else { return false };
                match args.as_deref().map(|a| a.trim()) {
                    Some(t) if !t.is_empty() => self.rename(&s, t),
                    Some(_) => self.generate_title(&s),
                    None => {
                        let title = self
                            .session()
                            .map(|x| x.display_title())
                            .unwrap_or_default();
                        let mut d = Dialog::new(
                            "rename",
                            Body::Prompt(PromptDialog::new(
                                "Rename session",
                                "Session title",
                                &title,
                            )),
                        );
                        d.data = json!(s);
                        self.open_dialog(d);
                    }
                }
            }
            "session.timeline" => self.open_timeline(),
            "session.fork" => self.open_fork(None),
            "session.compact" => {
                let Some(s) = sid else { return false };
                let mid = crate::util::message_id();
                let c = self.client.clone();
                let model = self.current_model();
                self.call(
                    async move {
                        if let Some(m) = model {
                            c.switch_model(&s, &m).await?;
                        }
                        c.compact(&s, &mid).await
                    },
                    |app, item| {
                        app.store.admit_local(item);
                        app.dirty = true;
                    },
                );
            }
            "session.undo" => self.undo(),
            "session.redo" => {
                let Some(s) = sid else { return false };
                if self.session().is_none_or(|x| x.revert.is_none()) {
                    return false;
                }
                let c = self.client.clone();
                self.call(async move { c.revert_clear(&s).await }, |_, _| {});
            }
            "session.toggle.thinking" => {
                let v = if self.config.thinking() == "show" {
                    "hide"
                } else {
                    "show"
                };
                self.config.set("session.thinking", Some(json!(v)));
            }
            "session.toggle.scrollbar" => {
                let v = !self.config.session_scrollbar();
                self.config.set("session.scrollbar", Some(json!(v)));
            }
            "session.toggle.exploration_grouping" => {
                let v = if self.config.grouping() == "none" {
                    "auto"
                } else {
                    "none"
                };
                self.config.set("session.grouping", Some(json!(v)));
            }
            "session.verbosity.cycle" => {
                let v = match self.config.verbosity() {
                    "low" => "medium",
                    "medium" => "high",
                    _ => "low",
                };
                self.config.set("session.verbosity", Some(json!(v)));
            }
            "messages.copy" => {
                let Some(s) = sid else { return false };
                self.dialogs.clear();
                match last_assistant_text(
                    self.store.messages(&s),
                    self.session()
                        .and_then(|x| x.revert.as_ref())
                        .map(|r| r.message_id.as_str()),
                ) {
                    None => self.toast(Toast::new("error", "No assistant messages found")),
                    Some(t) if t.is_empty() => self.toast(Toast::new(
                        "error",
                        "No text content found in last assistant message",
                    )),
                    Some(t) => {
                        crate::clipboard::write(&t);
                        self.toast(Toast::new("success", "Message copied to clipboard!"));
                    }
                }
            }
            "session.copy.id" => {
                let Some(s) = sid else { return false };
                self.dialogs.clear();
                crate::clipboard::write(&s);
                self.toast(Toast::new("success", "Session ID copied to clipboard!"));
            }
            "session.copy" => {
                let Some(s) = sid else { return false };
                let text = self.transcript_markdown(&s, true, true);
                crate::clipboard::write(&text);
                self.toast(Toast::new(
                    "success",
                    "Session transcript copied to clipboard!",
                ));
            }
            "session.export" => {
                if sid.is_none() {
                    return false;
                }
                self.open_dialog(Dialog::new(
                    "export",
                    Body::Export(crate::ui::dialog::ExportOptions::default()),
                ));
            }
            "session.background" => {
                let Some(s) = sid else { return false };
                if !self.running() || self.autocomplete.is_some() {
                    return false;
                }
                let c = self.client.clone();
                self.call(async move { c.background(&s).await }, |_, _| {});
            }
            "session.child.first" => {
                if sid.is_none() {
                    return false;
                }
                match args.as_deref() {
                    Some(tab @ ("shell" | "subagents" | "scripts")) => self.open_composer_tab(tab),
                    _ => self.toggle_composer(),
                }
            }
            "session.queued_prompts" => self.open_queued(),
            "session.parent" => {
                let Some(p) = self.session().and_then(|s| s.parent_id.clone()) else {
                    return false;
                };
                self.navigate(Route::Session(p));
            }
            "session.page.up"
            | "session.page.down"
            | "session.half.page.up"
            | "session.half.page.down"
            | "session.line.up"
            | "session.line.down"
            | "session.first"
            | "session.last" => {
                if sid.is_none() {
                    return false;
                }
                let h = self.transcript_rect.height.max(1) as usize;
                let amount = match id {
                    "session.page.up" | "session.page.down" => h / 2,
                    "session.half.page.up" | "session.half.page.down" => h / 4,
                    "session.first" | "session.last" => usize::MAX / 4,
                    _ => 1,
                };
                if id == "session.first"
                    && let Some(s) = sid.clone()
                {
                    self.fetch_older(&s);
                }
                let up = id.ends_with("up") || id == "session.first";
                self.scroll(up, amount.max(1));
            }
            "session.messages_last_user"
            | "session.message.next"
            | "session.message.previous"
            | "session.message.user.next"
            | "session.message.user.previous" => {
                if sid.is_none() {
                    return false;
                }
                self.navigate_message(id);
            }
            "session.interrupt" => return self.interrupt_key(),
            "pane.focus.left" | "pane.focus.right" => {
                let panel = self.active_panel().is_some();
                if (self.terminal_visible().is_none() && !panel) || !self.dialogs.is_empty() {
                    return false;
                }
                // A full-screen panel has no session pane beside it to focus.
                if id == "pane.focus.left" && self.panel_fullscreen() {
                    return false;
                }
                self.right_focus = id == "pane.focus.right";
                if panel {
                    self.dirty = true;
                    return true;
                }
                if self.right_focus
                    && let Some(p) = self.terminal_visible()
                    && let Some(st) = self.terminal_states.get_mut(&p)
                {
                    st.interact();
                }
            }
            "terminal.toggle" => {
                let Some(s) = sid else { return false };
                if self.active_panel().is_some() && self.terminal_visible().is_some() {
                    self.close_panel();
                }
                if self.terminal_visible().is_some() && self.active_panel().is_none() {
                    self.terminal_open = false;
                    self.right_focus = false;
                } else {
                    self.terminal_open = true;
                    let (list, selected) = self.session_terminals(&s);
                    match selected.or_else(|| {
                        list.first().and_then(|t| {
                            t.get("id").and_then(|x| x.as_str()).map(|x| x.to_string())
                        })
                    }) {
                        Some(p) => self.select_terminal(&s, Some(&p)),
                        None => self.new_terminal(&s),
                    }
                }
            }
            "terminal.close" => {
                let Some(s) = sid else { return false };
                if self.terminal_visible().is_none() {
                    return false;
                }
                self.select_terminal(&s, None);
            }
            "terminal.select" => {
                let Some(s) = sid else { return false };
                if self.panel_fullscreen() {
                    self.close_panel();
                }
                let (list, selected) = self.session_terminals(&s);
                let mut opts: Vec<Opt> = list
                    .iter()
                    .filter_map(|t| {
                        let id = t.get("id")?.as_str()?.to_string();
                        let title = t
                            .get("foregroundProcess")
                            .and_then(|x| x.as_str())
                            .or(t.get("title").and_then(|x| x.as_str()))
                            .unwrap_or("Terminal")
                            .to_string();
                        Some(Opt::new(title, id))
                    })
                    .collect();
                opts.push(Opt::new("+ New terminal", "new"));
                let mut sel = Select::new("Terminals", opts);
                sel.render_filter = false;
                sel.current = selected;
                self.open_dialog(Dialog::select("terminal", sel, Size::Medium));
            }
            "session.terminal" => {
                let Some(s) = sid else { return false };
                self.terminal_open = true;
                self.new_terminal(&s);
            }
            "session.sidebar.toggle" => {
                let Some(s) = sid else { return false };
                self.terminal_open = false;
                self.right_focus = false;
                let visible = self.sidebar_visible() && self.active_panel().is_none();
                if !visible && self.active_panel().is_some() {
                    self.close_panel();
                }
                self.view(&s).sidebar_open = Some(!visible);
                self.config.set(
                    "session.sidebar",
                    Some(json!(if visible { "hide" } else { "auto" })),
                );
            }
            "session.aside" => {
                let Some(s) = sid else {
                    self.toast(Toast::new("warning", "Open a session first"));
                    return true;
                };
                match args.filter(|a| !a.trim().is_empty()) {
                    Some(q) => self.side_question(&s, &q),
                    None => {
                        let mut d = Dialog::new(
                            "btw",
                            Body::Prompt(PromptDialog::new("/btw", "Ask anything", "")),
                        );
                        d.data = json!(s);
                        self.open_dialog(d);
                    }
                }
            }
            "session.cd" => self.change_directory(args.unwrap_or_default()),
            "plugins.list" => self.open_plugins(),
            "diff.open" => self.open_diff(),
            "stats.open" => self.open_stats(),
            "session.move" => self.open_worktrees_dialog(),
            "prompt.images.view" => return self.view_prompt_images(),
            "prompt.skills" => {
                let skills = self
                    .loc()
                    .and_then(|l| l.skills.clone())
                    .unwrap_or_default();
                let longest = skills.iter().map(|s| s.name.len()).max().unwrap_or(0);
                let opts: Vec<Opt> = skills
                    .iter()
                    .map(|s| {
                        Opt::new(format!("{:<longest$}", s.name), s.id.clone())
                            .desc(locale::collapse_ws(s.description.as_deref().unwrap_or("")))
                    })
                    .collect();
                let mut sel = Select::new("Skills", opts);
                sel.empty = Some("No skills available".into());
                sel.no_match = Some("No skills found".into());
                self.open_dialog(Dialog::select("skill", sel, Size::Large));
            }
            "prompt.stash" => {
                if self.editor.is_empty() {
                    return false;
                }
                self.stash.push(self.editor.info());
                self.history.reset();
                self.editor.clear();
            }
            "prompt.stash.pop" => match self.stash.pop() {
                Some(p) => {
                    self.history.reset();
                    self.editor.set(&p);
                }
                None => return false,
            },
            "prompt.stash.list" => self.open_stash(),
            "prompt.editor" => self.open_external_editor(),
            "prompt.clear" => {
                if self.editor.is_empty() {
                    return false;
                }
                let info = self.editor.info();
                if info.text.trim().chars().count() >= 20
                    || !info.pasted.is_empty()
                    || !info.files.is_empty()
                    || !info.agents.is_empty()
                {
                    self.history.append(info);
                }
                self.history.reset();
                self.editor.clear();
                self.autocomplete = None;
            }
            "prompt.submit" => {
                self.submit("steer");
                self.dialogs.clear();
            }
            "prompt.queue" => self.submit("queue"),
            "prompt.paste" => self.paste_clipboard(),
            _ => return false,
        }
        self.dirty = true;
        true
    }
}
