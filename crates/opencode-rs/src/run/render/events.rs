//! Per-event render handlers and final-message reconciliation (`Shared`
//! methods extracted from `render.rs`; behavior-neutral relocation).

use serde_json::{Map, Value, json};

use super::super::target::ToolState;
use super::super::{Render, Shared, key, part_id, projected_part_id, put, to_millis, truthy, ui};
use super::EventCtx;

impl Shared {
    pub(super) fn event_retry_scheduled(&self, ev: &EventCtx) {
        let EventCtx { data, time, .. } = *ev;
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

    pub(super) fn event_text_ended(&self, r: &mut Render, ev: &EventCtx) {
        let EventCtx {
            ty,
            data,
            time,
            event_id,
            amid,
            ..
        } = *ev;
        let kind = if ty == "session.text.ended" {
            "text"
        } else {
            "reasoning"
        };
        let ordinal = data.get("ordinal").cloned().unwrap_or(Value::Null);
        let started = r.starts.get(&key(kind, key(amid, &ordinal))).cloned();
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
            amid,
            ordinal.as_i64().unwrap_or(0),
            &text,
            metadata.as_ref(),
            start,
            time,
        );
    }

    pub(super) fn event_tool_called(&self, r: &mut Render, ev: &EventCtx) {
        let EventCtx {
            ty,
            data,
            time,
            event_id,
            amid,
            ..
        } = *ev;
        let k = key(amid, data.get("id").and_then(Value::as_str).unwrap_or(""));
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

    pub(super) fn event_tool_finished(&self, r: &mut Render, ev: &EventCtx) {
        let EventCtx {
            ty,
            data,
            time,
            event_id,
            amid,
            ..
        } = *ev;
        let success = ty == "session.tool.success";
        let tid = data
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let current = r
            .tools
            .get(&key(amid, &tid))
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
        item.insert(
            "time".into(),
            json!({"created": current.timestamp, "ran": current.timestamp, "completed": time}),
        );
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
            amid,
            &Value::Object(item),
            Value::Object(metadata),
            time,
        );
    }

    /// `render.reconcile(messages)`: what the live events missed, from the projected messages.
    pub(in crate::run) async fn reconcile(&self, messages: &[Value]) {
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
