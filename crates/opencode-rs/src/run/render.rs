//! The renderer: errors, waiting notices, text, tool and step output, per-event rendering and
//! reconciling the final messages.

use serde_json::{Map, Value, json};

use super::target::ToolState;
use super::tool_display::{render_tool, render_tool_error, tool_output_text};
use super::{Render, Shared, key, part_id, projected_part_id, put, to_millis, truthy, ui};
use crate::term::{EOL, write_stdout};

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
    #[allow(clippy::too_many_arguments)]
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
        match ty {
            "session.retry.scheduled" => {
                let mut retry = Map::new();
                put(&mut retry, "messageID", data.get("assistantMessageID"));
                put(&mut retry, "attempt", data.get("attempt"));
                put(&mut retry, "nextRetryAt", data.get("at"));
                put(&mut retry, "error", data.get("error"));
                let fields: Vec<(&str, Value)> =
                    retry.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
                if self.emit("retry", time, fields) {
                    return;
                }
                let attempt = match data.get("attempt") {
                    Some(Value::Number(n)) => n.to_string(),
                    Some(v) => v.to_string(),
                    None => "undefined".into(),
                };
                ui::println(&[
                    &format!("{}!", ui::TEXT_WARNING_BOLD),
                    &format!(
                        "{}retrying (attempt {attempt}): {}",
                        ui::TEXT_NORMAL,
                        data.pointer("/error/message")
                            .and_then(Value::as_str)
                            .unwrap_or("undefined")
                    ),
                ]);
            }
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
            "session.text.ended" | "session.reasoning.ended" => {
                let kind = if ty == "session.text.ended" {
                    "text"
                } else {
                    "reasoning"
                };
                let ordinal = data.get("ordinal").cloned().unwrap_or(Value::Null);
                let started = r.starts.get(&key(kind, key(&amid, &ordinal))).cloned();
                let metadata = if kind == "reasoning" {
                    data.get("native").cloned()
                } else {
                    None
                };
                let text = data
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let (id, start) = started.unwrap_or_else(|| (part_id(event_id), time));
                self.text(
                    r,
                    kind,
                    id,
                    &amid,
                    ordinal.as_i64().unwrap_or(0),
                    &text,
                    metadata.as_ref(),
                    start,
                    time,
                );
            }
            "session.tool.input.started" | "session.tool.called" => {
                let k = key(&amid, data.get("id").and_then(Value::as_str).unwrap_or(""));
                let current = r.tools.get(&k).cloned();
                let called = ty == "session.tool.called";
                let mut call = Map::new();
                put(&mut call, "executed", data.get("executed"));
                put(&mut call, "state", data.get("native"));
                r.tools.insert(
                    k,
                    ToolState {
                        id: current
                            .as_ref()
                            .map(|c| c.id.clone())
                            .unwrap_or_else(|| part_id(event_id)),
                        timestamp: current.as_ref().map(|c| c.timestamp).unwrap_or(time),
                        name: if called {
                            current
                                .as_ref()
                                .map(|c| c.name.clone())
                                .unwrap_or_else(|| "tool".into())
                        } else {
                            data.get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string()
                        },
                        input: if called {
                            data.get("input").cloned().unwrap_or(json!({}))
                        } else {
                            json!({})
                        },
                        raw: current.and_then(|c| c.raw),
                        call: called.then_some(Value::Object(call)),
                        metadata: json!({}),
                    },
                );
            }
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
            "session.tool.success" | "session.tool.failed" => {
                let success = ty == "session.tool.success";
                let tid = data
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let current =
                    r.tools
                        .get(&key(&amid, &tid))
                        .cloned()
                        .unwrap_or_else(|| ToolState {
                            id: part_id(event_id),
                            timestamp: time,
                            name: "tool".into(),
                            input: json!({}),
                            metadata: json!({}),
                            ..Default::default()
                        });
                let mut result = Map::new();
                put(&mut result, "executed", data.get("executed"));
                put(&mut result, "state", data.get("native"));
                let native = match (
                    data.get("native").filter(|n| truthy(n)),
                    current.call.as_ref().and_then(|c| c.get("state")),
                ) {
                    (Some(n), Some(Value::Object(prev))) => {
                        let mut merged = prev.clone();
                        if let Some(o) = n.as_object() {
                            merged.extend(o.clone());
                        }
                        Some(Value::Object(merged))
                    }
                    (Some(n), _) => Some(
                        n.as_object()
                            .map(|o| Value::Object(o.clone()))
                            .unwrap_or(json!({})),
                    ),
                    (None, prev) => prev.cloned(),
                };
                let mut item = Map::new();
                item.insert("type".into(), json!("tool"));
                item.insert("id".into(), json!(tid));
                item.insert("name".into(), json!(current.name));
                put(&mut item, "executed", data.get("executed"));
                put(&mut item, "native", native.as_ref());
                item.insert("time".into(), json!({"created": current.timestamp, "ran": current.timestamp, "completed": time}));
                let mut metadata = Map::new();
                if success {
                    put(&mut metadata, "metadata", data.get("metadata"));
                    put(&mut metadata, "content", data.get("content"));
                }
                put(&mut metadata, "providerCall", current.call.as_ref());
                metadata.insert("providerResult".into(), Value::Object(result));
                put(
                    &mut metadata,
                    "rawInput",
                    current.raw.as_ref().map(|r| json!(r)).as_ref(),
                );
                let mut state = Map::new();
                state.insert(
                    "status".into(),
                    json!(if success { "completed" } else { "error" }),
                );
                state.insert("input".into(), current.input.clone());
                if success {
                    put(&mut state, "metadata", data.get("metadata"));
                    put(&mut state, "content", data.get("content"));
                } else {
                    let meta = data
                        .get("metadata")
                        .filter(|m| !m.is_null())
                        .cloned()
                        .unwrap_or(current.metadata.clone());
                    state.insert("metadata".into(), meta);
                    put(&mut state, "content", data.get("content"));
                    put(&mut state, "error", data.get("error"));
                }
                item.insert("state".into(), Value::Object(state));
                self.tool(
                    r,
                    current.id.clone(),
                    &amid,
                    &Value::Object(item),
                    Value::Object(metadata),
                    time,
                );
            }
            _ => {}
        }
    }

    /// `render.reconcile(messages)`: what the live events missed, from the projected messages.
    pub(super) async fn reconcile(&self, messages: &[Value]) {
        let mut r = self.render.lock().await;
        let r = &mut *r;
        for message in messages {
            if message.get("type").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            let mid = message
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let created = to_millis(message.pointer("/time/created"));
            let timestamp = message
                .pointer("/time/completed")
                .filter(|v| !v.is_null())
                .map(|v| to_millis(Some(v)))
                .unwrap_or(created);
            let seen = r.steps.get(&mid).copied();
            if seen.is_none() {
                self.step(
                    r,
                    true,
                    created,
                    projected_part_id(&mid, "step-start"),
                    &mid,
                    vec![("snapshot", message.pointer("/snapshot/start"))],
                );
            }
            let (mut text_ordinal, mut reasoning_ordinal) = (0i64, 0i64);
            for item in message
                .get("content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
                if ty == "tool" {
                    let status = item
                        .pointer("/state/status")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if status == "streaming" || status == "running" {
                        continue;
                    }
                    let mut metadata = Map::new();
                    put(&mut metadata, "metadata", item.pointer("/state/metadata"));
                    put(&mut metadata, "content", item.pointer("/state/content"));
                    let tid = item.get("id").and_then(Value::as_str).unwrap_or("");
                    self.tool(
                        r,
                        projected_part_id(&mid, &format!("tool-{tid}")),
                        &mid,
                        &item,
                        Value::Object(metadata),
                        timestamp,
                    );
                    continue;
                }
                let ordinal = if ty == "text" {
                    &mut text_ordinal
                } else {
                    &mut reasoning_ordinal
                };
                let n = *ordinal;
                *ordinal += 1;
                let text = item.get("text").and_then(Value::as_str).unwrap_or("");
                // A part never printed live and still empty has nothing to show.
                if text.is_empty() && !r.printed.contains_key(&key(ty, key(&mid, n))) {
                    continue;
                }
                let metadata = if ty == "reasoning" {
                    item.get("native").cloned()
                } else {
                    None
                };
                self.text(
                    r,
                    ty,
                    projected_part_id(&mid, &format!("{ty}-{n}")),
                    &mid,
                    n,
                    text,
                    metadata.as_ref(),
                    created,
                    timestamp,
                );
            }
            let finish = message.get("finish").filter(|f| truthy(f));
            let tokens = message.get("tokens").filter(|t| truthy(t));
            if seen != Some(true)
                && let (Some(finish), Some(tokens)) = (finish, tokens)
            {
                let cost = message
                    .get("cost")
                    .filter(|c| !c.is_null())
                    .cloned()
                    .unwrap_or(json!(0));
                self.step(
                    r,
                    false,
                    timestamp,
                    projected_part_id(&mid, "step-finish"),
                    &mid,
                    vec![
                        ("reason", Some(finish)),
                        ("snapshot", message.pointer("/snapshot/end")),
                        ("cost", Some(&cost)),
                        ("tokens", Some(tokens)),
                    ],
                );
            }
        }
    }
}
