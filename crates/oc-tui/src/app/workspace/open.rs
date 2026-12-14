//! The Open dialog (`dialog-open.tsx`): recent sessions and projects, filtering, opening and moving sessions.

use super::{OpenSessions, content_width, is_session_id, slugify, time_ago};
use crate::app::{App, Route, Toast};
use crate::ui::dialog::{Action, Body, Dialog, Opt, PromptDialog, Select, Size};
use crate::ui::text::*;
use crate::util::locale::{self, abbreviate_home, basename, width as sw};
use serde_json::{Value, json};

impl App {
    pub fn open_open_dialog(&mut self) {
        if self.dialogs.last().is_some_and(|d| d.purpose == "open") {
            return;
        }
        let mut s = Select::new("Open", vec![]);
        s.placeholder = "Search sessions and projects…".into();
        s.empty = Some("No recent sessions or projects".into());
        s.no_match = Some(format!(
            "No matches · search all sessions with {}",
            self.keybinds.shortcut("session.list")
        ));
        s.footer_text = Some((
            "Refreshing sessions and projects…".into(),
            self.theme().dialog().text.muted,
        ));
        self.open_dialog(Dialog::select("open", s, Size::Large));
        self.open_sessions = OpenSessions::default();
        self.refresh_open_options(vec![]);
        // `recent`: the newest top-level, unarchived sessions of every location.
        let c = self.client.clone();
        self.spawn(
            async move {
                c.session_list(&[
                    ("limit", "50".into()),
                    ("order", "desc".into()),
                    ("parentID", "null".into()),
                    ("archived", "false".into()),
                ])
                .await
            },
            |app, r| {
                let Ok(page) = r else { return };
                if !app.dialogs.iter().any(|d| d.purpose == "open") {
                    return;
                }
                app.open_sessions.recent = page.data;
                app.refresh_open_menu();
                app.dirty = true;
            },
        );
        let c = self.client.clone();
        self.spawn(async move { c.projects().await }, |app, r| {
            match r {
                // Archived projects stay out of the project list.
                Ok(p) => {
                    app.remember_project_names(&p);
                    app.refresh_open_options(
                        p.into_iter()
                            .filter(|p| p.pointer("/time/archived").is_none_or(|a| a.is_null()))
                            .collect(),
                    )
                }
                Err(_) => {
                    if let Some(sel) = app
                        .dialogs
                        .last_mut()
                        .filter(|d| d.purpose == "open")
                        .and_then(|d| d.sel())
                    {
                        sel.footer_text = Some((
                            "Could not refresh projects.".into(),
                            app.themes.current.dialog().text.feedback.error.base,
                        ));
                    }
                }
            }
            app.dirty = true;
        });
    }

    /// Rebuild the Open dialog's options with the projects it already holds.
    pub(crate) fn refresh_open_menu(&mut self) {
        let Some(d) = self.dialogs.last().filter(|d| d.purpose == "open") else {
            return;
        };
        let projects = d.data.as_array().cloned().unwrap_or_default();
        self.refresh_open_options(projects);
    }

    /// The Open dialog's filter changed: an exact session ID is looked up (`session.get`), so a child or archived
    /// session can be opened by it.
    pub(crate) fn open_filter_changed(&mut self, filter: &str) {
        let value = filter.trim().to_string();
        self.open_sessions.filter = value.clone();
        if self
            .open_sessions
            .matched
            .as_ref()
            .is_some_and(|m| m.id != value)
        {
            self.open_sessions.matched = None;
        }
        self.refresh_open_menu();
        if !is_session_id(&value) || self.open_sessions.matched.is_some() {
            return;
        }
        let c = self.client.clone();
        self.spawn(async move { c.session_get(&value).await }, move |app, r| {
            let Ok(session) = r else { return };
            if session.id != app.open_sessions.filter
                || !app.dialogs.iter().any(|d| d.purpose == "open")
            {
                return;
            }
            app.open_sessions.matched = Some(session);
            app.refresh_open_menu();
            app.dirty = true;
        });
    }

    pub(crate) fn refresh_open_options(&mut self, projects: Vec<Value>) {
        let t = self.theme().dialog().clone();
        let now = locale::now_ms();
        let mut opts = Vec::new();
        let current = self.session_id().map(|s| s.to_string());
        let matched = self.open_sessions.matched.clone();
        let match_id = matched.as_ref().map(|m| m.id.clone());
        let mut seen = std::collections::HashSet::new();
        let mut sessions: Vec<_> = self
            .store
            .session_list()
            .into_iter()
            .cloned()
            .chain(self.open_sessions.recent.iter().cloned())
            .chain(matched)
            .filter(|s| {
                let exact = match_id.as_deref() == Some(s.id.as_str());
                if (s.parent_id.is_some() && !exact) || seen.contains(&s.id) {
                    return false;
                }
                if s.time.archived.is_some() && !exact {
                    return false;
                }
                seen.insert(s.id.clone());
                true
            })
            .map(|s| {
                let attention = self
                    .store
                    .permissions
                    .get(&s.id)
                    .is_some_and(|p| !p.is_empty())
                    || self.store.forms.get(&s.id).is_some_and(|f| !f.is_empty());
                (attention, s)
            })
            .collect();
        sessions.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.time.updated.cmp(&a.1.time.updated)));
        // With an empty query the menu shows what is not one keystroke away (open tabs, unless a background session
        // awaits input); typing widens the pool to every session.
        let searching = !self.open_sessions.filter.is_empty();
        let candidates: Vec<_> = if searching {
            sessions
        } else {
            sessions
                .into_iter()
                .filter(|(attention, s)| {
                    !self.tabs.contains(&s.id)
                        || (*attention && current.as_deref() != Some(s.id.as_str()))
                })
                .collect()
        };
        let attention_count = candidates.iter().filter(|(a, _)| *a).count();
        let limit = if searching {
            usize::MAX
        } else {
            8.max(attention_count)
        };
        for (attention, s) in candidates.into_iter().take(limit) {
            let dir = &s.location.directory;
            let project = self
                .store
                .locations
                .get(dir)
                .and_then(|l| l.info.as_ref())
                .map(|i| basename(&i.project.canonical).to_string());
            let label = match project {
                Some(p) if p != basename(dir) => format!("{p} · {}", basename(dir)),
                Some(p) => p,
                None => basename(dir).to_string(),
            };
            let mut o = Opt::new(s.display_title(), format!("session:{}", s.id)).cat("Sessions");
            o.footer = Some(format!(
                "{} · {}",
                locale::truncate(&label, 30),
                time_ago(s.time.updated, now)
            ));
            o.search_text = Some(format!("{} {dir}", s.id));
            if attention {
                o.gutter = Some(Seg::new("!", bold(fg(t.text.feedback.warning.base))));
            } else if self.store.is_running(&s.id) {
                o.gutter = Some(seg(SPINNER_GLYPH.to_string(), fg(t.text.muted)));
            }
            opts.push(o);
        }
        let current_project = self
            .store
            .locations
            .get(&self.location_dir())
            .and_then(|l| l.info.as_ref())
            .map(|i| i.project.canonical.clone());
        let mut seen = std::collections::HashSet::new();
        for p in &projects {
            let Some(canonical) = p.get("canonical").and_then(|c| c.as_str()) else {
                continue;
            };
            if canonical == "/" || !seen.insert(canonical.to_string()) {
                continue;
            }
            let name = p
                .get("name")
                .and_then(|n| n.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| basename(canonical).to_string());
            let git = p.get("vcs").and_then(|v| v.as_str()) == Some("git");
            let width = content_width(88.min(self.size.0.saturating_sub(2)) as usize)
                .saturating_sub(sw(&name) + if git { 2 } else { 0 });
            let mut o = Opt::new(name, format!("project:{canonical}")).cat("Projects");
            o.footer = Some(format!(
                "{}{}",
                locale::truncate_file_path(&abbreviate_home(canonical), width.max(4)),
                if git { " →" } else { "" }
            ));
            o.search_text = Some(canonical.to_string());
            if current_project.as_deref() == Some(canonical) {
                o.gutter = Some(seg("●", fg(t.text.formfield.selected)));
            }
            o.details = vec![];
            opts.push(o);
        }
        if let Some(sel) = self
            .dialogs
            .last_mut()
            .filter(|d| d.purpose == "open")
            .and_then(|d| d.sel())
        {
            sel.options = opts;
            if !projects.is_empty() {
                sel.footer_text = None;
            }
            sel.actions = vec![Action::key("right")];
        }
        if let Some(d) = self.dialogs.last_mut().filter(|d| d.purpose == "open") {
            d.data = json!(projects);
        }
    }

    pub fn open_selected(&mut self, value: &str) {
        if let Some(id) = value.strip_prefix("session:") {
            self.dialogs.clear();
            self.navigate(Route::Session(id.to_string()));
        } else if let Some(dir) = value
            .strip_prefix("project:")
            .or_else(|| value.strip_prefix("worktree:"))
        {
            self.dialogs.clear();
            self.set_home_location(dir);
        }
    }

    pub fn set_home_location(&mut self, dir: &str) {
        self.opts.directory = dir.to_string();
        self.client.directory = dir.to_string();
        self.store.directory = dir.to_string();
        self.navigate(Route::Home);
        self.sync_location();
        self.dirty = true;
    }

    /// `right` on a git project in the Open dialog: show its worktrees.
    pub fn open_project_worktrees(&mut self, value: &str) {
        let Some(dir) = value.strip_prefix("project:") else {
            return;
        };
        let projects = self
            .dialogs
            .last()
            .map(|d| d.data.clone())
            .unwrap_or(Value::Null);
        let Some(project) = projects
            .as_array()
            .and_then(|a| {
                a.iter()
                    .find(|p| p.get("canonical").and_then(|c| c.as_str()) == Some(dir))
            })
            .cloned()
        else {
            return;
        };
        if project.get("vcs").and_then(|v| v.as_str()) != Some("git") {
            return;
        }
        let name = project
            .get("name")
            .and_then(|n| n.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "Project".into());
        let id = project
            .get("id")
            .and_then(|i| i.as_str())
            .unwrap_or("")
            .to_string();
        let mut s = Select::new(format!("{name} / Worktrees"), vec![]);
        s.placeholder = "Search worktrees…".into();
        s.can_back = true;
        s.empty = Some("Loading worktrees…".into());
        s.no_match = Some("No matching worktrees".into());
        s.footer_text = Some((
            "Loading worktrees…".into(),
            self.theme().dialog().text.muted,
        ));
        s.hints = vec![("new worktree".into(), "ctrl+n".into())];
        s.actions = vec![Action::key("left"), Action::key("ctrl+n")];
        let mut d = Dialog::select("open-worktrees", s, Size::Large);
        d.data = json!({ "project": project, "projects": projects, "id": id, "root": dir, "name": name });
        self.dialogs.clear();
        self.dialogs.push(d);
        let c = self.client.clone();
        let root = dir.to_string();
        let cwd = self.location_dir();
        self.spawn(async move { c.worktrees(&id).await }, move |app, r| {
            let Some(sel) = app
                .dialogs
                .last_mut()
                .filter(|d| d.purpose == "open-worktrees")
                .and_then(|d| d.sel())
            else {
                return;
            };
            sel.footer_text = None;
            match r {
                Ok(list) => {
                    let mut dirs: Vec<String> = vec![root.clone()];
                    if cwd != root {
                        dirs.push(cwd.clone());
                    }
                    for w in list {
                        if let Some(d) = w.get("directory").and_then(|d| d.as_str())
                            && !dirs.iter().any(|x| x == d)
                        {
                            dirs.push(d.to_string());
                        }
                    }
                    let width = dirs
                        .iter()
                        .map(|d| sw(&abbreviate_home(d)))
                        .max()
                        .unwrap_or(0);
                    sel.options = dirs
                        .iter()
                        .map(|d| {
                            Opt::new(basename(d).to_string(), format!("worktree:{d}"))
                                .foot(format!("{:<width$}", abbreviate_home(d)))
                        })
                        .collect();
                    sel.empty = Some("No matching worktrees".into());
                }
                Err(_) => {
                    sel.footer_text = Some((
                        "Could not refresh projects.".into(),
                        app.themes.current.dialog().text.feedback.error.base,
                    ))
                }
            }
            app.dirty = true;
        });
    }

    pub fn open_new_worktree_prompt(&mut self) {
        let data = self
            .dialogs
            .last()
            .map(|d| d.data.clone())
            .unwrap_or(Value::Null);
        let name = data
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("Project")
            .to_string();
        let mut p = PromptDialog::new(
            &format!("{name} / New worktree"),
            "Worktree name (optional)",
            "",
        );
        p.description = vec![(
            "Leave blank for a random name.".into(),
            self.theme().dialog().text.muted,
        )];
        let mut d = Dialog::new("new-worktree", Body::Prompt(p));
        d.size = Size::Large;
        d.data = data;
        self.open_dialog(d);
    }

    pub fn create_worktree(&mut self, name: &str, project: &str, then_move: bool) {
        let c = self.client.clone();
        let project = project.to_string();
        let name = if name.trim().is_empty() {
            None
        } else {
            Some(slugify(name))
        };
        if let Some(Body::Prompt(p)) = self.dialogs.last_mut().map(|d| &mut d.body) {
            p.busy = Some("Creating worktree…".into());
        }
        self.spawn(
            async move { c.worktree_create(&project, name.as_deref()).await },
            move |app, r| match r {
                Ok(info) => {
                    app.dialogs.clear();
                    if let Some(dir) = info.get("directory").and_then(|d| d.as_str()) {
                        let dir = dir.to_string();
                        if then_move && let Some(sid) = app.session_id().map(|s| s.to_string()) {
                            app.move_session(&sid, &dir);
                        } else {
                            app.set_home_location(&dir);
                        }
                    }
                }
                Err(e) => {
                    app.dialogs.clear();
                    app.toast(
                        Toast::new("error", crate::api::error_message(&e))
                            .title("Creating worktree failed"),
                    );
                }
            },
        );
    }

    pub fn move_session(&mut self, sid: &str, dir: &str) {
        let c = self.client.clone();
        let s = sid.to_string();
        let d = dir.to_string();
        self.spawn(async move { c.session_move(&s, &d).await }, |app, r| {
            if let Err(e) = r {
                app.toast(
                    Toast::new("error", crate::api::error_message(&e))
                        .title("Failed to move session"),
                );
            }
        });
    }
}
