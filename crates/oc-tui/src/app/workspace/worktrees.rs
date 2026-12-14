//! The Worktrees dialog (`dialog-workspaces.tsx`): listing, creating, resetting and removing worktrees.

use super::content_width;
use crate::app::{App, Toast};
use crate::ui::dialog::{Action, Body, Dialog, Opt, PromptDialog, Select, Size};
use crate::ui::text::*;
use crate::util::locale::abbreviate_home;
use serde_json::{Value, json};

impl App {
    pub fn open_worktrees_dialog(&mut self) {
        let Some(project) = self.project_id() else {
            self.toast(Toast::new("error", "Could not load worktrees"));
            return;
        };
        self.open_worktrees_dialog_for(project);
    }

    /// The Worktrees dialog for a project (also the missing-folder screen's "Choose directory").
    pub fn open_worktrees_dialog_for(&mut self, project: String) {
        let mut s = Select::new("Worktrees", vec![]);
        s.min_rows = Some(crate::ui::dialog::MinRows::Workspaces);
        s.flat = true;
        s.empty = Some("Loading worktrees…".into());
        s.no_match = Some("No worktrees found".into());
        let in_session = self.session_id().is_some();
        s.actions = vec![
            Action::new("dialog.move_session.move", "move").hidden(!in_session),
            Action::new("dialog.move_session.new", "new").dialog_level(),
            Action::new("dialog.move_session.delete", "delete"),
            Action::new("dialog.move_session.refresh", "refresh").dialog_level(),
        ];
        let mut d = Dialog::select("worktrees", s, Size::XLarge);
        d.data = json!({ "id": project });
        self.open_dialog(d);
        self.load_worktrees(&project);
    }

    fn load_worktrees(&mut self, project: &str) {
        let c = self.client.clone();
        let p = project.to_string();
        let cwd = self.location_dir();
        let root = self
            .store
            .locations
            .get(&cwd)
            .and_then(|l| l.info.as_ref())
            .map(|i| i.project.canonical.clone())
            .unwrap_or(cwd.clone());
        self.spawn(async move { c.worktrees(&p).await }, move |app, r| {
            let tw = content_width(116.min(app.size.0.saturating_sub(2)) as usize);
            let t = app.theme().dialog().clone();
            let Some(sel) = app
                .dialogs
                .last_mut()
                .filter(|d| d.purpose == "worktrees")
                .and_then(|d| d.sel())
            else {
                return;
            };
            match r {
                Ok(list) => {
                    let mut roots: Vec<(String, bool)> = vec![(root.clone(), false)];
                    for w in &list {
                        if let Some(d) = w.get("directory").and_then(|d| d.as_str())
                            && d != root
                        {
                            roots.push((
                                d.to_string(),
                                w.get("strategy").and_then(|s| s.as_str()).is_some(),
                            ));
                        }
                    }
                    let current = roots
                        .iter()
                        .filter(|(r, _)| cwd == *r || cwd.starts_with(&format!("{r}/")))
                        .map(|(r, _)| r.clone())
                        .max_by_key(|r| r.len());
                    roots.sort_by(|a, b| {
                        let ac = Some(&a.0) == current.as_ref();
                        let bc = Some(&b.0) == current.as_ref();
                        bc.cmp(&ac)
                            .then(a.1.cmp(&b.1))
                            .then(a.0.len().cmp(&b.0.len()))
                    });
                    let mut opts = Vec::new();
                    for (r, worktree) in &roots {
                        let is_current = Some(r) == current.as_ref();
                        let mut o = Opt::new(
                            abbreviate_home(r),
                            format!("{}{r}", if *worktree { "w:" } else { "r:" }),
                        )
                        .cat(if is_current { "Current" } else { "Other" });
                        o.title_width = Some(tw);
                        o.truncate_left = true;
                        opts.push(o);
                        if is_current && cwd != *r {
                            let rel = cwd[r.len()..].to_string();
                            let mut o = Opt::new(
                                format!("{}{rel}", abbreviate_home(r)),
                                format!("s:{cwd}"),
                            )
                            .cat("Current");
                            o.title_width = Some(tw);
                            o.truncate_left = true;
                            o.footer = Some(rel);
                            o.footer_color = Some(t.text.muted);
                            opts.push(o);
                        }
                    }
                    sel.options = opts;
                    sel.empty = Some("No worktrees available".into());
                }
                Err(e) => {
                    // `showError` (an error before any worktrees loaded): the error view's minimum is 5 rows.
                    if sel.options.is_empty() {
                        sel.min_rows = Some(crate::ui::dialog::MinRows::Fixed(5));
                    }
                    sel.empty = Some(format!(
                        "Could not load worktrees · {} · Close and reopen Worktrees to try again.",
                        crate::api::error_message(&e)
                    ));
                }
            }
            app.dirty = true;
        });
    }

    pub fn worktree_action(&mut self, id: &str, value: Option<String>) {
        let project = self
            .dialogs
            .last()
            .and_then(|d| {
                d.data
                    .get("id")
                    .and_then(|i| i.as_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_default();
        let dir = value
            .as_deref()
            .map(|v| v.get(2..).unwrap_or("").to_string());
        match id {
            "dialog.move_session.move" => {
                if let (Some(sid), Some(d)) = (self.session_id().map(|s| s.to_string()), dir) {
                    self.dialogs.clear();
                    self.move_session(&sid, &d);
                }
            }
            "dialog.move_session.new" => {
                let mut p = PromptDialog::new("Name worktree", "Worktree name", "");
                p.description = vec![];
                let mut d = Dialog::new("worktree-name", Body::Prompt(p));
                d.data = json!({ "id": project });
                self.open_dialog(d);
            }
            "dialog.move_session.refresh" => {
                let c = self.client.clone();
                let p = project.clone();
                self.call(
                    async move { c.worktree_refresh(&p).await },
                    move |app, _| app.load_worktrees(&project),
                );
            }
            "dialog.move_session.delete" => {
                let Some(v) = value else { return };
                if !v.starts_with("w:") {
                    return;
                }
                let armed = self.dialogs.last().and_then(|d| {
                    d.data
                        .get("armed")
                        .and_then(|a| a.as_str())
                        .map(|s| s.to_string())
                });
                if armed.as_deref() != Some(v.as_str()) {
                    let key = self.keybinds.shortcut(id);
                    let t = self.theme().dialog().clone();
                    if let Some(d) = self.dialogs.last_mut() {
                        d.data["armed"] = json!(v);
                        if let Some(sel) = d.sel()
                            && let Some(o) = sel.options.iter_mut().find(|o| o.value == v)
                        {
                            o.title = format!("Press {key} again to confirm");
                            o.fg = Some(t.text.action.destructive.base);
                            o.bg = Some(t.background.action.destructive.base);
                        }
                    }
                    return;
                }
                let d = v[2..].to_string();
                let c = self.client.clone();
                let p = project.clone();
                self.spawn(async move { c.worktree_remove(&p, &d, false).await }, move |app, r| match r {
                    Ok(_) => app.load_worktrees(&project),
                    Err(e) => {
                        let force = e.downcast_ref::<crate::api::ApiError>().is_some_and(|a| a.body.pointer("/data/forceRequired") == Some(&Value::Bool(true)));
                        if force {
                            let mut dlg = Dialog::new(
                                "worktree-force",
                                Body::Confirm { title: "Delete worktree?".into(), message: "This worktree has file changes. Do you want to delete it anyway?".into(), confirm: true },
                            );
                            dlg.data = json!({ "id": project, "dir": v[2..] });
                            app.open_dialog(dlg);
                        } else {
                            app.toast(Toast::new("error", crate::api::error_message(&e)).title("Failed to delete worktree"));
                        }
                    }
                });
            }
            _ => {}
        }
        self.dirty = true;
    }
}
