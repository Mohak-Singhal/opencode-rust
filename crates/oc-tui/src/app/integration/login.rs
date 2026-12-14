//! Login commands, the connected step, and dialog outcome routing.

use super::{Ctx, Live, PURPOSE, Step, arr, dialog_inner, s, wrapped};
use crate::app::{App, Toast};
use crate::ui::dialog::{Body, Dialog, Outcome, Size, TextDialog};
use crate::ui::text::fg;
use serde_json::{Value, json};

impl App {
    /// `CommandView`: a large dialog with the command's output in a raised band and a status line.
    fn command_view(&self, title: &str, output: &str, message: &str) -> TextDialog {
        let base = self.theme().clone();
        let t = base.dialog().clone();
        let inner = dialog_inner(self.size.0, Size::Large);
        let mut td = TextDialog::new(title, wrapped(output.trim(), inner, fg(base.text.base)));
        td.close_label = "esc close".into();
        td.band = Some(base.background.raised.high);
        td.post = wrapped(message, inner, fg(t.text.muted));
        td
    }

    pub(super) fn command_start(&mut self, ctx: Ctx, integration: Value, method: Value) {
        let title = s(&method, "label").to_string();
        let mut d = Dialog::text(PURPOSE, self.command_view(&title, "", "Starting command…"));
        d.size = Size::Large;
        let token = self.integration_show(ctx.clone(), Step::CommandStarting, d);
        let c = self.client.clone();
        let (id, mid, dir) = (
            s(&integration, "id").to_string(),
            s(&method, "id").to_string(),
            ctx.dir.clone(),
        );
        self.spawn(async move { c.integration_command_connect(&id, &mid, Some(&dir)).await }, move |app, r| {
            let open = app.integration_shown(token);
            match r {
                Ok(attempt) => {
                    if !open {
                        let c = app.client.clone();
                        let (id, aid, dir) = (s(&integration, "id").to_string(), s(&attempt, "attemptID").to_string(), ctx.dir.clone());
                        app.spawn(async move { c.integration_command_cancel(&id, &aid, Some(&dir)).await }, |_, _| {});
                        return;
                    }
                    let mut d = Dialog::text(PURPOSE, app.command_view(&title, "", "Waiting for command to finish…"));
                    d.size = Size::Large;
                    let next = app.integration_show(ctx, Step::CommandPending { integration, attempt, settled: false }, d);
                    if let Some(d) = app.top_dialog(next) {
                        d.data["title"] = json!(title);
                    }
                    app.command_poll(next, false);
                }
                Err(e) => {
                    if open {
                        app.toast(Toast::new("error", crate::api::error_message(&e)));
                        app.dialogs.clear();
                    }
                }
            }
        });
    }

    fn command_poll(&mut self, token: u64, wait: bool) {
        let Some(Live {
            ctx,
            step:
                Step::CommandPending {
                    integration,
                    attempt,
                    ..
                },
            ..
        }) = self.live(token).cloned()
        else {
            return;
        };
        let c = self.client.clone();
        let (id, aid, dir) = (
            s(&integration, "id").to_string(),
            s(&attempt, "attemptID").to_string(),
            ctx.dir.clone(),
        );
        self.spawn(
            async move {
                if wait {
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                }
                c.integration_command_status(&id, &aid, Some(&dir)).await
            },
            move |app, r| {
                if !app.integration_shown(token) {
                    return;
                }
                let status = match r {
                    Ok(v) => v,
                    Err(e) => {
                        app.settle(token);
                        app.toast(Toast::new("error", crate::api::error_message(&e)));
                        app.dialogs.clear();
                        return;
                    }
                };
                match s(&status, "status") {
                    "pending" => {
                        let title = app
                            .top_dialog(token)
                            .map(|d| s(&d.data, "title").to_string())
                            .unwrap_or_default();
                        let view = app.command_view(
                            &title,
                            s(&status, "message"),
                            "Waiting for command to finish…",
                        );
                        if let Some(td) = app.top_dialog(token).and_then(|d| d.text_body()) {
                            td.lines = view.lines;
                        }
                        app.dirty = true;
                        app.command_poll(token, true);
                    }
                    "complete" => {
                        app.settle(token);
                        app.integration_connected(ctx, integration, None);
                    }
                    other => {
                        app.settle(token);
                        let message = if other == "failed" {
                            s(&status, "message").to_string()
                        } else {
                            "Authentication expired".to_string()
                        };
                        app.toast(Toast::new("error", message));
                        app.dialogs.clear();
                    }
                }
            },
        );
    }

    // ---- connected ---------------------------------------------------------------------------

    /// `connected`: reload the location's integrations, models and providers, announce it, then
    /// continue to the provider's models (or close).
    pub(super) fn integration_connected(
        &mut self,
        ctx: Ctx,
        integration: Value,
        key_prompt: Option<u64>,
    ) {
        let c = self.client.clone();
        let dir = ctx.dir.clone();
        self.spawn(
            async move {
                let (i, m, p) = tokio::join!(
                    c.integrations(Some(&dir)),
                    c.models(Some(&dir)),
                    c.providers(Some(&dir))
                );
                Ok((i?, m?, p?))
            },
            move |app, r| {
                let (i, m, p) = match r {
                    Ok(v) => v,
                    Err(e) => {
                        if let Some(token) = key_prompt {
                            app.prompt_error(token, &crate::api::error_message(&e));
                        }
                        return;
                    }
                };
                let loc = app.store.location_mut(&ctx.dir);
                loc.integrations = Some(i);
                loc.models = Some(m);
                loc.providers = Some(p);
                app.toast(Toast::new(
                    "success",
                    format!("Connected {}", s(&integration, "name")),
                ));
                if ctx.then_models {
                    app.open_model_dialog_for_integration(s(&integration, "id").to_string());
                } else if let Some(server) = &ctx.mcp_server {
                    app.dialogs.clear();
                    app.open_mcp_dialog_at(Some(server));
                } else {
                    app.dialogs.clear();
                }
                app.integration_catalog_changed(&ctx.dir);
                app.dirty = true;
            },
        );
    }

    // ---- dialog outcomes ---------------------------------------------------------------------

    /// Outcomes of an `integration` dialog. Returns false for the generic handling (closing).
    pub fn integration_outcome(&mut self, o: &Outcome) -> bool {
        let Some(token) = self.integration_top() else {
            return false;
        };
        let Some(live) = self.live(token).cloned() else {
            return false;
        };
        match (o, &live.step) {
            (Outcome::Select(v), Step::List { .. }) => self.integration_list_selected(live.ctx, v),
            (
                Outcome::Select(v),
                Step::Manage {
                    integration,
                    methods,
                    ..
                },
            ) => self.manage_chosen(live.ctx, integration.clone(), methods.clone(), v),
            (Outcome::Moved(v), Step::Manage { .. }) => {
                if let Some(Live {
                    step:
                        Step::Manage {
                            deleting, selected, ..
                        },
                    ..
                }) = self.live(token)
                {
                    *selected = Some(v.clone());
                    *deleting = None;
                }
                self.manage_rebuild(token);
            }
            (Outcome::Action(a, v), Step::Manage { .. }) => self.manage_action(token, a, v.clone()),
            (Outcome::Select(v), Step::Methods) => {
                let data = self
                    .top_dialog(token)
                    .map(|d| d.data.clone())
                    .unwrap_or_default();
                let integration = data.get("integration").cloned().unwrap_or_default();
                let method = arr(&data, "methods").into_iter().find(|m| {
                    if v == "key" {
                        s(m, "type") == "key"
                    } else {
                        s(m, "type") != "key" && s(m, "id") == v
                    }
                });
                if let Some(m) = method {
                    self.open_method(live.ctx, integration, m);
                }
            }
            (Outcome::Submit(text), Step::Rename { .. }) => self.rename_submit(token, text),
            (Outcome::Select(v), Step::Form(_)) => self.iform_select(token, v),
            (Outcome::Submit(text), Step::Form(_)) => self.iform_submit(token, text),
            (Outcome::Submit(text), Step::Key { .. }) => self.key_submit(token, text),
            (Outcome::Submit(text), Step::OAuthCode { .. }) => self.code_submit(token, text),
            (Outcome::Key(k), Step::OAuthAuto { .. }) => self.oauth_key(token, k),
            (Outcome::Submit(text), Step::OAuthAuto { .. }) => self.paste_submit(token, text),
            (Outcome::Action(a, _), Step::OAuthAuto { .. }) if a == "dialog.integration.copy" => {
                self.oauth_key(token, "c")
            }
            (Outcome::Close | Outcome::Back, Step::Form(_)) if matches!(self.dialogs.last().map(|d| &d.body), Some(Body::Choice(c)) if c.editing) =>
            {
                // The header's `esc` while typing goes back to the answers.
                if let Some(Body::Choice(c)) = self.dialogs.last_mut().map(|d| &mut d.body) {
                    c.editing = false;
                    c.error = None;
                }
            }
            _ => return false,
        }
        self.dirty = true;
        true
    }
}
