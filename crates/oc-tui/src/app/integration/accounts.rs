//! The integration list and the account manager (switch, rename, delete).

use super::{
    Ctx, Live, PRIORITY, PURPOSE, Step, arr, connect_methods, connection_summary,
    credential_connections, listed_integrations, open_url, s, status_of,
};
use crate::app::{App, Toast};
use crate::ui::dialog::{Action, Body, Dialog, Opt, PromptDialog, Select, Size};
use crate::ui::text::{Seg, fg};
use crate::util::locale;
use serde_json::Value;

impl App {
    pub(super) fn integration_list_select(&self, ctx: &Ctx, only: Option<&str>) -> Select {
        let t = self.theme().dialog().clone();
        let options: Vec<Opt> = listed_integrations(&self.integrations_at(&ctx.dir), only)
            .into_iter()
            .map(|i| {
                let methods = connect_methods(&i);
                let credentials = credential_connections(&i);
                let id = s(&i, "id").to_string();
                let category = if PRIORITY.contains(&id.as_str()) {
                    "Popular"
                } else {
                    "Services"
                };
                let connections = arr(&i, "connections");
                let status = connections.first().and_then(status_of).is_some();
                let mut o = Opt::new(s(&i, "name"), id).cat(category);
                if methods.is_empty() {
                    o.description = Some("Environment only".into());
                }
                if status {
                    o.footer = Some("Sign in required →".into());
                    o.footer_color = Some(t.text.feedback.warning.base);
                } else {
                    o.footer = Some(connection_summary(&i)).filter(|f| !f.is_empty());
                }
                o.disabled = methods.is_empty() && credentials.is_empty();
                if !connections.is_empty() && !status {
                    o.gutter = Some(Seg::new("✓", fg(t.text.feedback.success.base)));
                }
                o
            })
            .collect();
        let mut sel = Select::new("Connect an integration", options);
        sel.search_in_title = true;
        sel.empty = Some("No integrations available".into());
        sel.no_match = Some("No integrations found".into());
        sel
    }

    pub(super) fn integration_list_selected(&mut self, ctx: Ctx, id: &str) {
        let Some(integration) = self
            .integrations_at(&ctx.dir)
            .into_iter()
            .find(|i| s(i, "id") == id)
        else {
            return;
        };
        let methods = connect_methods(&integration);
        if !credential_connections(&integration).is_empty() {
            self.manage_connections(ctx, integration, methods);
        } else {
            self.select_method(ctx, integration, methods);
        }
    }

    // ---- the account manager -------------------------------------------------------

    pub(super) fn manage_select(
        &self,
        ctx: &Ctx,
        integration: &Value,
        methods: &[Value],
        deleting: Option<&str>,
        selected: Option<&str>,
    ) -> Select {
        let t = self.theme().dialog().clone();
        let current = self.integration_current(ctx, integration);
        let mut credentials = credential_connections(&current);
        let active = credentials.first().map(|c| s(c, "id").to_string());
        credentials.sort_by(|a, b| {
            locale::compare(s(a, "label"), s(b, "label"))
                .then(locale::compare(s(a, "id"), s(b, "id")))
        });
        let mut options = Vec::new();
        if !methods.is_empty() {
            options.push(Opt::new("Add account", "add"));
        }
        for c in &credentials {
            let id = s(c, "id");
            let confirming = deleting == Some(id);
            let title = if confirming {
                format!(
                    "Press {} again to confirm",
                    self.keybinds.shortcut("dialog.integration.delete")
                )
            } else {
                s(c, "label").to_string()
            };
            let mut o = Opt::new(title, id).cat("Connected accounts");
            if status_of(c).is_some() {
                o.footer = Some("Sign in required →".into());
                o.footer_color = Some(t.text.feedback.warning.base);
            }
            if confirming {
                o.bg = Some(t.background.action.destructive.focused);
                o.fg = Some(t.text.action.destructive.focused);
            }
            options.push(o);
        }
        let mut sel = Select::new(s(&current, "name"), options);
        sel.current = active;
        sel.focus_current = false;
        let account = selected.is_some_and(|v| v != "add");
        let mut rename = Action::new("dialog.integration.rename", "rename").hidden(!account);
        rename.disabled = !account;
        let mut delete = Action::new("dialog.integration.delete", "delete").hidden(!account);
        delete.disabled = !account;
        sel.actions = vec![rename, delete];
        sel
    }

    pub(super) fn manage_connections(&mut self, ctx: Ctx, integration: Value, methods: Vec<Value>) {
        let selected = if !methods.is_empty() {
            Some("add".to_string())
        } else {
            credential_connections(&integration)
                .first()
                .map(|c| s(c, "id").to_string())
        };
        let sel = self.manage_select(&ctx, &integration, &methods, None, selected.as_deref());
        self.integration_show(
            ctx,
            Step::Manage {
                integration,
                methods,
                deleting: None,
                selected,
            },
            Dialog::select(PURPOSE, sel, Size::Medium),
        );
    }

    pub(super) fn manage_rebuild(&mut self, token: u64) {
        let Some(Live {
            ctx,
            step:
                Step::Manage {
                    integration,
                    methods,
                    deleting,
                    selected,
                },
            ..
        }) = self.live(token).cloned()
        else {
            return;
        };
        let fresh = self.manage_select(
            &ctx,
            &integration,
            &methods,
            deleting.as_deref(),
            selected.as_deref(),
        );
        self.integration_refresh_select(token, fresh);
    }

    pub(super) fn manage_chosen(
        &mut self,
        ctx: Ctx,
        integration: Value,
        methods: Vec<Value>,
        value: &str,
    ) {
        let current = self.integration_current(&ctx, &integration);
        if value == "add" {
            self.select_method(ctx, current, methods);
            return;
        }
        let credentials = credential_connections(&current);
        let Some(c) = credentials.iter().find(|c| s(c, "id") == value) else {
            return;
        };
        if let Some(status) = status_of(c) {
            if let Some(url) = status.get("url").and_then(|u| u.as_str()) {
                if let Err(e) = open_url(url) {
                    self.toast(Toast::new("error", e));
                }
                return;
            }
            self.select_method(ctx, current, methods);
            return;
        }
        if credentials.first().map(|c| s(c, "id")) == Some(value) {
            return;
        }
        let c = self.client.clone();
        let id = value.to_string();
        self.spawn(async move { c.credential_activate(&id).await }, |app, r| {
            if let Err(e) = r {
                app.toast_error(&e);
            }
        });
    }

    pub(super) fn manage_action(&mut self, token: u64, action: &str, value: Option<String>) {
        let Some(Live {
            ctx,
            step:
                Step::Manage {
                    integration,
                    methods,
                    deleting,
                    ..
                },
            ..
        }) = self.live(token).cloned()
        else {
            return;
        };
        let Some(value) = value.filter(|v| v != "add") else {
            return;
        };
        let current = self.integration_current(&ctx, &integration);
        match action {
            "dialog.integration.rename" => {
                let label = credential_connections(&current)
                    .iter()
                    .find(|c| s(c, "id") == value)
                    .map(|c| s(c, "label").to_string())
                    .unwrap_or_default();
                let d = Dialog::new(
                    PURPOSE,
                    Body::Prompt(PromptDialog::new("Rename account", "Account name", &label)),
                );
                self.integration_show(
                    ctx,
                    Step::Rename {
                        integration,
                        methods,
                        credential: value,
                    },
                    d,
                );
            }
            "dialog.integration.delete" => {
                if deleting.as_deref() != Some(value.as_str()) {
                    if let Some(Live {
                        step: Step::Manage { deleting, .. },
                        ..
                    }) = self.live(token)
                    {
                        *deleting = Some(value);
                    }
                    self.manage_rebuild(token);
                    return;
                }
                let last = credential_connections(&current).len() == 1;
                let name = s(&integration, "name").to_string();
                let c = self.client.clone();
                self.spawn(
                    async move { c.credential_remove(&value).await },
                    move |app, r| {
                        if let Some(Live {
                            step: Step::Manage { deleting, .. },
                            ..
                        }) = app.live(token)
                        {
                            *deleting = None;
                        }
                        app.manage_rebuild(token);
                        match r {
                            Ok(()) => {
                                if last {
                                    app.toast(Toast::new(
                                        "success",
                                        format!("Disconnected {name}"),
                                    ));
                                    app.dialogs.clear();
                                }
                            }
                            Err(e) => app.toast_error(&e),
                        }
                        app.dirty = true;
                    },
                );
            }
            _ => {}
        }
    }

    pub(super) fn rename_submit(&mut self, token: u64, text: &str) {
        let Some(Live {
            ctx,
            step:
                Step::Rename {
                    integration,
                    methods,
                    credential,
                },
            ..
        }) = self.live(token).cloned()
        else {
            return;
        };
        let label = text.trim().to_string();
        if label.is_empty() {
            return;
        }
        let c = self.client.clone();
        self.spawn(
            async move { c.credential_update(&credential, &label).await },
            move |app, r| match r {
                Ok(()) => app.manage_connections(ctx, integration, methods),
                Err(e) => app.toast_error(&e),
            },
        );
    }
}
