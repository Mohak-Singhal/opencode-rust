//! Route navigation and persisted session tabs.

use super::{App, Route};
use crate::ui::prompt::Editor;
use serde_json::Value;

impl App {
    pub fn navigate(&mut self, route: Route) {
        if self.route == route {
            return;
        }
        self.pause_media_scans();
        // Save draft of the current prompt.
        let key = self.session_id().unwrap_or("").to_string();
        if !self.editor.is_empty() {
            self.drafts.insert(key, self.editor.info());
        }
        self.editor = Editor::new();
        self.history.reset();
        self.autocomplete = None;
        self.permission_ui = None;
        self.form_ui = None;
        self.interrupt = 0;
        self.route = route;
        let key = self.session_id().unwrap_or("").to_string();
        if let Some(d) = self.drafts.remove(&key) {
            self.editor.set(&d);
        }
        self.placeholder = rand::random_range(0..3);
        self.right_focus = false;
        self.composer = None;
        // A panel belongs to its session: another route closes it.
        if self
            .panel
            .as_ref()
            .is_some_and(|p| Some(p.session_id.as_str()) != self.session_id())
        {
            self.close_panel();
        }
        if let Route::Session(id) = self.route.clone() {
            self.recent_sessions.retain(|recent| recent != &id);
            self.recent_sessions.insert(0, id.clone());
            self.recent_sessions.truncate(3);
            self.retain_transcripts();
            if self.terminals_available {
                self.refresh_terminals(&id);
            }
            self.open_tab(&id);
            self.sync_session(&id);
            self.epilogue_update();
        } else {
            self.epilogue = None;
        }
        self.dirty = true;
    }

    pub fn epilogue_update(&mut self) {
        if let Some(s) = self.session() {
            let title = crate::util::locale::truncate(&s.display_title(), 50);
            self.epilogue = Some(crate::ui::view_helpers::session_epilogue(&title, &s.id));
        }
    }

    // ---- tabs --------------------------------------------------------------

    fn tabs_key(&self) -> String {
        "tabs".into()
    }

    pub fn load_tabs(&mut self) {
        let v = self.keyed.get(&self.tabs_key()).unwrap_or(Value::Null);
        let state = if self.config.tabs_scope() == "global" {
            v.get("global").cloned()
        } else {
            v.get("cwd")
                .and_then(|c| c.get(&self.opts.directory))
                .cloned()
        };
        self.tabs = state
            .and_then(|s| s.get("tabs").cloned())
            .and_then(|t| t.as_array().cloned())
            .map(|a| {
                a.iter()
                    .filter_map(|t| {
                        t.get("sessionID")
                            .and_then(|s| s.as_str())
                            .map(|s| s.to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
    }

    pub fn save_tabs(&self) {
        let tabs: Vec<Value> = self
            .tabs
            .iter()
            .map(|id| serde_json::json!({ "sessionID": id }))
            .collect();
        let global = self.config.tabs_scope() == "global";
        let dir = self.opts.directory.clone();
        self.keyed.update(&self.tabs_key(), move |v| {
            if !v.is_object() {
                *v = serde_json::json!({});
            }
            let state = serde_json::json!({ "tabs": tabs });
            if global {
                v["global"] = state;
            } else {
                if !v.get("cwd").is_some_and(|c| c.is_object()) {
                    v["cwd"] = serde_json::json!({});
                }
                v["cwd"][dir] = state;
            }
        });
    }

    /// The session the TUI starts on (`--session`) gets its tab at mount, like a session navigated to: upstream's
    /// tab effect follows the route from the start, not only its changes.
    pub fn open_initial_tab(&mut self) {
        if let Route::Session(id) = self.route.clone()
            && id != "dummy"
        {
            self.open_tab(&id);
        }
    }

    pub fn open_tab(&mut self, id: &str) {
        if !self.config.tabs_enabled() {
            return;
        }
        let root = self.store.root(id);
        if !self.tabs.contains(&root) {
            self.tabs.push(root);
            self.save_tabs();
        }
    }

    /// Keeps the transcripts of the routed session, the two sessions viewed
    /// just before it while they are short (<=100 messages), and any session
    /// asking for permission; drops every other one (upstream `retain`).
    pub fn retain_transcripts(&mut self) {
        const RETAINED: usize = 2;
        const RETAINED_MESSAGES: usize = 100;
        let viewed = match &self.route {
            Route::Session(id) => Some(id.clone()),
            _ => None,
        };
        let mut keep: std::collections::HashSet<String> = std::collections::HashSet::new();
        if let Some(id) = &viewed {
            keep.insert(id.clone());
        }
        for id in self
            .recent_sessions
            .iter()
            .filter(|id| Some(*id) != viewed.as_ref())
            .take(RETAINED)
        {
            if self.store.messages(id).len() <= RETAINED_MESSAGES {
                keep.insert(id.clone());
            }
        }
        let evict: Vec<String> = self
            .store
            .messages
            .keys()
            .filter(|id| {
                !keep.contains(*id)
                    && self
                        .store
                        .permissions
                        .get(*id)
                        .is_none_or(|pending| pending.is_empty())
            })
            .cloned()
            .collect();
        for id in evict {
            self.store.evict(&id);
        }
    }

    pub fn close_tab(&mut self, id: &str) {
        let Some(pos) = self.tabs.iter().position(|t| t == id) else {
            return;
        };
        let removed = self.tabs.remove(pos);
        self.prompt_pulses.remove(&removed);
        self.store.evict(&removed);
        self.closed_tabs.push(removed);
        // The closed stack is capped; falling out of it drops the draft.
        const CLOSED_LIMIT: usize = 25;
        while self.closed_tabs.len() > CLOSED_LIMIT {
            let dropped = self.closed_tabs.remove(0);
            for id in self.store.family_of(&dropped) {
                self.drafts.remove(&id);
            }
            self.drafts.remove(&dropped);
        }
        self.save_tabs();
        let current_root = self.session_id().map(|s| self.store.root(s));
        if current_root.as_deref() == Some(id) {
            let next = self
                .tabs
                .get(pos)
                .or_else(|| pos.checked_sub(1).and_then(|p| self.tabs.get(p)))
                .cloned();
            match next {
                Some(n) => self.navigate(Route::Session(n)),
                None => self.navigate(Route::Home),
            }
        }
    }
}
