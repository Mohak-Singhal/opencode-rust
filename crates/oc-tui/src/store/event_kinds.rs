//! Projection of inbox, step, stream, prompt, and catalog events.

use super::{Catalog, Effect, Store, decode_event};
use crate::api::types::{
    Content, Event, FormInfo, InboxItem, Message, MessageTime, ModelRef, PartTime,
    PermissionRequest, ShellInfo, ToolPart, ToolState, ToolTime,
};
use serde_json::{Value, json};

impl Store {
    pub(super) fn apply_inbox_event(&mut self, ev: &Event) -> Vec<Effect> {
        let fx = Vec::new();
        let sid = ev.session_id().unwrap_or("").to_string();
        let d = &ev.data;
        let s = |k: &str| d.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        match ev.kind.as_str() {
            "session.inbox.delivered" => {
                let inbox = s("inboxID");
                let admitted = self.pending_has_input(&sid, &inbox);
                self.remove_pending(&sid, &inbox);
                if admitted
                    && let Some(list) = self.messages.get_mut(&sid)
                    && let Some(pos) = list.iter().position(|m| m.id == inbox)
                {
                    let mut m = list.remove(pos);
                    m.time.created = ev.created;
                    m.touch();
                    list.push(m);
                }
            }
            "session.inbox.delivery.changed" => {
                let inbox = s("inboxID");
                let delivery = s("delivery");
                if let Some(p) = self.pending.get_mut(&sid)
                    && let Some(i) = p.iter_mut().find(|i| i.id == inbox)
                {
                    i.delivery = delivery;
                }
            }
            "session.inbox.cancelled" => {
                let inbox = s("inboxID");
                self.retract_local(&sid, &inbox);
            }
            "session.inbox.enqueued" => {
                let inbox = s("inboxID");
                self.outbox.remove(&inbox);
                let item_v = d.get("item").cloned().unwrap_or(Value::Null);
                let item = InboxItem {
                    id: inbox,
                    session_id: sid.clone(),
                    time: MessageTime {
                        created: ev.created,
                        ..Default::default()
                    },
                    kind: item_v
                        .get("type")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    payload: item_v.get("payload").cloned().unwrap_or(json!({})),
                    delivery: item_v
                        .get("delivery")
                        .and_then(|v| v.as_str())
                        .unwrap_or("steer")
                        .to_string(),
                };
                if item.kind == "compaction" {
                    // Retire speculative compaction rows that coalesced to another id.
                    let speculative: Vec<String> = self
                        .pending
                        .get(&sid)
                        .map(|p| {
                            p.iter()
                                .filter(|i| {
                                    i.kind == "compaction"
                                        && i.id != item.id
                                        && self.outbox.contains(&i.id)
                                })
                                .map(|i| i.id.clone())
                                .collect()
                        })
                        .unwrap_or_default();
                    for id in speculative {
                        self.outbox.remove(&id);
                        self.remove_pending(&sid, &id);
                    }
                }
                self.admit_local(item);
            }
            _ => {}
        }
        fx
    }

    pub(super) fn apply_step_event(&mut self, ev: &Event) -> Vec<Effect> {
        let mut fx = Vec::new();
        let sid = ev.session_id().unwrap_or("").to_string();
        let d = &ev.data;
        let s = |k: &str| d.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        match ev.kind.as_str() {
            "session.step.started" => {
                let mid = s("assistantMessageID");
                let agent = s("agent");
                let model: Option<ModelRef> = d.get("model").and_then(|m| decode_event(m).ok());
                let started = d
                    .get("started")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(ev.created);
                let list = self.msgs(&sid);
                if let Some(existing) = list
                    .iter_mut()
                    .find(|m| m.id == mid && m.kind == "assistant")
                {
                    existing.agent = Some(agent);
                    existing.model = model;
                    existing.retry = None;
                    existing.error = None;
                    existing.finish = None;
                    existing.time.created = started;
                    existing.time.first_token = None;
                    existing.time.streamed = None;
                    existing.time.completed = None;
                    existing.touch();
                    return fx;
                }
                if let Some(cur) = Self::active_assistant(list) {
                    cur.retry = None;
                    cur.time.completed = Some(ev.created);
                    cur.touch();
                }
                if !list.iter().any(|m| m.id == mid) {
                    list.push(Message {
                        id: mid,
                        kind: "assistant".into(),
                        agent: Some(agent),
                        model,
                        metadata: ev.metadata.clone(),
                        time: MessageTime {
                            created: started,
                            ..Default::default()
                        },
                        ..Default::default()
                    });
                }
            }
            "session.step.first-token" => {
                let c = ev.created;
                self.edit_assistant(&sid, &s("assistantMessageID"), |m| {
                    m.time.first_token = Some(c)
                });
            }
            "session.step.streamed" => {
                let c = ev.created;
                self.edit_assistant(&sid, &s("assistantMessageID"), |m| {
                    m.time.streamed = Some(c)
                });
            }
            "session.step.ended" => {
                let c = ev.created;
                let d2 = d.clone();
                self.edit_assistant(&sid, &s("assistantMessageID"), move |m| {
                    m.time.completed = Some(c);
                    m.finish = d2
                        .get("finish")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    m.cost = d2.get("cost").and_then(|v| v.as_f64());
                    m.tokens = d2.get("tokens").and_then(|t| decode_event(t).ok());
                });
            }
            "session.step.failed" => {
                // A budget refusal means the cached usage limits are out of date, which is what the refusal sends people to.
                if let Some(loc) = &ev.location
                    && matches!(
                        d.pointer("/error/type").and_then(|t| t.as_str()),
                        Some("provider.budget-limit" | "provider.model-budget-limit")
                    )
                {
                    self.refresh_catalog(&mut fx, &loc.directory, Catalog::UsageLimits);
                }
                let c = ev.created;
                let d2 = d.clone();
                self.edit_assistant(&sid, &s("assistantMessageID"), move |m| {
                    m.time.completed = Some(c);
                    m.finish = Some(
                        d2.get("finish")
                            .and_then(|v| v.as_str())
                            .unwrap_or("error")
                            .to_string(),
                    );
                    m.error = d2.get("error").and_then(|e| decode_event(e).ok());
                    m.retry = None;
                    if let (Some(cost), Some(tokens)) =
                        (d2.get("cost").and_then(|v| v.as_f64()), d2.get("tokens"))
                    {
                        m.cost = Some(cost);
                        m.tokens = decode_event(tokens).ok();
                    }
                });
            }
            _ => {}
        }
        fx
    }

    pub(super) fn apply_stream_event(&mut self, ev: &Event) -> Vec<Effect> {
        let fx = Vec::new();
        let sid = ev.session_id().unwrap_or("").to_string();
        let d = &ev.data;
        let s = |k: &str| d.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        match ev.kind.as_str() {
            "session.text.started" => {
                self.edit_assistant(&sid, &s("assistantMessageID"), |m| {
                    m.content.push(Content::Text {
                        text: String::new(),
                        native: None,
                    })
                });
            }
            "session.text.delta" => {
                let delta = s("delta");
                self.edit_text(&sid, &s("assistantMessageID"), |t| t.push_str(&delta));
            }
            "session.text.ended" => {
                let text = s("text");
                self.edit_text(&sid, &s("assistantMessageID"), |t| *t = text);
            }
            "session.tool.input.started" => {
                let (id, name, c) = (s("id"), s("name"), ev.created);
                self.edit_assistant(&sid, &s("assistantMessageID"), |m| {
                    m.content.push(Content::Tool(ToolPart {
                        id,
                        name,
                        executed: None,
                        state: Box::new(ToolState {
                            status: "streaming".into(),
                            input: Value::String(String::new()),
                            ..Default::default()
                        }),
                        time: ToolTime {
                            created: c,
                            ..Default::default()
                        },
                    }))
                });
            }
            "session.tool.input.delta" => {
                let delta = s("delta");
                self.edit_tool(&sid, &s("assistantMessageID"), &s("id"), |t| {
                    if t.state.status == "streaming" {
                        match &mut t.state.input {
                            Value::String(cur) => cur.push_str(&delta),
                            other => *other = Value::String(delta),
                        }
                    }
                });
            }
            "session.tool.input.ended" => {
                let text = s("text");
                self.edit_tool(&sid, &s("assistantMessageID"), &s("id"), |t| {
                    if t.state.status == "streaming" {
                        t.state.input = Value::String(text);
                    }
                });
            }
            "session.tool.called" => {
                let c = ev.created;
                let input = d.get("input").cloned().unwrap_or(json!({}));
                let executed = d.get("executed").and_then(|v| v.as_bool());
                self.edit_tool(&sid, &s("assistantMessageID"), &s("id"), move |t| {
                    t.time.ran = Some(c);
                    t.executed = executed;
                    *t.state = ToolState {
                        status: "running".into(),
                        input,
                        metadata: Some(json!({})),
                        ..Default::default()
                    };
                });
            }
            "session.tool.progress" => {
                let meta = d.get("metadata").cloned();
                self.edit_tool(&sid, &s("assistantMessageID"), &s("id"), move |t| {
                    if t.state.status == "running" {
                        t.state.metadata = meta;
                    }
                });
            }
            "session.tool.success" => {
                let c = ev.created;
                let d2 = d.clone();
                self.edit_tool(&sid, &s("assistantMessageID"), &s("id"), move |t| {
                    if t.state.status != "running" {
                        return;
                    }
                    *t.state = ToolState {
                        status: "completed".into(),
                        input: t.state.input.clone(),
                        metadata: d2.get("metadata").cloned(),
                        content: d2.get("content").and_then(|c| decode_event(c).ok()),
                        error: None,
                    };
                    let executed = d2
                        .get("executed")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    t.executed = Some(executed || t.executed == Some(true));
                    t.time.completed = Some(c);
                });
            }
            "session.tool.failed" => {
                let c = ev.created;
                let d2 = d.clone();
                self.edit_tool(&sid, &s("assistantMessageID"), &s("id"), move |t| {
                    if t.state.status != "streaming" && t.state.status != "running" {
                        return;
                    }
                    let input = if t.state.input.is_string() {
                        json!({})
                    } else {
                        t.state.input.clone()
                    };
                    *t.state = ToolState {
                        status: "error".into(),
                        input,
                        metadata: d2.get("metadata").cloned(),
                        content: d2.get("content").and_then(|c| decode_event(c).ok()),
                        error: d2.get("error").and_then(|e| decode_event(e).ok()),
                    };
                    let executed = d2
                        .get("executed")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    t.executed = Some(executed || t.executed == Some(true));
                    t.time.completed = Some(c);
                });
            }
            "session.reasoning.started" => {
                let c = ev.created;
                let native = d.get("native").cloned();
                self.edit_assistant(&sid, &s("assistantMessageID"), move |m| {
                    m.content.push(Content::Reasoning {
                        text: String::new(),
                        native,
                        time: Some(PartTime {
                            created: c,
                            completed: None,
                        }),
                    })
                });
            }
            "session.reasoning.delta" => {
                let delta = s("delta");
                self.edit_reasoning(&sid, &s("assistantMessageID"), |t, _, _| t.push_str(&delta));
            }
            "session.reasoning.ended" => {
                let (text, c) = (s("text"), ev.created);
                let n = d.get("native").cloned();
                self.edit_reasoning(&sid, &s("assistantMessageID"), move |t, native, time| {
                    *t = text;
                    let created = time.as_ref().map(|t| t.created).unwrap_or(c);
                    *time = Some(PartTime {
                        created,
                        completed: Some(c),
                    });
                    if n.is_some() {
                        *native = n;
                    }
                });
            }
            _ => {}
        }
        fx
    }

    pub(super) fn apply_prompt_event(&mut self, ev: &Event) -> Vec<Effect> {
        let fx = Vec::new();
        let sid = ev.session_id().unwrap_or("").to_string();
        let d = &ev.data;
        let s = |k: &str| d.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        match ev.kind.as_str() {
            "permission.asked" => {
                if let Ok(req) = decode_event::<PermissionRequest>(d) {
                    let list = self.permissions.entry(req.session_id.clone()).or_default();
                    if !list.iter().any(|r| r.id == req.id) {
                        list.push(req);
                    }
                }
            }
            "permission.replied" => {
                let rid = s("requestID");
                if let Some(list) = self.permissions.get_mut(&sid) {
                    list.retain(|r| r.id != rid);
                }
            }
            "form.replied" | "form.cancelled" => {
                let fid = s("id");
                self.remove_form(&sid, &fid);
            }
            "form.created" => {
                if let Some(form) = d.get("form").and_then(|f| decode_event::<FormInfo>(f).ok()) {
                    let loc = if form.session_id == "global" {
                        ev.location.clone()
                    } else {
                        None
                    };
                    let list = self.forms.entry(form.session_id.clone()).or_default();
                    if !list.iter().any(|(f, _)| f.id == form.id) {
                        list.push((form, loc));
                    }
                }
            }
            _ => {}
        }
        fx
    }

    pub(super) fn apply_catalog_event(&mut self, ev: &Event) -> Vec<Effect> {
        let mut fx = Vec::new();
        let _sid = ev.session_id().unwrap_or("").to_string();
        let d = &ev.data;
        let s = |k: &str| d.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        // Location-scoped catalog invalidations.
        if let Some(loc) = &ev.location {
            let dir = loc.directory.clone();
            // Catalogs reload only where they were loaded or are loading (`refreshLocation`).
            let cat = match ev.kind.as_str() {
                "provider.updated" => Some(Catalog::Providers),
                "model.updated" => Some(Catalog::Models),
                "agent.updated" => Some(Catalog::Agents),
                "command.updated" => Some(Catalog::Commands),
                "skill.updated" => Some(Catalog::Skills),
                "reference.updated" => Some(Catalog::References),
                "mcp.status.changed" => Some(Catalog::Mcp),
                // The event names only the current branch. Reload the rest: the default branch and provider can
                // change with it, and a read served before the location's VCS provider loaded has neither.
                "vcs.branch.updated" => Some(Catalog::Vcs),
                _ => None,
            };
            if let Some(c) = cat {
                self.refresh_catalog(&mut fx, &dir, c);
            }
            match ev.kind.as_str() {
                "integration.updated" => {
                    self.refresh_catalog(&mut fx, &dir, Catalog::UsageLimits);
                    let catalogs = [Catalog::Integrations, Catalog::Models, Catalog::Providers];
                    if catalogs.iter().any(|c| self.catalog_active(&dir, *c)) {
                        for c in catalogs {
                            fx.push(Effect::Catalog(dir.clone(), c));
                        }
                    }
                }
                "shell.created" => {
                    if let Some(info) = d
                        .get("info")
                        .and_then(|i| decode_event::<ShellInfo>(i).ok())
                    {
                        let ld = self.location_mut(&dir);
                        ld.shells.retain(|s| s.id != info.id);
                        ld.shells.push(info);
                    }
                }
                "shell.exited" | "shell.deleted" => {
                    let id = s("id");
                    if let Some(ld) = self.locations.get_mut(&dir) {
                        ld.shells.retain(|s| s.id != id);
                    }
                }
                _ => {}
            }
        }
        // `credential.updated` reloads every location's integrations; `credential.switched` moves the
        // active credential to the front of its integration's connections and reloads the catalogs.
        if matches!(
            ev.kind.as_str(),
            "credential.updated" | "credential.switched"
        ) {
            let dirs: Vec<String> = self.locations.keys().cloned().collect();
            let integration = d
                .get("integrationID")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let credential = d
                .get("credentialID")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            for dir in dirs {
                self.refresh_catalog(&mut fx, &dir, Catalog::UsageLimits);
                if ev.kind == "credential.updated" {
                    self.refresh_catalog(&mut fx, &dir, Catalog::Integrations);
                    continue;
                }
                if let Some(list) = self.location_mut(&dir).integrations.as_mut() {
                    for i in list
                        .iter_mut()
                        .filter(|i| i.get("id").and_then(|x| x.as_str()) == integration.as_deref())
                    {
                        let Some(connections) =
                            i.get_mut("connections").and_then(|c| c.as_array_mut())
                        else {
                            continue;
                        };
                        let at = connections.iter().position(|c| {
                            c.get("type").and_then(|t| t.as_str()) == Some("credential")
                                && c.get("id").and_then(|x| x.as_str()) == credential.as_deref()
                        });
                        if let Some(at) = at {
                            let active = connections.remove(at);
                            connections.insert(0, active);
                        }
                    }
                }
                if [Catalog::Integrations, Catalog::Models, Catalog::Providers]
                    .iter()
                    .any(|c| self.catalog_active(&dir, *c))
                {
                    fx.push(Effect::Catalog(dir.clone(), Catalog::Models));
                    fx.push(Effect::Catalog(dir, Catalog::Providers));
                }
            }
        }
        fx
    }
}
