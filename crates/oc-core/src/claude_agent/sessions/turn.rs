//! Running one turn: observing `claude` messages and settling the reply.

use super::super::convert::ToolResult;
use super::super::process::PendingTools;
use super::super::session::Step;
use super::super::sync::Record;
use super::super::{convert, sync};
use super::CANCELLED;
use super::entry::{Continuation, Entry, TurnLog, interrupt};
use super::ports::{Context, EmitFn};
use super::prepare::open;
use super::request::{Request, config_dir, record_key};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Records one Claude message in the turn log (reply parts, tool calls awaiting results) and passes it on.
fn observe_message(
    message: &Value,
    tools: &[Value],
    pending: &PendingTools,
    log: &Mutex<TurnLog>,
    emit_out: &Mutex<Box<EmitFn>>,
) -> Result<(), String> {
    let kind = message
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kind == "system"
        && message.get("subtype").and_then(Value::as_str) == Some("init")
        && !tools.is_empty()
    {
        let connected = message
            .get("mcp_servers")
            .and_then(Value::as_array)
            .is_some_and(|s| {
                s.iter().any(|s| {
                    s.get("name").and_then(Value::as_str) == Some("opencode")
                        && s.get("status").and_then(Value::as_str) == Some("connected")
                })
            });
        if !connected {
            return Err("The OpenCode tool server did not connect to Claude Code".into());
        }
    }
    let top = message.get("parent_tool_use_id").is_none_or(Value::is_null);
    let uuid = message
        .get("uuid")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if kind == "assistant"
        && top
        && !message.get("error").is_some_and(oc_ai::json::truthy)
        && !log.lock().seen.contains(&uuid)
    {
        let mut log = log.lock();
        log.seen.insert(uuid.clone());
        log.message_id = Some(uuid.clone());
        for part in message
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            match part.get("type").and_then(Value::as_str) {
                Some("text") => log.reply.push(json!({ "type": "text", "text": part.get("text").cloned().unwrap_or(Value::Null) })),
                Some("tool_use") => {
                    let full = part.get("name").and_then(Value::as_str).unwrap_or_default();
                    let original = convert::original(full, tools);
                    if original.is_none() && full.starts_with(convert::PREFIX) {
                        // A tool removed after this process started is still on its tool server; answer here so
                        // the turn goes on.
                        let id = part.get("id").and_then(Value::as_str).unwrap_or_default();
                        pending.expect(id, full)?;
                        let removed = json!({ "isError": true, "content": [{ "type": "text", "text": "This tool is no longer available." }] });
                        pending.resolve(id, convert::ToolResult { mcp: removed, replacement: None })?;
                    }
                    let Some(name) = original else { continue };
                    let id = part.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                    pending.expect(&id, full)?;
                    log.waiting.push(id.clone());
                    let mut call = serde_json::Map::new();
                    call.insert("type".into(), json!("tool-call"));
                    call.insert("toolCallId".into(), json!(id));
                    call.insert("toolName".into(), json!(name));
                    if let Some(input) = part.get("input") {
                        call.insert("input".into(), input.clone());
                    }
                    log.reply.push(Value::Object(call));
                }
                _ => {}
            }
        }
    }
    if kind == "user"
        && !uuid.is_empty()
        && let Some(content) = message
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
    {
        let mut log = log.lock();
        for part in content {
            if part.get("type").and_then(Value::as_str) == Some("tool_result") {
                let id = part
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                log.tool_messages.insert(id, uuid.clone());
            }
        }
    }
    let mut emit_out = emit_out.lock();
    emit_out(message);
    Ok(())
}

pub(super) async fn turn(
    ctx: &Context,
    entry: &Arc<Entry>,
    request: &mut Request,
    start: usize,
    continuation: Option<Continuation>,
    cancel: &CancellationToken,
) -> Result<(), String> {
    // Validate before opening a process: a rejected rebuild must not pair an empty process with the old record.
    let has_record = entry.data.lock().record.is_some();
    let content = if request.session_id.is_some() || has_record {
        sync::catch_up(
            &request.prompt,
            continuation.as_ref().map(|c| c.end).unwrap_or(start),
        )?
    } else {
        convert::content(&request.prompt)?
    };
    let live = open(ctx, entry, request, cancel).await?;
    let session = live.session.clone();
    let adds_user = continuation.is_none() || !content.is_empty();
    let user_id = adds_user.then(|| uuid::Uuid::new_v4().to_string());
    let log = Mutex::new(TurnLog::default());
    let (mut completed, mut interrupted, mut started, mut parked) = (false, false, false, false);

    let step: Result<(), String> = async {
        match &continuation {
            None => session.begin(content.clone(), user_id.clone().unwrap_or_default())?,
            Some(continuation) => {
                if let Some(user) = &user_id {
                    session.add_user(content.clone(), user.clone());
                }
                for (id, result) in &continuation.results {
                    live.pending.resolve(id, result.clone())?;
                }
            }
        }
        started = true;
        let tools = request.tools.clone();
        let pending = live.pending.clone();
        let emit_out = request.emit.clone();
        let mut emit = |message: &Value| -> Result<(), String> {
            observe_message(message, &tools, &pending, &log, &emit_out)
        };
        let outcome = tokio::select! {
            outcome = session.read_step(&mut emit, &tools) => outcome?,
            _ = cancel.cancelled() => {
                interrupted = true;
                return Err(CANCELLED.to_string());
            }
        };
        // A failed result becomes an error part, which ends OpenCode's stream and cancels this run before it
        // settles: upstream's turn ends interrupted, so the next prompt continues after the submitted input.
        if let Step::Result(result) = &outcome
            && result_failed(result)
        {
            interrupted = true;
            return Ok(());
        }
        parked = matches!(outcome, Step::Tools);
        completed = true;
        *live.waiting.lock() = if parked {
            Some(log.lock().waiting.clone())
        } else {
            None
        };
        Ok(())
    }
    .await;

    // A tool boundary ends only the OpenCode step; the Claude turn waits for the results. Anything else interrupts and drains it.
    if !parked && let Err(error) = interrupt(entry).await {
        tracing::warn!(%error, "failed to interrupt the Claude turn");
    }
    // Save the record.
    if let Some(session_id) = &request.session_id
        && session.persisted()
        && started
    {
        let previous = entry.data.lock().record.clone();
        let history = (completed || interrupted).then(|| {
            let log = log.lock();
            sync::build_checkpoints(sync::BuildInput {
                prompt: &request.prompt,
                previous: previous.as_ref(),
                user_id: user_id.as_deref(),
                reply: if completed { &log.reply } else { &[] },
                message_id: if completed {
                    log.message_id.as_deref()
                } else {
                    None
                },
                tool_messages: &log.tool_messages,
            })
        });
        let record = Record {
            claude_session_id: session.id.clone(),
            history,
            interrupted: Some(interrupted && !completed),
        };
        entry.data.lock().record = Some(record.clone());
        ctx.storage
            .set(
                &record_key(session_id, config_dir(request)),
                serde_json::to_value(&record).unwrap_or(Value::Null),
            )
            .await;
    }
    step
}

/// Whether a result is a failure (`ClaudeAgentError`: not `success`, `is_error`, or an HTTP error status).
fn result_failed(result: &Value) -> bool {
    let success = result.get("subtype").and_then(Value::as_str) == Some("success");
    let status = if success {
        result.get("api_error_status").and_then(Value::as_f64)
    } else {
        None
    };
    !success
        || result.get("is_error").is_some_and(oc_ai::json::truthy)
        || status.is_some_and(|s| s >= 400.0)
}

/// Whether `error` is a run's cancellation rather than a failure.
pub fn is_cancelled(error: &str) -> bool {
    error == CANCELLED
}
