//! `run_command` helpers for session commands: tabs, rename, compact, redo, copy, background, scroll, aside.

use super::super::last_assistant_text;
use crate::app::{App, Route, Toast};
use crate::ui::dialog::{Body, Dialog, PromptDialog};
use serde_json::json;

/// The 1-based slot number at the end of a command id like `session.tab.select.3`.
fn slot_number(id: &str) -> usize {
    id.rsplit('.')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(1)
}

impl App {
    /// Move to the next or previous tab; false when there are no tabs.
    pub(super) fn cycle_tab(&mut self, id: &str, sid: Option<String>) -> bool {
        if self.tabs.is_empty() {
            return false;
        }
        let cur = sid.map(|s| self.store.root(&s));
        let i = cur.and_then(|c| self.tabs.iter().position(|t| *t == c));
        let n = self.tabs.len() as isize;
        let next = match i {
            Some(i) => (((i as isize) + if id.ends_with("next") { 1 } else { -1 }) % n + n) % n,
            None => 0,
        };
        let t = self.tabs[next as usize].clone();
        self.navigate(Route::Session(t));
        true
    }

    /// `session.tab.select.N`; false when there is no Nth tab.
    pub(super) fn select_tab(&mut self, id: &str) -> bool {
        let n = slot_number(id);
        match self.tabs.get(n - 1).cloned() {
            Some(t) => self.navigate(Route::Session(t)),
            None => return false,
        }
        true
    }

    /// `session.quick_switch.N`: the Nth pinned root session; false when there is none.
    pub(super) fn quick_switch(&mut self, id: &str) -> bool {
        let n = slot_number(id);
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
        true
    }

    /// Rename to the given title, regenerate it for a blank one, or prompt for one; false without a session.
    pub(super) fn rename_command(&mut self, sid: Option<String>, args: Option<String>) -> bool {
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
                    Body::Prompt(PromptDialog::new("Rename session", "Session title", &title)),
                );
                d.data = json!(s);
                self.open_dialog(d);
            }
        }
        true
    }

    /// Compact the session, first switching it to the current model.
    pub(super) fn compact_session(&mut self, s: String) {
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

    /// Clear the session's revert; false without a session or a revert.
    pub(super) fn redo_command(&mut self, sid: Option<String>) -> bool {
        let Some(s) = sid else { return false };
        if self.session().is_none_or(|x| x.revert.is_none()) {
            return false;
        }
        let c = self.client.clone();
        self.call(async move { c.revert_clear(&s).await }, |_, _| {});
        true
    }

    /// Copy the last assistant message's text (before any revert point) to the clipboard.
    pub(super) fn copy_last_message(&mut self, s: &str) {
        self.dialogs.clear();
        match last_assistant_text(
            self.store.messages(s),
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

    /// Move the running turn to the background; false when nothing is running or autocomplete is open.
    pub(super) fn background_command(&mut self, sid: Option<String>) -> bool {
        let Some(s) = sid else { return false };
        if !self.running() || self.autocomplete.is_some() {
            return false;
        }
        let c = self.client.clone();
        self.call(async move { c.background(&s).await }, |_, _| {});
        true
    }

    /// The page, half-page, line, first and last scroll commands.
    pub(super) fn scroll_command(&mut self, id: &str, sid: Option<String>) {
        let h = self.transcript_rect.height.max(1) as usize;
        let amount = match id {
            "session.page.up" | "session.page.down" => h / 2,
            "session.half.page.up" | "session.half.page.down" => h / 4,
            "session.first" | "session.last" => usize::MAX / 4,
            _ => 1,
        };
        if id == "session.first"
            && let Some(s) = sid
        {
            self.fetch_older(&s);
        }
        let up = id.ends_with("up") || id == "session.first";
        self.scroll(up, amount.max(1));
    }

    /// `/btw`: ask the side question, or prompt for one.
    pub(super) fn aside_command(&mut self, s: String, args: Option<String>) {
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
}
