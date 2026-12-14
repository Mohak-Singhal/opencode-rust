//! Session operations: rename, title generation, transcript export, side questions, directory change, editor, and clipboard paste.

use super::{btw_answer, export_path};
use crate::api::types::Content;
use crate::app::{App, Toast};
use crate::ui::dialog::{Dialog, TextDialog};
use serde_json::{Value, json};

impl App {
    pub fn rename(&mut self, sid: &str, title: &str) {
        let c = self.client.clone();
        let s = sid.to_string();
        let t = title.to_string();
        self.spawn(
            async move { c.session_update(&s, json!({ "title": t })).await },
            |app, r| {
                if let Err(e) = r {
                    app.toast(Toast::new(
                        "error",
                        format!(
                            "Failed to rename session: {}",
                            crate::api::error_message(&e)
                        ),
                    ));
                }
            },
        );
    }

    /// `data.session.title.generate` (`context/data.tsx`): `/rename` without a title asks the server for a new one.
    /// The session stays pending (its tab title shimmers) until the renamed session is synced here, since the
    /// HTTP answer can beat the rename event.
    pub fn generate_title(&mut self, sid: &str) {
        if !self.title_generating.insert(sid.to_string()) {
            return;
        }
        let c = self.client.clone();
        let s = sid.to_string();
        self.spawn(
            async move {
                c.session_update(&s, json!({ "title": "" })).await?;
                c.session_get(&s).await
            },
            {
                let sid = sid.to_string();
                move |app, r| {
                    app.title_generating.remove(&sid);
                    match r {
                        Ok(info) => app.store.remember(info),
                        Err(e) => app.toast_error(&e),
                    }
                    app.dirty = true;
                }
            },
        );
    }

    pub fn transcript_markdown(&self, sid: &str, thinking: bool, tools: bool) -> String {
        let Some(s) = self.store.session(sid) else {
            return String::new();
        };
        let mut body = Vec::new();
        for m in self.store.messages(sid) {
            match m.kind.as_str() {
                "user" => body.push(format!("## User\n\n{}", m.text_str())),
                "shell" => body.push(format!(
                    "## Shell\n\n```\n$ {}\n{}\n```",
                    m.command.as_deref().unwrap_or(""),
                    m.output.as_ref().map(|o| o.output.as_str()).unwrap_or("")
                )),
                "assistant" => {
                    let mut parts = Vec::new();
                    for c in &m.content {
                        match c {
                            Content::Text { text, .. } => parts.push(text.clone()),
                            Content::Reasoning { text, .. } if thinking => {
                                parts.push(format!("_Thinking:_\n\n{text}"))
                            }
                            Content::Tool(t) if tools => {
                                let input = match &t.state.input {
                                    Value::String(s) => s.clone(),
                                    v => serde_json::to_string_pretty(v).unwrap_or_default(),
                                };
                                let output = if t.state.status == "error" {
                                    t.state
                                        .error
                                        .as_ref()
                                        .map(|e| e.message.clone())
                                        .unwrap_or_default()
                                } else {
                                    crate::ui::transcript::tool_output(t).unwrap_or_default()
                                };
                                parts.push(format!(
                                    "**Tool: {}**\n\n**Input:**\n```json\n{input}\n```\n\n{output}",
                                    t.name
                                ));
                            }
                            _ => {}
                        }
                    }
                    if !parts.is_empty() {
                        body.push(format!("## Assistant\n\n{}", parts.join("\n\n")));
                    }
                }
                _ => {}
            }
        }
        let fmt = |ms: i64| {
            use chrono::{Local, TimeZone};
            Local
                .timestamp_millis_opt(ms)
                .single()
                .map(|d| d.format("%-m/%-d/%Y, %-I:%M:%S %p").to_string())
                .unwrap_or_default()
        };
        format!(
            "# {}\n\n**Session ID:** {}\n**Created:** {}\n**Updated:** {}\n\n---\n\n{}\n",
            s.display_title(),
            s.id,
            fmt(s.time.created),
            fmt(s.time.updated),
            body.join("\n\n---\n\n")
        )
    }

    /// Export flow (`DialogExportOptions` → copy or a file in the working directory → `DialogExportResult`).
    pub fn export_session(&mut self, opts: crate::ui::dialog::ExportOptions, copy: bool) {
        let Some(sid) = self.session_id().map(|s| s.to_string()) else {
            return;
        };
        self.dialogs.clear();
        let done = move |app: &mut App, text: String, ext: &str| {
            if copy {
                app.copy(&text, "Copied to clipboard");
                return;
            }
            // 2.2.7 (#62253): saved in the working directory, `session-<uuid>.<md|json>`.
            let path = export_path(
                &std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
                ext,
            );
            let written = path
                .parent()
                .map(std::fs::create_dir_all)
                .unwrap_or(Ok(()))
                .and_then(|_| std::fs::write(&path, text));
            match written {
                Ok(_) => {
                    let t = app.theme().dialog().clone();
                    let lines = vec![crate::ui::text::SLine::new(vec![crate::ui::text::seg(
                        path.to_string_lossy().to_string(),
                        crate::ui::text::fg(t.text.base),
                    )])];
                    let mut td = TextDialog::new("Session exported", lines);
                    td.button = Some("Close".into());
                    app.open_dialog(Dialog::text("export-result", td));
                }
                Err(e) => app.toast(Toast::new("error", e.to_string())),
            }
        };
        if opts.json {
            let c = self.client.clone();
            let sanitize = opts.sanitize;
            self.call(
                async move { c.export(&sid, sanitize).await },
                move |app, v| {
                    let text = serde_json::to_string_pretty(&v).unwrap_or_default();
                    done(app, text, "json");
                },
            );
        } else {
            let text = self.transcript_markdown(&sid, opts.thinking, opts.tools);
            done(self, text, "md");
        }
    }

    pub(super) fn side_question(&mut self, sid: &str, question: &str) {
        // session.generate exposes the session's tools but runs no tool loop, so a
        // tool call would surface as an empty answer.
        const INSTRUCTIONS: &str = "The user is asking a quick side question about the conversation so far. Answer directly and concisely in markdown from what you already know. Do not call any tools and do not take any actions.";
        let c = self.client.clone();
        let s = sid.to_string();
        let q = question.to_string();
        let prompt = format!("{INSTRUCTIONS}\n\n{q}");
        self.call(
            async move { c.generate(&s, &prompt).await },
            move |app, text| {
                let text = text.trim().to_string();
                let d = btw_answer(app, &q, &text, false);
                app.open_dialog(d);
            },
        );
    }

    pub(super) fn change_directory(&mut self, input: String) {
        let input = input.trim().to_string();
        if input.is_empty() {
            self.toast(Toast::new("error", "Directory is required"));
            return;
        }
        let base = self.location_dir();
        let dir = if let Some(rest) = input.strip_prefix("~") {
            format!("{}{}", oc_util::global::os_home().to_string_lossy(), rest)
        } else if input.starts_with('/') {
            input.clone()
        } else {
            format!("{}/{}", base.trim_end_matches('/'), input)
        };
        let dir = oc_util::fs::canonicalize(&dir)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or(dir);
        let c = self.client.clone();
        match self.session_id().map(|s| s.to_string()) {
            Some(s) => {
                let d = dir.clone();
                self.spawn(async move { c.session_move(&s, &d).await }, |app, r| {
                    if let Err(e) = r {
                        app.toast(
                            Toast::new("error", crate::api::error_message(&e))
                                .title("Failed to change directory"),
                        );
                    }
                });
            }
            None => {
                let d = dir.clone();
                self.spawn(
                    async move { c.location_get(Some(&d)).await },
                    |app, r| match r {
                        Ok(info) => {
                            app.opts.directory = info.directory.clone();
                            app.client.directory = info.directory.clone();
                            app.store.directory = info.directory.clone();
                            let d = info.directory.clone();
                            app.store.location_mut(&d).info = Some(info);
                            app.sync_location();
                        }
                        Err(e) => app.toast(
                            Toast::new("error", crate::api::error_message(&e))
                                .title("Failed to change directory"),
                        ),
                    },
                );
            }
        }
    }

    pub(super) fn open_external_editor(&mut self) {
        self.editor_requested = true;
    }

    pub(super) fn paste_clipboard(&mut self) {
        if let Some(png) = crate::clipboard::read_png() {
            let label = self.editor.next_attachment_label("Image");
            self.editor.insert_chip(&label, crate::ui::prompt::ChipKind::Paste, json!({ "uri": format!("data:image/png;base64,{png}"), "name": "clipboard", "mime": "image/png" }), true);
            return;
        }
        match crate::clipboard::read_text_checked() {
            Ok(Some(text)) => self.paste(&text),
            Ok(None) => {}
            // 2.2.7: a clipboard that cannot be read says so instead of doing nothing.
            Err(message) => self.toast(Toast::new("error", message)),
        }
    }
}
