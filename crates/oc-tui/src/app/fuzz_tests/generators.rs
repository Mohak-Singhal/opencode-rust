//! Fuzz generators shared by the fuzz tests (second half of the original file).

use super::*;
use serde_json::json;

pub(super) fn event(r: &mut Rng) -> Event {
    let sid = r.pick(SIDS).to_string();
    let mid = r.pick(MIDS).to_string();
    let tid = r.pick(TIDS).to_string();
    let kinds = [
        "session.step.started",
        "session.step.streamed",
        "session.step.ended",
        "session.step.failed",
        "session.text.started",
        "session.text.delta",
        "session.text.delta",
        "session.text.ended",
        "session.reasoning.started",
        "session.reasoning.delta",
        "session.reasoning.ended",
        "session.tool.input.started",
        "session.tool.input.delta",
        "session.tool.input.ended",
        "session.tool.called",
        "session.tool.progress",
        "session.tool.success",
        "session.tool.failed",
        "session.retry.scheduled",
        "session.execution.started",
        "session.execution.succeeded",
        "session.execution.failed",
        "session.execution.interrupted",
        "session.compaction.started",
        "session.compaction.delta",
        "session.compaction.ended",
        "session.compaction.failed",
        "session.inbox.enqueued",
        "session.inbox.delivered",
        "session.inbox.delivery.changed",
        "session.inbox.cancelled",
        "session.renamed",
        "session.usage.updated",
        "session.agent.selected",
        "session.model.selected",
        "session.moved",
        "session.instructions.updated",
        "session.synthetic",
        "session.skill.activated",
        "session.shell.started",
        "session.shell.ended",
        "session.revert.staged",
        "session.revert.cleared",
        "session.revert.committed",
        "session.viewed",
        "session.created",
        "session.deleted",
        "permission.asked",
        "permission.replied",
        "form.created",
        "form.replied",
        "tui.toast.show",
        "vcs.branch.updated",
        "shell.created",
        "shell.exited",
        "server.connected",
    ];
    let kind = r.pick(&kinds).to_string();
    let mut d = json!({ "sessionID": sid, "assistantMessageID": mid, "id": tid });
    let o = d.as_object_mut().unwrap();
    let mut put = |k: &str, v: Value| {
        o.insert(k.into(), v);
    };
    match kind.as_str() {
        "session.step.started" => {
            put(
                "agent",
                json!(r.pick(&["build", "plan", "explore", "", "漢字"])),
            );
            put(
                "model",
                json!({"id": r.pick(&["claude-sonnet", "x", ""]), "providerID": r.pick(&["anthropic", "y"])}),
            );
            put("started", json!(time(r)));
        }
        "session.step.ended" | "session.step.failed" => {
            put(
                "finish",
                json!(r.pick(&["stop", "tool-calls", "error", "length", ""])),
            );
            put("cost", num(r));
            put(
                "tokens",
                json!({"input": num(r), "output": num(r), "reasoning": num(r), "cache": {"read": num(r), "write": num(r)}}),
            );
            put("error", error(r));
        }
        "session.text.delta" | "session.reasoning.delta" | "session.tool.input.delta" => {
            put("delta", json!(text(r)))
        }
        "session.text.ended"
        | "session.reasoning.ended"
        | "session.tool.input.ended"
        | "session.compaction.delta" => put("text", json!(text(r))),
        "session.tool.input.started" => put("name", json!(r.pick(TOOLS))),
        "session.tool.called" => {
            put("input", tool_input(r));
            put("executed", json!(r.chance(50)));
        }
        "session.tool.progress" => put("metadata", metadata(r)),
        "session.tool.success" | "session.tool.failed" => {
            put("metadata", metadata(r));
            put("content", content(r));
            put("error", error(r));
            put("executed", json!(r.chance(50)));
        }
        "session.retry.scheduled" => {
            put("attempt", num(r));
            put("at", json!(time(r)));
            put("error", error(r));
        }
        "session.execution.failed" => put("error", error(r)),
        "session.execution.interrupted" => put("reason", json!(r.pick(&["user", "shutdown", ""]))),
        "session.compaction.started" | "session.compaction.failed" => {
            put("reason", json!(r.pick(&["auto", "manual", ""])));
            if r.chance(50) {
                put("inputID", json!(r.pick(&["msg_u", "msg_c"])));
            }
            put("error", error(r));
        }
        "session.compaction.ended" => {
            put("text", json!(text(r)));
            put("tokens", json!({"input": num(r), "output": num(r)}));
            put("cost", num(r));
        }
        "session.inbox.enqueued" => {
            put("inboxID", json!(r.pick(&["msg_u", "msg_v", "msg_c"])));
            let kind = *r.pick(&["user", "synthetic", "compaction", "x"]);
            let mut payload = json!({"text": text(r)});
            if r.chance(30) {
                payload["files"] = json!([{"uri": text(r), "name": text(r), "mime": "text/plain", "mention": {"start": num(r), "end": num(r), "text": text(r)}}]);
            }
            if r.chance(20) {
                payload["agents"] = json!([{"name": text(r), "mention": {"start": num(r), "end": num(r), "text": text(r)}}]);
            }
            put(
                "item",
                json!({"type": kind, "payload": payload, "delivery": r.pick(&["steer", "queue", ""])}),
            );
        }
        "session.inbox.delivered" | "session.inbox.cancelled" => put(
            "inboxID",
            json!(r.pick(&["msg_u", "msg_v", "msg_c", "msg_1"])),
        ),
        "session.inbox.delivery.changed" => {
            put("inboxID", json!(r.pick(&["msg_u", "msg_v"])));
            put("delivery", json!(r.pick(&["steer", "queue"])));
        }
        "session.renamed" => put("title", json!(text(r))),
        "session.usage.updated" => {
            put("cost", num(r));
            put("tokens", json!({"input": num(r), "output": num(r)}));
        }
        "session.agent.selected" => put("agent", json!(text(r))),
        "session.model.selected" => put(
            "model",
            json!({"id": text(r), "providerID": text(r), "variant": text(r)}),
        ),
        "session.moved" => {
            put("location", json!({"directory": text(r)}));
            put("projectID", json!(text(r)));
            put("subpath", json!(text(r)));
        }
        "session.instructions.updated" => {
            put("text", json!(text(r)));
            put("delta", json!({ text(r): 1 }));
        }
        "session.synthetic" => {
            put("text", json!(text(r)));
            put("description", json!(text(r)));
            put("metadata", metadata(r));
        }
        "session.skill.activated" => {
            put("name", json!(text(r)));
            put("text", json!(text(r)));
        }
        "session.shell.started" | "session.shell.ended" => {
            put(
                "shell",
                json!({"id": r.pick(&["sh_1", "sh_2"]), "command": text(r), "status": r.pick(&["running", "exited", ""]), "exit": num(r), "metadata": {"background": r.chance(30)}}),
            );
            put(
                "output",
                json!({"output": text(r), "cursor": num(r), "size": num(r), "truncated": r.chance(50)}),
            );
        }
        "session.revert.staged" => put(
            "revert",
            json!({"messageID": r.pick(MIDS), "files": [{"file": text(r), "patch": text(r), "additions": num(r), "deletions": num(r)}]}),
        ),
        "session.revert.committed" => put(
            "to",
            json!(r.pick(&["msg_0", "msg_2", "msg_b", "msg_z", ""])),
        ),
        "permission.asked" => {
            put("id", json!(r.pick(&["per_1", "per_2"])));
            put(
                "action",
                json!(r.pick(&[
                    "edit",
                    "bash",
                    "read",
                    "webfetch",
                    "external_directory",
                    "x",
                    ""
                ])),
            );
            put("resources", json!([text(r), text(r)]));
            put("metadata", metadata(r));
            if r.chance(50) {
                put("tool", json!({"messageID": mid, "callID": tid}));
            }
        }
        "permission.replied" => put("requestID", json!(r.pick(&["per_1", "per_2"]))),
        "form.created" => {
            let fields: Vec<Value> = (0..r.below(3))
                .map(|_| {
                    json!({"key": text(r), "type": r.pick(&["boolean", "string", "select", "multiselect", "number", "x"]), "title": text(r), "description": text(r),
                           "options": [{"value": text(r), "label": text(r)}, {"value": text(r)}], "default": value(r, 2)})
                })
                .collect();
            put(
                "form",
                json!({"id": r.pick(&["frm_1", "frm_2"]), "sessionID": r.pick(&["ses_test", "ses_other", "global"]), "title": text(r), "description": text(r), "fields": fields}),
            );
        }
        "form.replied" => put("id", json!(r.pick(&["frm_1", "frm_2"]))),
        "tui.toast.show" => {
            put("message", json!(text(r)));
            put("title", json!(text(r)));
            put(
                "variant",
                json!(r.pick(&["info", "error", "warning", "success", "x"])),
            );
            put("duration", num(r));
        }
        "vcs.branch.updated" => put("branch", json!(text(r))),
        "shell.created" => put(
            "info",
            json!({"id": "sh_1", "command": text(r), "status": "running"}),
        ),
        _ => {}
    }
    let location = if r.chance(20) {
        Some(LocationRef {
            directory: r.pick(&["/work/proj", "/other"]).to_string(),
            workspace_id: None,
        })
    } else {
        None
    };
    Event {
        id: format!("evt_{}", r.pick(&["a", "b", "c", "d", "e"])),
        created: time(r),
        kind,
        location,
        metadata: if r.chance(10) {
            Some(metadata(r))
        } else {
            None
        },
        data: d,
    }
}

/// What a reconnect (or loading older history) does to the current session: the message list is
/// replaced by a fresh page from the server (latest page only, server copies without local
/// revisions), older pages are prepended, the session info and the inbox are re-read.
pub(super) fn reload(a: &mut App, r: &mut Rng) {
    let Some(sid) = a.session_id().map(str::to_string) else {
        return;
    };
    let cur: Vec<Message> = a
        .store
        .messages(&sid)
        .iter()
        .map(|m| Message {
            rev: Default::default(),
            ..m.clone()
        })
        .collect();
    match r.below(7) {
        6 => {
            // Location catalogs re-read after `*.updated` events or a reconnect.
            let loc = a.store.location_mut("/work/proj");
            let mut agents = vec![AgentInfo {
                id: "build".into(),
                name: "build".into(),
                mode: "primary".into(),
                ..Default::default()
            }];
            for _ in 0..r.below(4) {
                agents.push(AgentInfo {
                    id: text(r),
                    name: text(r),
                    mode: (*r.pick(&["primary", "subagent", "all", ""])).into(),
                    hidden: r.chance(20),
                    color: Some(
                        (*r.pick(&["#aé1234", "#ff0000", "red", "", "#zzzzzz", "#12"])).into(),
                    ),
                    description: Some(text(r)),
                    ..Default::default()
                });
            }
            loc.agents = Some(agents);
            loc.models = Some(vec![ModelInfo {
                id: "claude-sonnet".into(),
                provider_id: "anthropic".into(),
                name: text(r),
                variants: vec![ModelVariant { id: text(r) }],
                limit: ModelLimit {
                    context: *r.pick(&[0.0, 1.0, 200000.0, 1e300]),
                    output: 0.0,
                },
                status: "active".into(),
                enabled: true,
                ..Default::default()
            }]);
            loc.providers = Some(vec![ProviderInfo {
                id: "anthropic".into(),
                name: text(r),
                ..Default::default()
            }]);
            loc.mcp = Some(
                (0..r.below(3))
                    .map(|_| McpServer {
                        name: text(r),
                        status: McpStatus {
                            status: (*r.pick(&["connected", "failed", "pending", "x"])).into(),
                            error: Some(text(r)),
                        },
                        ..Default::default()
                    })
                    .collect(),
            );
            loc.vcs = Some(json!({"branch": {"current": text(r), "default": "main"}}));
        }
        0 => {
            // Latest page only.
            let keep = r.below(cur.len() + 1);
            let page: Vec<Message> = cur[cur.len() - keep..].iter().rev().cloned().collect();
            a.store.apply_messages(
                &sid,
                page,
                if r.chance(50) {
                    Some("cursor".into())
                } else {
                    None
                },
            );
        }
        1 => {
            // Same messages, fresh copies.
            a.store
                .apply_messages(&sid, cur.iter().rev().cloned().collect(), None);
        }
        2 => {
            // Some messages gone (reverted / compacted on the server), maybe in a different order.
            let mut page: Vec<Message> = cur.iter().filter(|_| r.chance(70)).cloned().collect();
            if r.chance(30) && page.len() > 1 {
                let i = r.below(page.len());
                let j = r.below(page.len());
                page.swap(i, j);
            }
            page.reverse();
            a.store.apply_messages(&sid, page, None);
        }
        3 => {
            // An older page.
            let older: Vec<Message> = (0..r.below(4))
                .map(|k| Message {
                    id: format!("msg_0{k}"),
                    kind: (*r.pick(&["user", "assistant", "idle", "synthetic"])).into(),
                    text: Some(text(r)),
                    ..Default::default()
                })
                .collect();
            a.store.prepend_messages(&sid, older, None);
        }
        4 => {
            let mut info = a.store.session(&sid).cloned().unwrap_or_default();
            info.title = Some(text(r));
            info.revert = if r.chance(50) {
                Some(Revert {
                    message_id: (*r.pick(MIDS)).into(),
                    ..Default::default()
                })
            } else {
                None
            };
            a.store.remember(info);
        }
        _ => {
            a.store.apply_pending(&sid, Vec::new());
            a.store.evict(&sid);
        }
    }
    a.dirty = true;
}

/// Feed one seed's events and render after every few, catching the first panic with context.
pub(super) fn run_seed(seed: u64, steps: usize) -> Result<(), String> {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut a = setup(&mut r);
    let mut log: Vec<String> = Vec::new();
    let mut queue: std::collections::VecDeque<Event> = Default::default();
    let tail = |log: &[String], n: usize| {
        log.iter()
            .rev()
            .take(n)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    };
    for step in 0..steps {
        if queue.is_empty() && r.chance(25) {
            queue.extend(scenario(&mut r));
        }
        let ev = queue.pop_front().unwrap_or_else(|| event(&mut r));
        log.push(format!("{} {}", ev.kind, ev.data));
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            a.on_sse(crate::api::sse::SseMsg::Event(Box::new(ev)))
        }));
        if res.is_err() {
            return Err(format!(
                "seed {seed} step {step}: panic applying event\n{}",
                tail(&log, 5)
            ));
        }
        if r.chance(8) {
            let res =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| reload(&mut a, &mut r)));
            if res.is_err() {
                return Err(format!(
                    "seed {seed} step {step}: panic reloading messages\n{}",
                    tail(&log, 5)
                ));
            }
        }
        if r.chance(3) {
            a.on_sse(crate::api::sse::SseMsg::Status {
                status: crate::api::sse::ConnStatus::Reconnecting,
                attempt: 1,
                error: Some(text(&mut r)),
            });
        } else if r.chance(3) {
            a.on_sse(crate::api::sse::SseMsg::Status {
                status: crate::api::sse::ConnStatus::Connected,
                attempt: 0,
                error: None,
            });
        }
        if step % 3 == 2 {
            let (w, h) = *r.pick(SIZES);
            if r.chance(5) {
                a.tick();
            }
            if r.chance(10)
                && let Some(sid) = a.session_id().map(str::to_string)
            {
                a.views.entry(sid).or_default().scroll_from_bottom = r.below(200);
            }
            let res =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| render(&mut a, w, h)));
            if res.is_err() {
                return Err(format!(
                    "seed {seed} step {step}: panic rendering {w}x{h}\n{}",
                    tail(&log, 8)
                ));
            }
            // Expand / collapse something that was drawn (tool details, groups, errors, thinking).
            let toggles: Vec<Click> = a
                .hits
                .iter()
                .map(|(_, c)| c.clone())
                .filter(|c| {
                    matches!(
                        c,
                        Click::ToggleGroup(_)
                            | Click::ToggleTool(_)
                            | Click::ToggleError(_)
                            | Click::ToggleThinking(_)
                    )
                })
                .collect();
            if !toggles.is_empty() && r.chance(60) {
                let c = r.pick(&toggles).clone();
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    a.on_click(c.clone())
                }));
                if res.is_err() {
                    return Err(format!("seed {seed} step {step}: panic on click {c:?}"));
                }
            }
        }
    }
    Ok(())
}
