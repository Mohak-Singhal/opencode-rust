//! Command execution: `run_command` dispatch by command id.
//!
//! Arms that can decline a request call a helper returning `bool`: false means "not handled" and `run_command`
//! returns false without marking the frame dirty, as an inline `return false` would.

use super::open_url;
use crate::app::{App, Route, Toast};
use crate::ui::dialog::{Body, Dialog, Opt, Select, Size};
use crate::util::locale;
use serde_json::json;

mod panes;
mod session;

impl App {
    /// Run a command by id. Returns false when it did not handle the request.
    pub fn run_command(&mut self, id: &str, args: Option<String>) -> bool {
        let sid = self.session_id().map(|s| s.to_string());
        match id {
            "command.palette.show" => self.open_palette(),
            "session.list" => self.open_session_list(),
            "session.new" | "session.clear" => self.new_session_command(id, sid.as_deref()),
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
                if !self.restart_service() {
                    return false;
                }
            }
            "theme.switch" => self.open_theme_dialog(),
            "theme.switch_mode" => {
                if !self.switch_theme_mode() {
                    return false;
                }
            }
            "theme.mode.lock" => self.toggle_theme_lock(),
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
            "terminal.title.toggle"
            | "app.toggle.animations"
            | "app.toggle.file_context"
            | "app.toggle.diffwrap"
            | "app.toggle.paste_summary"
            | "session.toggle.thinking"
            | "session.toggle.scrollbar"
            | "session.toggle.exploration_grouping"
            | "session.verbosity.cycle" => self.toggle_config_command(id),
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
                if !self.cycle_tab(id, sid) {
                    return false;
                }
            }
            _ if id.starts_with("session.tab.select.") => {
                if !self.select_tab(id) {
                    return false;
                }
            }
            _ if id.starts_with("session.quick_switch.") => {
                if !self.quick_switch(id) {
                    return false;
                }
            }
            "session.rename" => {
                if !self.rename_command(sid, args) {
                    return false;
                }
            }
            "session.timeline" => self.open_timeline(),
            "session.fork" => self.open_fork(None),
            "session.compact" => {
                let Some(s) = sid else { return false };
                self.compact_session(s);
            }
            "session.undo" => self.undo(),
            "session.redo" => {
                if !self.redo_command(sid) {
                    return false;
                }
            }
            "messages.copy" => {
                let Some(s) = sid else { return false };
                self.copy_last_message(&s);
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
                if !self.background_command(sid) {
                    return false;
                }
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
                self.scroll_command(id, sid);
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
                if !self.focus_pane(id) {
                    return false;
                }
            }
            "terminal.toggle" => {
                let Some(s) = sid else { return false };
                self.toggle_terminal(&s);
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
                self.open_terminal_select(&s);
            }
            "session.terminal" => {
                let Some(s) = sid else { return false };
                self.terminal_open = true;
                self.new_terminal(&s);
            }
            "session.tabs.toggle" => {
                self.toggle_tabs();
            }
            "session.sidebar.toggle" => {
                let Some(s) = sid else { return false };
                self.toggle_sidebar(&s, args.as_deref() == Some("float"));
            }
            "session.aside" => {
                let Some(s) = sid else {
                    self.toast(Toast::new("warning", "Open a session first"));
                    return true;
                };
                self.aside_command(s, args);
            }
            "session.cd" => self.change_directory(args.unwrap_or_default()),
            "plugins.list" => self.open_plugins(),
            "diff.open" => self.open_diff(),
            "stats.open" => self.open_stats(),
            "session.move" => self.open_worktrees_dialog(),
            "automations.list" => self.open_automations_dialog(),
            "workspace.directory" => self.show_working_directory(args),
            "prompt.images.view" => return self.view_prompt_images(),
            "session.media.view" => return self.view_session_media(),
            "media.pip.toggle"
            | "media.pip.expand"
            | "media.pip.close"
            | "media.pip.move.left"
            | "media.pip.move.right"
            | "media.pip.move.up"
            | "media.pip.move.down" => {
                return self.media_pip_command(id);
            }
            "prompt.skills" => self.open_skills_dialog(),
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
                if !self.clear_prompt() {
                    return false;
                }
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

    /// `session.clear` also closes the current session's tab; both go home.
    fn new_session_command(&mut self, id: &str, sid: Option<&str>) {
        if id == "session.clear"
            && let Some(s) = sid
        {
            let root = self.store.root(s);
            self.close_tab(&root);
        }
        self.dialogs.clear();
        self.navigate(Route::Home);
    }

    /// Restart the managed service; false when there is none.
    fn restart_service(&mut self) -> bool {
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
        true
    }

    /// Lock the theme to the other mode; false when the theme lacks it.
    fn switch_theme_mode(&mut self) -> bool {
        let other = self.themes.effective_mode().other();
        if !self.themes.supports(other) {
            return false;
        }
        self.themes.lock = Some(other);
        self.themes.set_mode(other);
        self.config.set("theme.mode", Some(json!(other.as_str())));
        self.reload_theme();
        true
    }

    fn toggle_theme_lock(&mut self) {
        if self.themes.lock.is_some() {
            self.themes.lock = None;
            self.config.set("theme.mode", Some(json!("system")));
        } else {
            let m = self.themes.effective_mode();
            self.themes.lock = Some(m);
            self.config.set("theme.mode", Some(json!(m.as_str())));
        }
    }

    fn open_skills_dialog(&mut self) {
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

    /// Clear the prompt, keeping it in history when it is substantial; false when it is already empty.
    fn clear_prompt(&mut self) -> bool {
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
        true
    }

    /// The commands that flip or cycle one config setting.
    fn toggle_config_command(&mut self, id: &str) {
        match id {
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
            _ => {}
        }
    }
}
