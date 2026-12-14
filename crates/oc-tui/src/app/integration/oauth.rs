//! API keys, external credential sources, browser and device OAuth, and pasted authorization codes.

use super::{
    Ctx, Live, OAUTH_CODE, PASTE_WAITING, PURPOSE, Step, dialog_inner, open_url, s, wrap_opentui,
    wrapped,
};
use crate::app::{App, Toast};
use crate::ui::dialog::{Body, Dialog, Footer, FooterItem, PromptDialog, Size, TextDialog};
use crate::ui::text::{SLine, fg};
use serde_json::Value;

impl App {
    pub(super) fn key_prompt(
        &mut self,
        ctx: Ctx,
        integration: Value,
        method: Value,
        answer: Option<Value>,
    ) {
        let title = method
            .get("label")
            .and_then(|l| l.as_str())
            .map(|l| l.to_string())
            .unwrap_or_else(|| format!("Connect {}", s(&integration, "name")));
        let d = Dialog::new(
            PURPOSE,
            Body::Prompt(PromptDialog::new(&title, "API key", "")),
        );
        self.integration_show(
            ctx,
            Step::Key {
                integration,
                answer,
            },
            d,
        );
    }

    pub(super) fn key_submit(&mut self, token: u64, key: &str) {
        let Some(Live {
            ctx,
            step: Step::Key {
                integration,
                answer,
            },
            ..
        }) = self.live(token).cloned()
        else {
            return;
        };
        if key.is_empty() {
            return;
        }
        let c = self.client.clone();
        let (id, key, dir) = (
            s(&integration, "id").to_string(),
            key.to_string(),
            ctx.dir.clone(),
        );
        self.spawn(
            async move {
                c.integration_connect_key(&id, &key, answer, Some(&dir))
                    .await
            },
            move |app, r| match r {
                Ok(()) => app.integration_connected(ctx, integration, Some(token)),
                Err(e) => app.prompt_error(token, &crate::api::error_message(&e)),
            },
        );
    }

    /// The red line above a prompt's input (`setError`).
    pub(super) fn prompt_error(&mut self, token: u64, message: &str) {
        let t = self.theme().dialog().clone();
        let step = self.live(token).map(|l| l.step.clone());
        let description = match step {
            Some(Step::OAuthCode { attempt, .. }) => self.code_description(&attempt, Some(message)),
            Some(Step::OAuthAuto { attempt, .. }) => {
                self.paste_description(&attempt, Some(message))
            }
            _ => self.prewrap(vec![(message.to_string(), t.text.feedback.error.base)]),
        };
        if let Some(Body::Prompt(p)) = self.top_dialog(token).map(|d| &mut d.body) {
            p.description = description;
        }
        self.dirty = true;
    }

    // ---- external sources and OAuth ---------------------------------------------------------

    /// `OAuthView` in the legacy layout: the link, the instructions, the status line and the
    /// `open o  copy c` footer (empty before an attempt exists).
    fn oauth_view(&self, title: &str, attempt: Option<&Value>, message: &str) -> TextDialog {
        let t = self.theme().dialog().clone();
        let inner = dialog_inner(self.size.0, Size::Medium);
        let mut lines: Vec<SLine> = Vec::new();
        if let Some(a) = attempt {
            lines.extend(wrapped(s(a, "url"), inner, fg(t.markdown.link)));
            let instructions = s(a, "instructions");
            if !instructions.is_empty() {
                lines.push(SLine::blank());
                lines.extend(wrapped(instructions, inner, fg(t.text.muted)));
            }
            lines.push(SLine::blank());
        }
        lines.extend(wrapped(message, inner, fg(t.text.muted)));
        let mut td = TextDialog::new(title, lines);
        if attempt.is_some() {
            td.footer = Some(Footer {
                secondary: vec![FooterItem::new("open", "o"), FooterItem::new("copy", "c")],
                ..Default::default()
            });
        } else {
            td.empty_footer_gap = true;
        }
        td
    }

    pub(super) fn external_start(
        &mut self,
        ctx: Ctx,
        integration: Value,
        method: Value,
        answer: Option<Value>,
    ) {
        let d = Dialog::text(
            PURPOSE,
            self.oauth_view(s(&method, "label"), None, "Connecting…"),
        );
        self.integration_show(ctx.clone(), Step::Waiting, d);
        let c = self.client.clone();
        let (id, mid, dir) = (
            s(&integration, "id").to_string(),
            s(&method, "id").to_string(),
            ctx.dir.clone(),
        );
        self.spawn(
            async move {
                c.integration_connect_external(&id, &mid, answer, Some(&dir))
                    .await
            },
            move |app, r| match r {
                Ok(()) => app.integration_connected(ctx, integration, None),
                Err(e) => {
                    app.toast(Toast::new("error", crate::api::error_message(&e)));
                    app.dialogs.clear();
                }
            },
        );
    }

    pub(super) fn oauth_start(
        &mut self,
        ctx: Ctx,
        integration: Value,
        method: Value,
        answer: Option<Value>,
    ) {
        let title = s(&method, "label").to_string();
        let d = Dialog::text(
            PURPOSE,
            self.oauth_view(&title, None, "Starting authorization…"),
        );
        self.integration_show(ctx.clone(), Step::Waiting, d);
        let c = self.client.clone();
        let (id, mid, dir) = (
            s(&integration, "id").to_string(),
            s(&method, "id").to_string(),
            ctx.dir.clone(),
        );
        self.spawn(
            async move {
                c.integration_oauth_connect(&id, &mid, answer, Some(&dir))
                    .await
            },
            move |app, r| match r {
                Ok(attempt) => {
                    if s(&attempt, "mode") == "code" {
                        app.oauth_code(ctx, integration, title, attempt);
                    } else {
                        app.oauth_auto(ctx, integration, title, attempt);
                    }
                }
                Err(e) => {
                    app.toast(Toast::new("error", crate::api::error_message(&e)));
                    app.dialogs.clear();
                }
            },
        );
    }

    fn oauth_auto(&mut self, ctx: Ctx, integration: Value, title: String, attempt: Value) {
        let d = if attempt.get("paste").and_then(|p| p.as_bool()) == Some(true) {
            // 2.2.7 (#61706): an attempt that accepts a pasted redirect URL is a prompt; the poll keeps running.
            let mut p = PromptDialog::new(&title, "Redirect URL", "");
            p.description = self.paste_description(&attempt, None);
            p.actions = vec![("copy link".into(), "dialog.integration.copy".into())];
            Dialog::new(PURPOSE, Body::Prompt(p))
        } else {
            Dialog::text(
                PURPOSE,
                self.oauth_view(&title, Some(&attempt), "Waiting for authorization…"),
            )
        };
        let token = self.integration_show(
            ctx,
            Step::OAuthAuto {
                integration,
                attempt,
                settled: false,
            },
            d,
        );
        self.oauth_poll(token, false);
    }

    /// The paste prompt's description: the instructions, the link, the waiting note and the error, a row apart.
    fn paste_description(
        &self,
        attempt: &Value,
        error: Option<&str>,
    ) -> Vec<(String, crate::theme::Rgba)> {
        let t = self.theme().dialog();
        let mut out = vec![
            (s(attempt, "instructions").to_string(), t.text.muted),
            (String::new(), t.text.muted),
            (s(attempt, "url").to_string(), t.markdown.link),
            (String::new(), t.text.muted),
            (PASTE_WAITING.to_string(), t.text.muted),
        ];
        if let Some(e) = error {
            out.push((String::new(), t.text.muted));
            out.push((e.to_string(), t.text.feedback.error.base));
        }
        self.prewrap(out)
    }

    /// Enter in the paste prompt: an empty value opens the link, anything else is sent as the redirect URL
    /// (`integration.oauth.complete`); the attempt then settles through its status.
    pub(super) fn paste_submit(&mut self, token: u64, value: &str) {
        let Some(Live {
            ctx,
            step:
                Step::OAuthAuto {
                    integration,
                    attempt,
                    ..
                },
            ..
        }) = self.live(token).cloned()
        else {
            return;
        };
        if value.trim().is_empty() {
            self.oauth_key(token, "o");
            return;
        }
        let description = self.paste_description(&attempt, None);
        if let Some(Body::Prompt(p)) = self.top_dialog(token).map(|d| &mut d.body) {
            p.description = description;
        }
        let c = self.client.clone();
        let (id, aid, dir, code) = (
            s(&integration, "id").to_string(),
            s(&attempt, "attemptID").to_string(),
            ctx.dir.clone(),
            value.to_string(),
        );
        self.spawn(
            async move {
                c.integration_oauth_complete(&id, &aid, &code, Some(&dir))
                    .await
            },
            move |app, r| {
                if let Err(e) = r {
                    app.prompt_error(token, &crate::api::error_message(&e));
                }
            },
        );
    }

    fn oauth_poll(&mut self, token: u64, wait: bool) {
        let Some(Live {
            ctx,
            step:
                Step::OAuthAuto {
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
                c.integration_oauth_status(&id, &aid, Some(&dir)).await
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
                    "pending" => app.oauth_poll(token, true),
                    "complete" => {
                        app.settle(token);
                        app.integration_connected(ctx, integration, None);
                    }
                    other => {
                        app.settle(token);
                        let message = if other == "failed" {
                            s(&status, "message").to_string()
                        } else {
                            "Authorization expired".to_string()
                        };
                        app.toast(Toast::new("error", message));
                        app.dialogs.clear();
                    }
                }
            },
        );
    }

    pub(super) fn settle(&mut self, token: u64) {
        if let Some(l) = self.live(token) {
            match &mut l.step {
                Step::OAuthAuto { settled, .. }
                | Step::OAuthCode { settled, .. }
                | Step::CommandPending { settled, .. } => *settled = true,
                _ => {}
            }
        }
    }

    /// `o` opens the authorization URL, `c` copies the device code (or the URL).
    pub(super) fn oauth_key(&mut self, token: u64, key: &str) {
        let Some(Live {
            step: Step::OAuthAuto { attempt, .. },
            ..
        }) = self.live(token).cloned()
        else {
            return;
        };
        let url = s(&attempt, "url");
        match key {
            "o" => {
                if open_url(url).is_err() {
                    self.toast(Toast::new(
                        "error",
                        "Could not open the browser. Copy the URL and continue manually.",
                    ));
                }
            }
            "c" => {
                let re = regex::Regex::new(OAUTH_CODE).expect("constant regex pattern is valid");
                let value = re
                    .find(s(&attempt, "instructions"))
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_else(|| url.to_string());
                crate::clipboard::write(&value);
                self.toast(Toast::new("info", "Copied to clipboard"));
            }
            _ => {}
        }
    }

    fn code_description(
        &self,
        attempt: &Value,
        error: Option<&str>,
    ) -> Vec<(String, crate::theme::Rgba)> {
        let t = self.theme().dialog();
        let mut out = vec![
            (s(attempt, "instructions").to_string(), t.text.muted),
            (String::new(), t.text.muted),
            (s(attempt, "url").to_string(), t.markdown.link),
        ];
        if let Some(e) = error {
            out.push((String::new(), t.text.muted));
            out.push((e.to_string(), t.text.feedback.error.base));
        }
        self.prewrap(out)
    }

    /// Description rows wrap the way OpenTUI does (the prompt keeps the line breaks).
    pub(super) fn prewrap(
        &self,
        rows: Vec<(String, crate::theme::Rgba)>,
    ) -> Vec<(String, crate::theme::Rgba)> {
        let inner = dialog_inner(self.size.0, Size::Medium);
        rows.into_iter()
            .map(|(text, c)| {
                (
                    if text.is_empty() {
                        text
                    } else {
                        wrap_opentui(&text, inner).join("\n")
                    },
                    c,
                )
            })
            .collect()
    }

    fn oauth_code(&mut self, ctx: Ctx, integration: Value, title: String, attempt: Value) {
        let mut p = PromptDialog::new(&title, "Authorization code", "");
        p.description = self.code_description(&attempt, None);
        self.integration_show(
            ctx,
            Step::OAuthCode {
                integration,
                attempt,
                settled: false,
            },
            Dialog::new(PURPOSE, Body::Prompt(p)),
        );
    }

    pub(super) fn code_submit(&mut self, token: u64, code: &str) {
        let Some(Live {
            ctx,
            step:
                Step::OAuthCode {
                    integration,
                    attempt,
                    ..
                },
            ..
        }) = self.live(token).cloned()
        else {
            return;
        };
        if code.is_empty() {
            return;
        }
        let c = self.client.clone();
        let (id, aid, dir, code) = (
            s(&integration, "id").to_string(),
            s(&attempt, "attemptID").to_string(),
            ctx.dir.clone(),
            code.to_string(),
        );
        self.spawn(
            async move {
                c.integration_oauth_complete(&id, &aid, &code, Some(&dir))
                    .await
            },
            move |app, r| match r {
                Ok(()) => {
                    app.settle(token);
                    app.integration_connected(ctx, integration, None);
                }
                Err(e) => app.prompt_error(token, &crate::api::error_message(&e)),
            },
        );
    }
}
