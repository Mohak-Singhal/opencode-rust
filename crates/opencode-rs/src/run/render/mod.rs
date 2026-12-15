//! The renderer: errors, waiting notices, text, tool and step output, per-event rendering and
//! reconciling the final messages.

use serde_json::{Map, Value, json};

use super::tool_display::{render_tool, render_tool_error, tool_output_text};
use super::{Render, Shared, key, part_id, put, to_millis, ui};
use crate::term::{EOL, write_stdout};

mod events;

/// The fields of a live event the per-type handlers of [`Shared::event`] read.
#[derive(Clone, Copy)]
struct EventCtx<'a> {
    ty: &'a str,
    data: &'a Value,
    time: i64,
    event_id: &'a str,
    amid: &'a str,
}

impl Shared {
    pub(super) fn error(&self, error: &Value) {
        if !self.emit(
            "error",
            chrono::Utc::now().timestamp_millis(),
            vec![("error", error.clone())],
        ) {
            ui::error(error.get("message").and_then(Value::as_str).unwrap_or(""));
        }
    }

    pub(super) fn waiting(&self, jobs: &[Value]) {
        let list: Vec<Value> = jobs
            .iter()
            .map(|j| {
                let mut o = Map::new();
                o.insert("id".into(), j.get("id").cloned().unwrap_or(Value::Null));
                o.insert("kind".into(), j.get("kind").cloned().unwrap_or(Value::Null));
                put(&mut o, "title", j.get("title"));
                Value::Object(o)
            })
            .collect();
        if self.emit(
            "background_wait",
            chrono::Utc::now().timestamp_millis(),
            vec![("jobs", Value::Array(list))],
        ) {
            return;
        }
        ui::println(&[&format!(
            "{}waiting for {} background job{}{}",
            ui::TEXT_DIM,
            jobs.len(),
            if jobs.len() == 1 { "" } else { "s" },
            ui::TEXT_NORMAL
        )]);
    }

    /// `text(part, start, end)`: prints the part's text beyond what was printed for it, once.
    #[allow(clippy::too_many_arguments)] // reason: mirrors the upstream call shape; a parameter struct would touch every caller
    pub(super) fn text(
        &self,
        r: &mut Render,
        kind: &str,
        id: String,
        message_id: &str,
        ordinal: i64,
        text: &str,
        metadata: Option<&Value>,
        start: i64,
        end: i64,
    ) {
        if kind == "reasoning" && !self.p.thinking {
            return;
        }
        let k = key(kind, key(message_id, ordinal));
        let previous = r.printed.get(&k).cloned();
        if let Some(prev) = &previous
            && (prev == text || !text.starts_with(prev.as_str()))
        {
            return;
        }
        r.printed.insert(k, text.to_string());
        let value = &text[previous.as_deref().unwrap_or("").len()..];
        let mut part = Map::new();
        part.insert("id".into(), json!(id));
        part.insert("sessionID".into(), json!(self.p.session_id));
        part.insert("messageID".into(), json!(message_id));
        part.insert("type".into(), json!(kind));
        part.insert("text".into(), json!(value));
        if kind == "reasoning" {
            put(&mut part, "metadata", metadata);
        }
        part.insert("time".into(), json!({"start": start, "end": end}));
        if self.emit(kind, end, vec![("part", Value::Object(part))]) {
            return;
        }
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return;
        }
        let line = if kind == "text" {
            trimmed.to_string()
        } else {
            format!("Thinking: {trimmed}")
        };
        if !crate::term::stdout_is_tty() {
            write_stdout(&format!("{line}{EOL}"));
            return;
        }
        Self::block(&if kind == "text" {
            line
        } else {
            format!("{}\x1b[3m{line}\x1b[0m{}", ui::TEXT_DIM, ui::TEXT_NORMAL)
        });
    }

    /// `tool(partID, messageID, item, metadata, timestamp)` for a completed or failed tool.
    pub(super) fn tool(
        &self,
        r: &mut Render,
        part_id: String,
        message_id: &str,
        item: &Value,
        metadata: Value,
        timestamp: i64,
    ) {
        let tid = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let k = key(message_id, &tid);
        if r.printed.contains_key(&k) {
            return;
        }
        r.printed.insert(k, String::new());
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_string();
        let state = item.get("state").cloned().unwrap_or(Value::Null);
        let start = item
            .pointer("/time/ran")
            .filter(|v| !v.is_null())
            .or_else(|| item.pointer("/time/created"))
            .cloned();
        let end = item
            .pointer("/time/completed")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or(json!(timestamp));
        let completed = state.get("status").and_then(Value::as_str) == Some("completed");
        let pstate = if completed {
            json!({"status": "completed", "input": state.get("input"), "output": tool_output_text(&name, state.get("content")), "title": name, "metadata": metadata, "time": {"start": start, "end": end}})
        } else {
            json!({"status": "error", "input": state.get("input"), "error": state.pointer("/error/message"), "metadata": metadata, "time": {"start": start, "end": end}})
        };
        let part = json!({"partID": part_id, "sessionID": self.p.session_id, "messageID": message_id, "type": "tool", "id": tid, "tool": name, "state": pstate});
        if self.emit("tool_use", timestamp, vec![("part", part)]) {
            return;
        }
        if completed {
            render_tool(item, &self.p.directory);
            return;
        }
        if state.get("content").is_some_and(|c| !c.is_null())
            && !tool_output_text(&name, state.get("content"))
                .trim()
                .is_empty()
        {
            let mut shown = item.clone();
            let mut s = Map::new();
            s.insert("status".into(), json!("completed"));
            put(&mut s, "input", state.get("input"));
            put(&mut s, "metadata", state.get("metadata"));
            put(&mut s, "content", state.get("content"));
            shown["state"] = Value::Object(s);
            render_tool(&shown, &self.p.directory);
        }
        render_tool_error(item, &self.p.directory);
        ui::error(
            state
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or(""),
        );
    }

    pub(super) fn step(
        &self,
        r: &mut Render,
        start: bool,
        timestamp: i64,
        id: String,
        message_id: &str,
        rest: Vec<(&str, Option<&Value>)>,
    ) -> bool {
        r.steps.insert(message_id.to_string(), !start);
        let mut part = Map::new();
        part.insert("id".into(), json!(id));
        part.insert("sessionID".into(), json!(self.p.session_id));
        part.insert("messageID".into(), json!(message_id));
        part.insert(
            "type".into(),
            json!(if start { "step-start" } else { "step-finish" }),
        );
        for (k, v) in rest {
            put(&mut part, k, v);
        }
        self.emit(
            if start { "step_start" } else { "step_finish" },
            timestamp,
            vec![("part", Value::Object(part))],
        )
    }

    /// `render.event(event)`: a live event of this run's session while it runs.
    pub(super) async fn event(&self, event: &Value) {
        let mut r = self.render.lock().await;
        let r = &mut *r;
        let ty = event.get("type").and_then(Value::as_str).unwrap_or("");
        let data = event.get("data").cloned().unwrap_or(Value::Null);
        let time = to_millis(event.get("created"));
        let event_id = event.get("id").and_then(Value::as_str).unwrap_or("");
        let amid = data
            .get("assistantMessageID")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let ev = EventCtx {
            ty,
            data: &data,
            time,
            event_id,
            amid: &amid,
        };
        match ty {
            "session.retry.scheduled" => self.event_retry_scheduled(&ev),

            // Each retried attempt of a step starts it again.
            "session.step.started" if !r.steps.contains_key(&amid) => {
                if !self.step(
                    r,
                    true,
                    time,
                    part_id(event_id),
                    &amid,
                    vec![("snapshot", data.get("snapshot"))],
                ) {
                    Self::block(&format!(
                        "> {} · {}",
                        data.get("agent").and_then(Value::as_str).unwrap_or(""),
                        data.pointer("/model/id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                    ));
                }
            }
            "session.step.ended" => {
                self.step(
                    r,
                    false,
                    time,
                    part_id(event_id),
                    &amid,
                    vec![
                        ("reason", data.get("finish")),
                        ("snapshot", data.get("snapshot")),
                        ("cost", data.get("cost")),
                        ("tokens", data.get("tokens")),
                    ],
                );
            }
            "session.text.started" | "session.reasoning.started" => {
                let kind = if ty == "session.text.started" {
                    "text"
                } else {
                    "reasoning"
                };
                let ordinal = data.get("ordinal").cloned().unwrap_or(Value::Null);
                r.starts
                    .insert(key(kind, key(&amid, ordinal)), (part_id(event_id), time));
            }
            "session.text.ended" | "session.reasoning.ended" => self.event_text_ended(r, &ev),

            "session.tool.input.started" | "session.tool.called" => self.event_tool_called(r, &ev),

            "session.tool.input.delta" | "session.tool.input.ended" | "session.tool.progress" => {
                let k = key(&amid, data.get("id").and_then(Value::as_str).unwrap_or(""));
                if let Some(t) = r.tools.get_mut(&k) {
                    match ty {
                        "session.tool.input.delta" => {
                            t.raw = Some(format!(
                                "{}{}",
                                t.raw.clone().unwrap_or_default(),
                                data.get("delta").and_then(Value::as_str).unwrap_or("")
                            ))
                        }
                        "session.tool.input.ended" => {
                            t.raw = data.get("text").and_then(Value::as_str).map(String::from)
                        }
                        _ => t.metadata = data.get("metadata").cloned().unwrap_or(Value::Null),
                    }
                }
            }
            "session.tool.success" | "session.tool.failed" => self.event_tool_finished(r, &ev),

            _ => {}
        }
    }
}
