//! Transport: applying outputs, running jobs, the event stream connection, and hydration.

use super::boot::err_text;
use super::{HydrateMode, Hydration, LOCAL_REPLAY_ROW_LIMIT, Msg, Runtime, Sink2};
use crate::api::sse::SseParser;
use crate::api::types::Event;
use crate::mini::footer::FooterEvent;
use crate::mini::subagents::{Job, JobResult};
use crate::mini::transport::{Out, Transport};
use crate::mini::types::{EntryKind, StreamCommit};
use futures::StreamExt;
use serde_json::Value;

impl Runtime {
    pub(super) fn apply_outs(&mut self) {
        let Some(t) = self.transport.as_mut() else {
            return;
        };
        let outs = t.take();
        let remembered = std::mem::take(&mut t.remembered);
        for c in remembered {
            self.remember_local(c);
        }
        for o in outs {
            match o {
                Out::Commit(c) => self.footer.append(*c),
                Out::Patch(p) => self.footer.event(FooterEvent::Patch(p)),
                Out::View(v) => self.footer.event(FooterEvent::View(v)),
                Out::Subagent(s) => self.footer.event(FooterEvent::Subagent(s)),
                Out::Queued(q) => self.footer.event(FooterEvent::QueuedPrompts(q)),
                Out::Title(t) => {
                    self.session_title = Some(t.clone());
                    self.set_title(Some(&t));
                }
                Out::CatalogRefresh => self.load_catalog(true),
                Out::Job(j) => self.run_job(j),
            }
        }
    }

    /// `rememberLocal(commit)`.
    pub(super) fn remember_local(&mut self, commit: StreamCommit) {
        if let Some(last) = self.local_rows.last()
            && matches!(commit.kind, EntryKind::Assistant | EntryKind::Reasoning)
            && last.kind == commit.kind
            && last.source == commit.source
            && last.message_id == commit.message_id
            && last.part_id == commit.part_id
            && last.tool == commit.tool
        {
            *self
                .local_rows
                .last_mut()
                .expect("local_rows.last() was Some above") = commit;
            return;
        }
        self.local_rows.push(commit);
        if self.local_rows.len() > LOCAL_REPLAY_ROW_LIMIT {
            let n = self.local_rows.len() - LOCAL_REPLAY_ROW_LIMIT;
            self.local_rows.drain(..n);
        }
    }

    fn run_job(&self, job: Job) {
        let client = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = match job {
                Job::HydrateChild(sid) => {
                    let (m, i) = tokio::join!(client.messages(&sid, 80, None), client.inbox(&sid));
                    match (m, i) {
                        (Ok(m), Ok(i)) => JobResult::Child {
                            session_id: sid,
                            messages_desc: m.data,
                            inbox: i
                                .into_iter()
                                .map(|x| serde_json::to_value(x).unwrap_or(Value::Null))
                                .collect(),
                        },
                        _ => JobResult::ChildFailed(sid),
                    }
                }
                Job::HydrateBlockers(sid) => {
                    let (p, f) =
                        tokio::join!(client.session_permissions(&sid), client.session_forms(&sid));
                    JobResult::Blockers {
                        session_id: sid,
                        permissions: p.unwrap_or_default(),
                        forms: f.unwrap_or_default(),
                    }
                }
                Job::Discover(sid) => {
                    let mut lineage = Vec::new();
                    let mut current = sid.clone();
                    let mut ok = true;
                    for _ in 0..100 {
                        match client.session_get(&current).await {
                            Ok(s) => {
                                let parent = s.parent_id.clone();
                                lineage.push(s);
                                match parent {
                                    Some(p) if !lineage.iter().any(|l| l.id == p) => current = p,
                                    _ => break,
                                }
                            }
                            Err(_) => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok {
                        JobResult::Discovered {
                            session_id: sid,
                            lineage,
                        }
                    } else {
                        JobResult::DiscoverFailed(sid)
                    }
                }
                Job::Family(owner) => {
                    let sessions = client
                        .session_list(&[
                            ("parentID", owner.clone()),
                            ("limit", "100".into()),
                            ("order", "desc".into()),
                        ])
                        .await
                        .map(|p| p.data)
                        .unwrap_or_default();
                    JobResult::Family { owner, sessions }
                }
            };
            let _ = tx.send(Msg::Job(result));
        });
    }

    /// Start the event stream (`ensureStream` → `createSessionTransport` → `connect`).
    pub(super) fn ensure_stream(&mut self) {
        if self.transport.is_some() || self.session_id.is_empty() || self.footer.is_closed() {
            return;
        }
        let mut t = Transport::new(
            &self.session_id,
            Some(self.location.clone()),
            self.settings.thinking,
            self.settings.tools,
            self.replay,
        );
        for p in &self.providers {
            for (id, m) in &p.models {
                if let Some(c) = m.context {
                    t.context_limits.insert(format!("{}\u{0}{id}", p.id), c);
                }
            }
        }
        self.transport = Some(t);
        self.connect();
    }

    pub(super) fn connect(&mut self) {
        self.generation += 1;
        let generation = self.generation;
        self.booting = true;
        self.buffered.clear();
        if let Some(h) = self.connect_task.take() {
            h.abort();
        }
        let client = self.client.clone();
        let tx = self.tx.clone();
        self.connect_task = Some(tokio::spawn(async move {
            let resp = match client.event_stream().await {
                Ok(r) => r,
                Err(_) => {
                    let _ = tx.send(Msg::Disconnected(generation));
                    return;
                }
            };
            let mut stream = resp.bytes_stream();
            let mut parser = SseParser::default();
            let mut first = true;
            while let Some(chunk) = stream.next().await {
                let Ok(chunk) = chunk else { break };
                for data in parser.feed(&String::from_utf8_lossy(&chunk)) {
                    let Ok(ev) = serde_json::from_str::<Event>(&data) else {
                        continue;
                    };
                    if first {
                        first = false;
                        if ev.kind != "server.connected" {
                            let _ = tx.send(Msg::Disconnected(generation));
                            return;
                        }
                        let _ = tx.send(Msg::Connected(generation));
                        continue;
                    }
                    if tx.send(Msg::SseEvent(generation, Box::new(ev))).is_err() {
                        return;
                    }
                }
            }
            let _ = tx.send(Msg::Disconnected(generation));
        }));
    }

    pub(super) fn hydrate(&mut self, mode: HydrateMode) {
        let client = self.client.clone();
        let tx = self.tx.clone();
        let sid = self.session_id.clone();
        let dir = self.location.clone();
        let limit = self.replay_limit;
        let generation = self.generation;
        self.hydrating = true;
        tokio::spawn(async move {
            let result: Result<Hydration, String> = async {
                let (messages, inbox, permissions, forms, globals, active) = tokio::join!(
                    client.messages(&sid, limit, None),
                    client.inbox(&sid),
                    client.session_permissions(&sid),
                    client.session_forms(&sid),
                    client.forms(Some(&dir)),
                    client.session_active(),
                );
                let mut projected = messages.map_err(|e| err_text(&e))?.data;
                projected.reverse();
                let permissions = permissions.map_err(|e| err_text(&e))?;
                // `resolvePermissionSources`: fetch messages of tool-sourced permissions.
                let mut ids: Vec<String> = Vec::new();
                for p in &permissions {
                    if let Some(s) = &p.source
                        && s.get("type").and_then(|t| t.as_str()) == Some("tool")
                        && let Some(m) = s.get("messageID").and_then(|m| m.as_str())
                        && !ids.iter().any(|i| i == m)
                    {
                        ids.push(m.to_string());
                    }
                }
                let mut sources = Vec::new();
                for id in ids {
                    if let Ok(m) = client.message_get(&sid, &id).await {
                        sources.push(m);
                    }
                }
                Ok(Hydration {
                    projected,
                    inbox: inbox
                        .map_err(|e| err_text(&e))?
                        .into_iter()
                        .map(|i| serde_json::to_value(i).unwrap_or(Value::Null))
                        .collect(),
                    permissions,
                    sources,
                    forms: forms.map_err(|e| err_text(&e))?,
                    globals: globals.ok().map(|g| (g, dir.clone())),
                    active: active.unwrap_or(Value::Object(Default::default())),
                })
            }
            .await;
            let _ = tx.send(Msg::Hydrated(generation, mode, Box::new(result)));
        });
    }

    pub(super) fn on_hydrated(&mut self, mode: HydrateMode, h: Hydration) {
        self.hydrating = false;
        let Some(t) = self.transport.as_mut() else {
            return;
        };
        match mode {
            HydrateMode::Connect => {
                let render = if t.initial { self.replay } else { true };
                let reconnect = !t.initial;
                t.hydrate(
                    &h.projected,
                    &h.inbox,
                    h.permissions,
                    &h.sources,
                    h.forms,
                    h.globals,
                    &h.active,
                    render,
                    reconnect,
                );
                t.initial = false;
                let idle = !t.root_active && !reconnect;
                self.apply_outs();
                if idle {
                    let mut sink = Sink2 {
                        split: &mut self.split,
                    };
                    self.footer.idle(&mut sink);
                }
                let buffered = std::mem::take(&mut self.buffered);
                let loc = self.location.clone();
                if let Some(t) = self.transport.as_mut() {
                    for e in &buffered {
                        t.apply(e, Some(&loc));
                    }
                    t.connected = true;
                }
                self.booting = false;
                self.apply_outs();
                self.load_catalog(true);
                self.pump_queue();
            }
            HydrateMode::Resize => {
                t.buffering = true;
                t.hydrate(
                    &h.projected,
                    &h.inbox,
                    h.permissions,
                    &h.sources,
                    h.forms,
                    h.globals,
                    &h.active,
                    true,
                    false,
                );
                t.buffering = false;
                let rows = self.local_rows.clone();
                let replayed = self
                    .transport
                    .as_mut()
                    .map(|t| t.replay_local(&rows))
                    .unwrap_or_default();
                self.apply_outs();
                for c in replayed {
                    self.footer.append(c);
                }
                self.replaying = false;
                let buffered = std::mem::take(&mut self.replay_buffer);
                let loc = self.location.clone();
                if let Some(t) = self.transport.as_mut() {
                    for e in &buffered {
                        t.apply(e, Some(&loc));
                    }
                }
                self.apply_outs();
                let mut sink = Sink2 {
                    split: &mut self.split,
                };
                self.footer.idle(&mut sink);
            }
        }
    }

    pub(super) fn on_event(&mut self, ev: Event) {
        if self.booting {
            self.buffered.push(ev);
            return;
        }
        if self.replaying {
            self.replay_buffer.push(ev);
            return;
        }
        let loc = self.location.clone();
        if let Some(t) = self.transport.as_mut() {
            t.apply(&ev, Some(&loc));
        }
        self.apply_outs();
        self.check_shell();
    }
}
