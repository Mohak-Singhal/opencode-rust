//! Gate H7: scripted provider-stream settlement of a parallel tool-call turn where one call dies
//! (`ToolRun::Defect`, upstream a fiber `die`) and a sibling call runs to completion.
//!
//! Each test streams one OpenAI-compatible chat response carrying two parallel tool calls from a
//! local SSE stub through the real `step::attempt` pipeline, then asserts the exact published
//! settlement sequence and the attempt outcome against upstream v2.4.6
//! `packages/core/src/session/runner/step.ts`:
//!
//! - Tool executions publish their own result as they settle (`step.ts:165-175`).
//! - The join races "all done" against "first failure" (`step.ts:209-227`); the first failure
//!   runs `stopTools`, which outside a user stop interrupts every still-running sibling
//!   (`step.ts:122-130`).
//! - `classifyToolExits` reports a die as `failure` and any interrupt as `interrupted`
//!   (`step.ts:450-471`).
//! - Unsettled calls fail with `TOOLS_INTERRUPTED` when anything was interrupted, else with
//!   `toSessionError(defect)` = `{type:"unknown"}` (`step.ts:361-369`, `to-session-error.ts`
//!   fallback), in call (publisher map insertion) order (`publish-stream-event.ts:404-412`).
//! - Only `tools.interrupted && tools.failure` re-raises the defect (`step.ts:418`); a defect
//!   that interrupted nothing settles its own call and the step completes (`step.ts:419-424`).

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::FutureExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use oc_ai::{Client, LLMRequest};
use oc_schema::types::{ModelRef, ToolContent};

use crate::bus::Bus;
use crate::retry::Policy;
use crate::step::{Input, Outcome, Progress, StepError, ToolCall, ToolRun, ToolRunner, attempt};

/// Tool behaviours, keyed by the streamed tool name.
/// - `ok`: settles at once with a success.
/// - `defect`: dies at once.
/// - `slow-defect`: dies after 40 ms, so a sibling `ok` has settled first.
/// - `block`: runs until its cancel token fires, then reports the interruption.
struct Script {
    started: Mutex<Vec<String>>,
    cancelled: Mutex<Vec<String>>,
}

#[async_trait]
impl ToolRunner for Script {
    async fn run(
        &self,
        call: ToolCall,
        _progress: Progress,
        cancel: CancellationToken,
        _stop: oc_tools::Stop,
    ) -> ToolRun {
        self.started.lock().unwrap().push(call.id.clone());
        match call.name.as_str() {
            "defect" => ToolRun::Defect("boom".into()),
            "slow-defect" => {
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                ToolRun::Defect("boom".into())
            }
            "block" => {
                cancel.cancelled().await;
                self.cancelled.lock().unwrap().push(call.id.clone());
                ToolRun::Interrupted
            }
            _ => ToolRun::Ok {
                content: vec![ToolContent::Text {
                    text: format!("{} done", call.id),
                }],
                metadata: None,
                terminal: false,
            },
        }
    }
}

/// One SSE chat-completion response whose single chunk carries `calls` as parallel tool calls.
fn sse_body(calls: &[(&str, &str)]) -> Vec<u8> {
    let tool_calls: Vec<serde_json::Value> = calls
        .iter()
        .enumerate()
        .map(|(index, (id, name))| {
            serde_json::json!({
                "index": index,
                "id": id,
                "type": "function",
                "function": { "name": name, "arguments": "{}" },
            })
        })
        .collect();
    let chunk = serde_json::json!({
        "id": "chatcmpl-h7",
        "object": "chat.completion.chunk",
        "created": 1,
        "model": "gpt-test",
        "choices": [{
            "index": 0,
            "delta": { "tool_calls": tool_calls },
            "finish_reason": "tool_calls",
        }],
    });
    format!("data: {chunk}\n\ndata: [DONE]\n\n").into_bytes()
}

/// A settlement-relevant event: `(type, tool call id or "", error type, error message)`.
type Settled = (String, String, String, String);

struct Run {
    result: Result<Outcome, StepError>,
    settled: Vec<Settled>,
    started: Vec<String>,
    cancelled: Vec<String>,
}

async fn run_turn(calls: &[(&str, &str)]) -> Run {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let body = sse_body(calls);
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut chunk = [0u8; 4096];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = socket.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..n]);
        }
        let headers = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        socket.write_all(headers.as_bytes()).await.unwrap();
        socket.write_all(&body).await.unwrap();
        socket.shutdown().await.unwrap();
    });

    let route = oc_ai::Route::new(
        "h7-settlement-openai-chat",
        oc_ai::protocols::openai_chat::protocol(),
        oc_ai::Endpoint::new(Some(&origin), "/chat/completions"),
        oc_ai::route::Framing::SseWithDone,
    )
    .initial_provider("openai", Some("openai"));
    let request = LLMRequest::new(route.model("gpt-test").unwrap()).prompt("run the tools");

    let db = oc_storage::Database::memory().unwrap();
    db.with(|conn| {
        conn.execute_batch(
            "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]');
             INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated)
               VALUES ('ses_h7s', 'global', 'h7s', '/', '2.4.6', 1, 1);",
        )
    })
    .unwrap();
    let bus = Bus::new(db);
    let mut events = bus.subscribe();
    let script = Arc::new(Script {
        started: Mutex::new(Vec::new()),
        cancelled: Mutex::new(Vec::new()),
    });
    let mut retry = Policy::default();

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        attempt(Input {
            bus: bus.clone(),
            client: Client::with_http_client(reqwest::Client::new()),
            session_id: "ses_h7s".into(),
            assistant_message_id: "msg_h7s".into(),
            agent: "build".into(),
            model: ModelRef {
                id: "gpt-test".into(),
                provider_id: "openai".into(),
                variant: None,
            },
            provider_metadata_key: "openai".into(),
            cost: vec![],
            request,
            tool_choice_none: false,
            tools: script.clone(),
            snapshots: None,
            recover_continuation: false,
            retry: &mut retry,
            cancel: CancellationToken::new(),
            location_closed: Arc::new(|| false),
            interruption: None,
            handoff_prepared: None,
            retry_attempt: None,
            retry_hook: None,
            http_hook: None,
            web_socket: None,
            recover_overflow: Box::new(|| async { false }.boxed()),
            recover_media: None,
            recover_signature: Box::new(|| async { false }.boxed()),
            sends_empty_signature: false,
        }),
    )
    .await
    .expect("the attempt must not wait on a stopped sibling");
    server.await.unwrap();

    let mut settled = Vec::new();
    while let Ok(event) = events.try_recv() {
        let kind = event.kind.as_str();
        if !matches!(
            kind,
            "session.tool.called"
                | "session.tool.success"
                | "session.tool.failed"
                | "session.step.ended"
                | "session.step.failed"
        ) {
            continue;
        }
        let field = |path: &[&str]| {
            let mut v = &event.data;
            for key in path {
                v = &v[*key];
            }
            v.as_str().unwrap_or_default().to_string()
        };
        settled.push((
            kind.to_string(),
            field(&["id"]),
            field(&["error", "type"]),
            field(&["error", "message"]),
        ));
    }
    let started = script.started.lock().unwrap().clone();
    let cancelled = script.cancelled.lock().unwrap().clone();
    Run {
        result,
        settled,
        started,
        cancelled,
    }
}

fn ev(kind: &str, id: &str, error_type: &str, message: &str) -> Settled {
    (
        format!("session.{kind}"),
        id.to_string(),
        error_type.to_string(),
        message.to_string(),
    )
}

fn describe(result: &Result<Outcome, StepError>) -> String {
    match result {
        Ok(Outcome::Completed { needs_continuation }) => {
            format!("Completed {{ needs_continuation: {needs_continuation} }}")
        }
        Ok(_) => "Ok(other outcome)".into(),
        Err(e) => format!("Err({e:?})"),
    }
}

/// A defect that lands after its sibling completed interrupts nothing: upstream settles the
/// sibling's success as it happens, fails only the dead call with `{type:"unknown"}` at the join,
/// ends the step normally and continues the turn. Checked with the defect first and second in
/// call order so the result follows settlement timing, not call position.
#[tokio::test]
async fn stream_defect_after_sibling_completion_settles_in_order_and_completes() {
    for (defect_first, calls) in [
        (true, [("call_a", "slow-defect"), ("call_b", "ok")]),
        (false, [("call_a", "ok"), ("call_b", "slow-defect")]),
    ] {
        let (dead, done) = if defect_first {
            ("call_a", "call_b")
        } else {
            ("call_b", "call_a")
        };
        let run = run_turn(&calls).await;
        assert_eq!(
            run.started,
            vec!["call_a".to_string(), "call_b".to_string()],
            "{calls:?}: both calls start, in call order"
        );
        assert_eq!(
            run.settled,
            vec![
                ev("tool.called", "call_a", "", ""),
                ev("tool.called", "call_b", "", ""),
                ev("tool.success", done, "", ""),
                ev("tool.failed", dead, "unknown", "boom"),
                ev("step.ended", "", "", ""),
            ],
            "{calls:?}: settlement sequence"
        );
        assert!(
            matches!(
                run.result,
                Ok(Outcome::Completed {
                    needs_continuation: true
                })
            ),
            "{calls:?}: upstream step.ts:418-424 completes the step (defect not re-raised without an interrupt), got {}",
            describe(&run.result)
        );
        assert!(run.cancelled.is_empty(), "{calls:?}: nothing interrupted");
    }
}

/// A defect that lands while its sibling still runs trips the first-failure watcher, which
/// interrupts the sibling (no user stop). Both calls then fail as interrupted in call order, the
/// step fails as interrupted, and the defect is re-raised (`step.ts:418`).
#[tokio::test]
async fn stream_defect_before_sibling_completion_interrupts_sibling_and_raises() {
    for (defect_first, calls) in [
        (true, [("call_a", "defect"), ("call_b", "block")]),
        (false, [("call_a", "block"), ("call_b", "defect")]),
    ] {
        let sibling = if defect_first { "call_b" } else { "call_a" };
        let run = run_turn(&calls).await;
        assert_eq!(
            run.settled,
            vec![
                ev("tool.called", "call_a", "", ""),
                ev("tool.called", "call_b", "", ""),
                ev(
                    "tool.failed",
                    "call_a",
                    "aborted",
                    "Tool execution interrupted"
                ),
                ev(
                    "tool.failed",
                    "call_b",
                    "aborted",
                    "Tool execution interrupted"
                ),
                ev("step.failed", "", "aborted", "Step interrupted"),
            ],
            "{calls:?}: settlement sequence"
        );
        assert!(
            matches!(&run.result, Err(StepError::Defect(e)) if e.to_string() == "boom"),
            "{calls:?}: the defect propagates, got {}",
            describe(&run.result)
        );
        assert_eq!(
            run.cancelled,
            vec![sibling.to_string()],
            "{calls:?}: the running sibling is interrupted by the first failure"
        );
    }
}
