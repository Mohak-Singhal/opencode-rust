//! Project assistant step, text, reasoning and tool part events.

use serde_json::Map;

use oc_schema::event::SessionEvent;
use oc_schema::message::*;
use oc_schema::types::*;

use super::Run;
use crate::projector::{
    PartMatch, append_part, current_assistant, get_assistant, merge_native, terminal_snapshot,
    update, update_part, with_assistant,
};
use oc_schema::Message;

/// Projects the assistant step and part events; every other event is a no-op here.
pub(super) fn project(r: &Run<'_>) -> anyhow::Result<()> {
    use SessionEvent as E;
    let (c, e, s, created) = (r.c, r.e, r.s, r.created);
    match e.event {
        E::StepStarted {
            assistant_message_id,
            agent,
            model,
            snapshot,
            started,
            ..
        } => step_started(r, assistant_message_id, agent, model, snapshot, *started)?,
        E::StepFirstToken {
            assistant_message_id,
            ..
        } => with_assistant(c, e, s, assistant_message_id, |a| {
            a.time.first_token = Some(created)
        })?,
        E::StepStreamed {
            assistant_message_id,
            ..
        } => with_assistant(c, e, s, assistant_message_id, |a| {
            a.time.streamed = Some(created)
        })?,
        E::StepEnded {
            assistant_message_id,
            finish,
            raw_finish,
            native,
            cost,
            tokens,
            snapshot,
            files,
            ..
        } => with_assistant(c, e, s, assistant_message_id, |a| {
            a.time.completed = Some(created);
            a.finish = Some(*finish);
            a.raw_finish = raw_finish.clone();
            a.native = native.clone();
            a.cost = Some(*cost);
            a.tokens = Some(*tokens);
            terminal_snapshot(a, snapshot, files);
        })?,
        E::StepFailed {
            assistant_message_id,
            error,
            finish,
            raw_finish,
            native,
            cost,
            tokens,
            snapshot,
            files,
            ..
        } => with_assistant(c, e, s, assistant_message_id, |a| {
            a.time.completed = Some(created);
            a.finish = Some(finish.unwrap_or(FinishReason::Error));
            a.raw_finish = raw_finish.clone();
            a.native = native.clone();
            a.error = Some(error.clone());
            a.retry = None;
            if let (Some(cost), Some(tokens)) = (cost, tokens) {
                a.cost = Some(*cost);
                a.tokens = Some(*tokens);
            }
            terminal_snapshot(a, snapshot, files);
        })?,
        E::RetryScheduled {
            assistant_message_id,
            attempt,
            at,
            error,
            ..
        } => with_assistant(c, e, s, assistant_message_id, |a| {
            a.retry = Some(AssistantRetry {
                attempt: *attempt,
                at: *at,
                error: error.clone(),
            })
        })?,
        _ => project_part(r)?,
        _ => {}
    }
    Ok(())
}

/// Projects the text, reasoning and tool part events of an assistant message.
fn project_part(r: &Run<'_>) -> anyhow::Result<()> {
    use SessionEvent as E;
    let (c, e, s, created) = (r.c, r.e, r.s, r.created);
    match e.event {
        E::TextStarted {
            assistant_message_id,
            ..
        } => append_part(
            c,
            e,
            s,
            assistant_message_id,
            AssistantContent::Text {
                text: String::new(),
                native: None,
            },
        )?,
        E::TextEnded {
            assistant_message_id,
            text,
            native,
            ..
        } => update_part(c, e, s, assistant_message_id, PartMatch::Text, |part| {
            end_text(part, text, native)
        })?,
        E::ToolInputStarted {
            assistant_message_id,
            id,
            name,
            ..
        } => append_part(
            c,
            e,
            s,
            assistant_message_id,
            streaming_tool(id, name, created),
        )?,
        E::ToolInputEnded {
            assistant_message_id,
            id,
            text,
            ..
        } => update_part(c, e, s, assistant_message_id, PartMatch::Tool(id), |part| {
            end_tool_input(part, text)
        })?,
        E::ToolCalled {
            assistant_message_id,
            id,
            input,
            executed,
            native,
            ..
        } => update_part(c, e, s, assistant_message_id, PartMatch::Tool(id), |part| {
            call_tool(part, input, *executed, native, created)
        })?,
        E::ToolSuccess {
            assistant_message_id,
            id,
            content,
            metadata,
            executed,
            native,
            ..
        } => update_part(c, e, s, assistant_message_id, PartMatch::Tool(id), |part| {
            complete_tool(part, content, metadata, *executed, native, created)
        })?,
        E::ToolFailed {
            assistant_message_id,
            id,
            error,
            content,
            metadata,
            executed,
            native,
            ..
        } => update_part(c, e, s, assistant_message_id, PartMatch::Tool(id), |part| {
            fail_tool(
                part,
                ToolFailure {
                    error,
                    content,
                    metadata,
                    executed: *executed,
                    native,
                },
                created,
            )
        })?,
        E::ReasoningStarted {
            assistant_message_id,
            native,
            ..
        } => append_part(
            c,
            e,
            s,
            assistant_message_id,
            AssistantContent::Reasoning {
                text: String::new(),
                native: native.clone(),
                time: Some(CompletedTime {
                    created,
                    completed: None,
                }),
            },
        )?,
        E::ReasoningEnded {
            assistant_message_id,
            text,
            native,
            ..
        } => update_part(
            c,
            e,
            s,
            assistant_message_id,
            PartMatch::IncompleteReasoning,
            |part| end_reasoning(part, text, native, created),
        )?,
        _ => {}
    }
    Ok(())
}

/// Restarts an existing assistant message in place, or closes the current one and appends a new assistant.
fn step_started(
    r: &Run<'_>,
    assistant_message_id: &str,
    agent: &str,
    model: &ModelRef,
    snapshot: &Option<String>,
    started: u64,
) -> anyhow::Result<()> {
    let (c, e, s) = (r.c, r.e, r.s);
    if let Some(mut a) = get_assistant(c, e, s, assistant_message_id)? {
        a.agent = agent.to_string();
        a.model = model.clone();
        a.retry = None;
        a.error = None;
        a.finish = None;
        a.raw_finish = None;
        a.native = None;
        a.time = AssistantTime {
            created: started,
            first_token: None,
            streamed: None,
            completed: None,
        };
        if let Some(snap) = snapshot {
            let mut sn = a.snapshot.clone().unwrap_or_default();
            sn.start = Some(snap.clone());
            a.snapshot = Some(sn);
        }
        update(c, e, s, &Message::Assistant(a))?;
        return Ok(());
    }
    if let Some(mut cur) = current_assistant(c, e, s)? {
        cur.retry = None;
        cur.time.completed = Some(r.created);
        update(c, e, s, &Message::Assistant(cur))?;
    }
    r.append(Message::Assistant(Box::new(Assistant {
        id: assistant_message_id.to_string(),
        metadata: r.meta.clone(),
        time: AssistantTime {
            created: started,
            first_token: None,
            streamed: None,
            completed: None,
        },
        agent: agent.to_string(),
        model: model.clone(),
        content: vec![],
        snapshot: snapshot.as_ref().map(|s| AssistantSnapshot {
            start: Some(s.clone()),
            end: None,
            files: None,
        }),
        finish: None,
        raw_finish: None,
        native: None,
        cost: None,
        tokens: None,
        error: None,
        retry: None,
    })))?;
    Ok(())
}

// ---- Assistant part recipes (passed to `update_part`) ----

fn end_text(part: &mut AssistantContent, text: &str, native: &Option<Metadata>) -> bool {
    if let AssistantContent::Text { text: t, native: n } = part {
        *t = text.to_string();
        *n = native.clone();
    }
    true
}

fn streaming_tool(id: &str, name: &str, created: u64) -> AssistantContent {
    AssistantContent::Tool {
        id: id.to_string(),
        name: name.to_string(),
        executed: None,
        native: None,
        state: Box::new(ToolState::Streaming {
            input: String::new(),
        }),
        time: ToolTime {
            created,
            ran: None,
            completed: None,
        },
    }
}

fn end_tool_input(part: &mut AssistantContent, text: &str) -> bool {
    if let AssistantContent::Tool { state: st, .. } = part
        && let ToolState::Streaming { input } = &mut **st
        && input.as_str() != text
    {
        *input = text.to_string();
        true
    } else {
        false
    }
}

fn call_tool(
    part: &mut AssistantContent,
    input: &Metadata,
    executed: bool,
    native: &Option<Metadata>,
    created: u64,
) -> bool {
    if let AssistantContent::Tool {
        executed: ex,
        native: n,
        time,
        state: st,
        ..
    } = part
    {
        *ex = Some(executed);
        *n = native.clone().map(Box::new);
        time.ran = Some(created);
        **st = ToolState::Running {
            input: input.clone(),
            metadata: Map::new(),
        };
    }
    true
}

fn complete_tool(
    part: &mut AssistantContent,
    content: &[ToolContent],
    metadata: &Option<Metadata>,
    executed: bool,
    native: &Option<Metadata>,
    created: u64,
) -> bool {
    let AssistantContent::Tool {
        executed: ex,
        native: n,
        time,
        state: st,
        ..
    } = part
    else {
        return false;
    };
    let ToolState::Running { input, .. } = &mut **st else {
        return false;
    };
    let input = input.clone();
    *ex = Some(executed || *ex == Some(true));
    merge_native(n, native);
    time.completed = Some(created);
    **st = ToolState::Completed {
        input,
        content: content.to_vec(),
        metadata: metadata.clone(),
    };
    true
}

/// The `tool.failed` event fields that end up in the part.
struct ToolFailure<'a> {
    error: &'a SessionError,
    content: &'a Option<Vec<ToolContent>>,
    metadata: &'a Option<Metadata>,
    executed: bool,
    native: &'a Option<Metadata>,
}

fn fail_tool(part: &mut AssistantContent, f: ToolFailure<'_>, created: u64) -> bool {
    let AssistantContent::Tool {
        executed: ex,
        native: n,
        time,
        state: st,
        ..
    } = part
    else {
        return false;
    };
    let input = match &mut **st {
        ToolState::Streaming { .. } => Map::new(),
        ToolState::Running { input, .. } => input.clone(),
        _ => return false,
    };
    *ex = Some(f.executed || *ex == Some(true));
    merge_native(n, f.native);
    time.completed = Some(created);
    **st = ToolState::Error {
        input,
        error: f.error.clone(),
        content: f.content.clone(),
        metadata: f.metadata.clone(),
    };
    true
}

fn end_reasoning(
    part: &mut AssistantContent,
    text: &str,
    native: &Option<Metadata>,
    created: u64,
) -> bool {
    if let AssistantContent::Reasoning {
        text: t,
        native: n,
        time,
    } = part
    {
        *t = text.to_string();
        *time = Some(CompletedTime {
            created: time.map(|t| t.created).unwrap_or(created),
            completed: Some(created),
        });
        if native.is_some() {
            *n = native.clone();
        }
    }
    true
}
