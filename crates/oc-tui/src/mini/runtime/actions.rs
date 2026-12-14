//! Footer actions and interrupt handling.

use super::boot::err_text;
use super::{Msg, Runtime};
use crate::mini::footer::FooterAction;
use crate::mini::types::QueuedPromptAction;
use crate::mini::variant::{cycle_variant, format_model_label, resolve_variant};
use crate::mini::verbosity::{change_writes, resolve_mini_settings};
use serde_json::Value;
use std::time::Instant;

impl Runtime {
    pub(super) fn footer_action(&mut self, a: FooterAction) {
        match a {
            FooterAction::Prompt(p) => self.submit(p),
            FooterAction::Close => {
                self.done = true;
                self.queue.clear();
            }
            FooterAction::CycleVariant => {
                let model = self.model.clone().or(self.default_model.clone());
                match model {
                    Some(m) if !self.variants.is_empty() => {
                        if self.model.is_none() {
                            self.model = Some(m.clone());
                        }
                        self.variant = cycle_variant(self.variant.as_deref(), &self.variants);
                        self.save_variant(&m, self.variant.as_deref());
                        let status = match &self.variant {
                            Some(v) => format!("variant {v}"),
                            None => "variant default".into(),
                        };
                        let label =
                            format_model_label(&m, self.variant.as_deref(), Some(&self.providers));
                        self.footer
                            .cycle_result(Some((self.variant.clone(), label, Some(status))));
                    }
                    _ => self.footer.cycle_result(Some((
                        self.variant.clone(),
                        self.footer.state.model.clone(),
                        Some("no variants available".into()),
                    ))),
                }
            }
            FooterAction::AgentSelect(a) => self.agent = Some(a),
            FooterAction::ModelSelect(m) => {
                if self.model.as_ref() == Some(&m) {
                    return;
                }
                self.model = Some(m.clone());
                self.variants = self.variants_for(Some(&m));
                let saved = self.saved_variant(&m);
                self.variant = resolve_variant(None, None, saved.as_deref(), &self.variants);
                let label = format_model_label(&m, self.variant.as_deref(), Some(&self.providers));
                self.footer.apply_selection(
                    Some(self.variants.clone()),
                    Some(self.variant.clone()),
                    Some(label),
                    Some(format!("model {}", m.model_id)),
                );
            }
            FooterAction::VariantSelect(v) => {
                let model = self.model.clone().or(self.default_model.clone());
                let Some(m) = model.filter(|_| !self.variants.is_empty()) else {
                    self.footer.apply_selection(
                        None,
                        None,
                        None,
                        Some("no variants available".into()),
                    );
                    return;
                };
                if let Some(x) = &v
                    && !self.variants.contains(x)
                {
                    self.footer.apply_selection(
                        None,
                        None,
                        None,
                        Some(format!("variant {x} unavailable")),
                    );
                    return;
                }
                if self.model.is_none() {
                    self.model = Some(m.clone());
                }
                self.variant = v;
                self.save_variant(&m, self.variant.as_deref());
                let status = match &self.variant {
                    Some(x) => format!("variant {x}"),
                    None => "variant default".into(),
                };
                let label = format_model_label(&m, self.variant.as_deref(), Some(&self.providers));
                self.footer.apply_selection(
                    Some(self.variants.clone()),
                    Some(self.variant.clone()),
                    Some(label),
                    Some(status),
                );
            }
            FooterAction::Interrupt => self.interrupt(),
            FooterAction::QueuedAction(action, inbox) => {
                if self.session_id.is_empty() {
                    return;
                }
                let (client, sid, tx) = (
                    self.client.clone(),
                    self.session_id.clone(),
                    self.tx.clone(),
                );
                tokio::spawn(async move {
                    let r = match action {
                        QueuedPromptAction::Cancel => client.inbox_cancel(&sid, &inbox).await,
                        QueuedPromptAction::Steer => {
                            client.inbox_update(&sid, &inbox, "steer").await
                        }
                        QueuedPromptAction::Queue => {
                            client.inbox_update(&sid, &inbox, "queue").await
                        }
                    };
                    if let Err(e) = r {
                        let label = match action {
                            QueuedPromptAction::Cancel => "delete",
                            QueuedPromptAction::Steer => "steer",
                            QueuedPromptAction::Queue => "queue",
                        };
                        let _ = tx.send(Msg::QueuedActionFailed(format!(
                            "failed to {label} pending prompt: {}",
                            err_text(&e)
                        )));
                    }
                });
            }
            FooterAction::EditorOpen(value) => self.pending_editor = Some(value),
            FooterAction::SubagentSelect(id) => {
                if let Some(t) = self.transport.as_mut() {
                    t.subagent_select(id);
                }
                self.apply_outs();
            }
            FooterAction::SubagentInterrupt(sid) => {
                let client = self.client.clone();
                tokio::spawn(async move {
                    let _ = client.interrupt(&sid, false).await;
                });
            }
            FooterAction::MiniSetting(change) => {
                let writes = change_writes(&change);
                for (k, v) in writes {
                    self.config.set(&format!("mini.{k}"), Some(v));
                }
                let settings = resolve_mini_settings(self.config.get("mini"));
                let _ = self.tx.send(Msg::SettingsSaved(Ok(settings)));
            }
            FooterAction::FindFiles(query) => {
                let (client, tx, dir) =
                    (self.client.clone(), self.tx.clone(), self.location.clone());
                tokio::spawn(async move {
                    let (base, _) = crate::util::prompt_parse::parse_file_line_range(&query);
                    let files = client
                        .file_find(&base, 50, Some(&dir))
                        .await
                        .map(|l| l.into_iter().map(|f| f.path).collect())
                        .unwrap_or_default();
                    let _ = tx.send(Msg::Files { query, files });
                });
            }
            FooterAction::ClearScreen => {
                let (buf, cursor) = self.footer.render(Instant::now());
                self.split.footer_images.next = self.footer.placed_images();
                self.split.render(&buf, cursor);
                self.split.reset_for_replay(false);
            }
            FooterAction::Paste => {}
            FooterAction::PermissionReply(r) => {
                let (client, tx) = (self.client.clone(), self.tx.clone());
                tokio::spawn(async move {
                    if client
                        .permission_reply(
                            &r.session_id,
                            &r.request_id,
                            r.decision,
                            r.message.as_deref(),
                        )
                        .await
                        .is_err()
                    {
                        let _ = tx.send(Msg::PermissionFailed);
                    }
                });
            }
            FooterAction::FormReply(r) => {
                let (client, tx) = (self.client.clone(), self.tx.clone());
                tokio::spawn(async move {
                    let res = client
                        .form_reply(
                            &r.session_id,
                            &r.form_id,
                            Value::Object(r.answer.clone()),
                            r.location.as_deref(),
                        )
                        .await;
                    match res {
                        Err(e)
                            if !err_text(&e).contains("FormAlreadySettled")
                                && e.downcast_ref::<crate::api::ApiError>()
                                    .is_none_or(|a| a.tag != "FormAlreadySettledError") =>
                        {
                            let _ = tx.send(Msg::FormFailed(err_text(&e)));
                        }
                        _ => {
                            let _ = tx.send(Msg::FormSettled {
                                session_id: r.session_id,
                                form_id: r.form_id,
                            });
                        }
                    }
                });
            }
            FooterAction::FormCancel {
                session_id,
                form_id,
                location,
            } => {
                let (client, tx) = (self.client.clone(), self.tx.clone());
                tokio::spawn(async move {
                    let res = client
                        .form_cancel(&session_id, &form_id, location.as_deref())
                        .await;
                    match res {
                        Err(e)
                            if e.downcast_ref::<crate::api::ApiError>()
                                .is_none_or(|a| a.tag != "FormAlreadySettledError") =>
                        {
                            let _ = tx.send(Msg::FormFailed(err_text(&e)));
                        }
                        _ => {
                            let _ = tx.send(Msg::FormSettled {
                                session_id,
                                form_id,
                            });
                        }
                    }
                });
            }
        }
    }

    fn interrupt(&mut self) {
        if self.session_id.is_empty() {
            return;
        }
        let Some(t) = self.transport.as_mut() else {
            let (client, sid) = (self.client.clone(), self.session_id.clone());
            tokio::spawn(async move {
                let _ = client.interrupt(&sid, true).await;
            });
            return;
        };
        if t.shell_wait.is_some() {
            // Abort the blocking shell request; the command keeps its own lifecycle.
            t.shell_wait = None;
            if let Some(a) = self.active.as_mut()
                && a.prompt.shell
            {
                a.done = true;
            }
            self.finish_turn();
            return;
        }
        if let Some(w) = t.wait.as_mut() {
            w.interrupted = true;
        }
        let epoch = t.execution_epoch;
        let (client, sid, tx) = (
            self.client.clone(),
            self.session_id.clone(),
            self.tx.clone(),
        );
        tokio::spawn(async move {
            let ok = client.interrupt(&sid, true).await.is_ok();
            let _ = tx.send(Msg::Interrupted { epoch, ok });
        });
    }
}
