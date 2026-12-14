//! Unit tests for `step`.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

/// A tool runner driven by per-call scripts: each entry is (name, behavior).
/// Behaviors: "decline" | "defect" | "fail" | "ok" | "block" (blocks until its
/// cancel token fires, then records that it was cancelled). Shared flags let
/// tests observe sibling cancellation without releasing any gate.
struct Scripted {
    started: Arc<std::sync::Mutex<Vec<String>>>,
    completed: Arc<std::sync::Mutex<Vec<String>>>,
    cancelled: Arc<std::sync::Mutex<Vec<String>>>,
    block_released: Arc<AtomicBool>,
    interrupt_released: Arc<AtomicBool>,
}

impl Scripted {
    fn new() -> Scripted {
        Scripted {
            started: Arc::new(std::sync::Mutex::new(Vec::new())),
            completed: Arc::new(std::sync::Mutex::new(Vec::new())),
            cancelled: Arc::new(std::sync::Mutex::new(Vec::new())),
            block_released: Arc::new(AtomicBool::new(false)),
            interrupt_released: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[async_trait]
impl ToolRunner for Scripted {
    async fn run(
        &self,
        call: ToolCall,
        _progress: Progress,
        cancel: CancellationToken,
        stop: oc_tools::Stop,
    ) -> ToolRun {
        let call_name = call.name.clone();
        self.started.lock().unwrap().push(call_name.clone());
        let result = match call.name.as_str() {
            "decline" => ToolRun::Declined { question: None },
            "defect" => ToolRun::Defect("boom".into()),
            "delayed-defect" => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                ToolRun::Defect("boom".into())
            }
            "fail" => ToolRun::Failed {
                error: SessionError::new("tool.execution", "nope"),
                metadata: None,
            },
            // Registers a stop listener (so a user stop is cooperative) but never
            // settles on it: only the cancel token ends it. Exercises grace expiry.
            "deaf" => {
                let _listener = stop.listen().expect("deaf tool listener");
                let cancelled = self.cancelled.clone();
                let name = call.name.clone();
                cancel.cancelled().await;
                cancelled.lock().unwrap().push(name);
                ToolRun::Interrupted
            }
            // Returns Interrupted once the test releases it (handoff trip test).
            "interrupt" => {
                let released = self.interrupt_released.clone();
                loop {
                    if released.load(Ordering::Relaxed) {
                        return ToolRun::Interrupted;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            }
            "cooperative" => {
                let listener = stop.listen().expect("cooperative tool listener");
                let cancelled = self.cancelled.clone();
                let name = call.name.clone();
                tokio::select! {
                    _ = listener.stopped() => ToolRun::Ok {
                        content: vec![],
                        metadata: None,
                        terminal: false,
                    },
                    _ = cancel.cancelled() => {
                        cancelled.lock().unwrap().push(name);
                        ToolRun::Interrupted
                    }
                }
            }
            "block" => {
                let released = self.block_released.clone();
                let cancelled = self.cancelled.clone();
                let name = call.name.clone();
                let fut = async move {
                    loop {
                        if released.load(Ordering::Relaxed) {
                            return ToolRun::Ok {
                                content: vec![],
                                metadata: None,
                                terminal: false,
                            };
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }
                };
                tokio::select! {
                    run = fut => run,
                    _ = cancel.cancelled() => {
                        cancelled.lock().unwrap().push(name);
                        ToolRun::Interrupted
                    }
                }
            }
            _ => ToolRun::Ok {
                content: vec![],
                metadata: None,
                terminal: false,
            },
        };
        self.completed.lock().unwrap().push(call_name);
        result
    }
}

fn calls(names: &[&str]) -> Vec<ToolCall> {
    names
        .iter()
        .enumerate()
        .map(|(i, name)| ToolCall {
            id: format!("call-{i}-{name}"),
            name: name.to_string(),
            input: serde_json::Value::Null,
        })
        .collect()
}

/// Drains `runs` against `watch` exactly like attempt_inner's join section:
/// first Declined/Defect (or non-handoff Interrupted) stops the siblings.
async fn join_runs(runs: &mut [Run], handoff: bool) -> Vec<ToolRun> {
    use futures::StreamExt;
    start_tools(runs);
    let tokens: Vec<CancellationToken> = runs.iter().map(|r| r.cancel.clone()).collect();
    let mut watch: futures::stream::FuturesUnordered<
        futures::future::BoxFuture<'static, (usize, ToolRun)>,
    > = futures::stream::FuturesUnordered::new();
    for (index, r) in runs.iter_mut().enumerate() {
        let handle = r.handle.take();
        watch.push(
            async move {
                let run = match handle {
                    None => ToolRun::Interrupted,
                    Some(handle) => match handle.await {
                        Ok(run) => run,
                        Err(e) if e.is_panic() => ToolRun::Defect(panic_message(e.into_panic())),
                        Err(_) => ToolRun::Interrupted,
                    },
                };
                (index, run)
            }
            .boxed(),
        );
    }
    let mut slots: Vec<Option<ToolRun>> = Vec::new();
    slots.resize_with(runs.len(), || None);
    let mut finished = 0usize;
    while finished < runs.len() {
        let Some((index, run)) = watch.next().await else {
            break;
        };
        finished += 1;
        let trips = matches!(run, ToolRun::Declined { .. } | ToolRun::Defect(_))
            || (!handoff && matches!(run, ToolRun::Interrupted));
        slots[index] = Some(run);
        if trips && finished < runs.len() {
            stop_tools(runs, false);
            for t in &tokens {
                t.cancel();
            }
            while let Some((i, r)) = watch.next().await {
                slots[i] = Some(r);
            }
            break;
        }
    }
    slots
        .into_iter()
        .map(|slot| slot.unwrap_or(ToolRun::Interrupted))
        .collect()
}

fn runs_for(runner: &Arc<Scripted>, names: &[&str]) -> Vec<Run> {
    calls(names)
        .into_iter()
        .map(|call| {
            let cancel = CancellationToken::new();
            let stop = oc_tools::Stop::new();
            let runner2 = runner.clone();
            let c = cancel.clone();
            let st = stop.clone();
            let task = async move { runner2.run(call, Arc::new(|_| {}), c, st).await }.boxed();
            Run {
                task: Some(task),
                handle: None,
                id: format!("id-{}", names.first().copied().unwrap_or("")),
                cancel,
                stop,
            }
        })
        .collect()
}

#[tokio::test]
async fn step_declined_tool_stops_running_sibling() {
    let runner = Arc::new(Scripted::new());
    let mut runs = runs_for(&runner, &["block", "decline"]);
    let results = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        join_runs(&mut runs, false),
    )
    .await
    .expect("step must not wait for the blocked sibling");
    assert!(
        runner
            .cancelled
            .lock()
            .unwrap()
            .iter()
            .any(|n| n == "block"),
        "blocked sibling was cancelled: {:?}",
        runner.cancelled.lock().unwrap()
    );
    assert!(
        results
            .iter()
            .any(|r| matches!(r, ToolRun::Declined { .. })),
        "decline classified"
    );
}

#[tokio::test]
async fn step_defect_tool_stops_running_sibling() {
    let runner = Arc::new(Scripted::new());
    let mut runs = runs_for(&runner, &["block", "defect"]);
    let results = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        join_runs(&mut runs, false),
    )
    .await
    .expect("step must not wait for the blocked sibling");
    assert!(
        runner
            .cancelled
            .lock()
            .unwrap()
            .iter()
            .any(|n| n == "block"),
        "blocked sibling was cancelled on defect"
    );
    assert!(results.iter().any(|r| matches!(r, ToolRun::Defect(_))));
}

#[tokio::test]
async fn step_failed_tool_does_not_stop_sibling() {
    let runner = Arc::new(Scripted::new());
    let mut runs = runs_for(&runner, &["fail", "ok"]);
    let results = join_runs(&mut runs, false).await;
    assert!(
        runner.cancelled.lock().unwrap().is_empty(),
        "ordinary failure must not cancel siblings: {:?}",
        runner.cancelled.lock().unwrap()
    );
    assert!(results.iter().any(|r| matches!(r, ToolRun::Failed { .. })));
    assert!(results.iter().any(|r| matches!(r, ToolRun::Ok { .. })));
}

async fn wait_for_started(runner: &Scripted, count: usize) {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if runner.started.lock().unwrap().len() >= count {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("tool calls started");
}

async fn collect_runs(runs: &mut [Run]) -> Vec<ToolRun> {
    let handles: Vec<_> = runs
        .iter_mut()
        .filter_map(|run| run.handle.take())
        .collect();
    tokio::time::timeout(std::time::Duration::from_secs(2), async move {
        let mut results = Vec::with_capacity(handles.len());
        for handle in handles {
            results.push(handle.await.expect("tool task must not panic"));
        }
        results
    })
    .await
    .expect("cancelled tools settle promptly")
}

#[tokio::test]
async fn user_stop_cooperates_with_listeners_and_interrupts_other_tools() {
    let runner = Arc::new(Scripted::new());
    let mut runs = runs_for(&runner, &["cooperative", "block"]);
    start_tools(&mut runs);
    wait_for_started(&runner, 2).await;

    assert!(
        !stop_tools(&mut runs, true),
        "a registered stop listener means the stop is cooperative"
    );
    let results = collect_runs(&mut runs).await;
    assert!(
        results
            .iter()
            .any(|result| matches!(result, ToolRun::Ok { .. }))
    );
    assert!(
        results
            .iter()
            .any(|result| matches!(result, ToolRun::Interrupted))
    );
    assert_eq!(
        *runner.cancelled.lock().unwrap(),
        vec!["block".to_string()],
        "only the non-listening sibling is immediately interrupted"
    );
}

#[tokio::test]
async fn non_user_teardown_interrupts_even_cooperative_tools() {
    let runner = Arc::new(Scripted::new());
    let mut runs = runs_for(&runner, &["cooperative", "block"]);
    start_tools(&mut runs);
    wait_for_started(&runner, 2).await;

    assert!(
        stop_tools(&mut runs, false),
        "teardown interrupts every tool immediately"
    );
    let results = collect_runs(&mut runs).await;
    assert_eq!(results.len(), 2);
    assert!(
        results
            .iter()
            .all(|result| matches!(result, ToolRun::Interrupted))
    );
    let mut cancelled = runner.cancelled.lock().unwrap().clone();
    cancelled.sort();
    assert_eq!(
        cancelled,
        vec!["block".to_string(), "cooperative".to_string()]
    );
}

#[tokio::test]
async fn stopping_before_start_never_runs_queued_tool_futures() {
    let runner = Arc::new(Scripted::new());
    let mut runs = runs_for(&runner, &["ok", "block"]);
    assert!(stop_tools(&mut runs, false));
    start_tools(&mut runs);
    assert!(runner.started.lock().unwrap().is_empty());
    assert!(runs.iter().all(|run| run.handle.is_none()));
}

#[tokio::test]
async fn step_user_stop_lets_listening_tool_settle_cooperatively() {
    // A run whose stop listener is registered: stop_tools(user=true) must
    // trigger it and report cooperative (no immediate cancel).
    let stop = oc_tools::Stop::new();
    let listener = stop.listen().expect("listener");
    assert!(stop.trigger(), "trigger reports a waiting listener");
    // Listener resolves (would settle its own call).
    let mut fut = Box::pin(listener.stopped());
    assert!(matches!(
        fut.as_mut()
            .poll(&mut Context::from_waker(&futures::task::noop_waker())),
        Poll::Ready(())
    ));
    assert!(
        stop.listen().is_some(),
        "late listen still available (already triggered)"
    );
}

// ---- production join (`join_tool_runs`, extracted from `attempt_inner`) ----

#[tokio::test]
async fn production_grace_expiry_interrupts_a_deaf_sibling() {
    // Paused clock: the 5s cooperative-stop grace is virtual time. A user stop
    // cooperates with listening tools (`stop_tools` returns false), but `deaf`
    // never settles on its listener, so grace expiry must interrupt it via its
    // cancel token; the non-listening sibling is interrupted immediately.
    tokio::time::pause();
    let runner = Arc::new(Scripted::new());
    let mut runs = runs_for(&runner, &["deaf", "block"]);
    start_tools(&mut runs);
    let cancel = CancellationToken::new();
    let join_cancel = cancel.clone();
    let join = tokio::spawn(async move {
        join_tool_runs(&mut runs, &join_cancel, false, &|| true, &|| false).await
    });
    wait_for_started(&runner, 2).await;
    cancel.cancel();
    let outcome = join.await.expect("join task");
    assert!(outcome.interrupted_while_waiting);
    assert_eq!(outcome.results.len(), 2);
    assert!(
        outcome
            .results
            .iter()
            .all(|r| matches!(r, ToolRun::Interrupted)),
        "results mismatch"
    );
    let mut cancelled = runner.cancelled.lock().unwrap().clone();
    cancelled.sort();
    assert_eq!(cancelled, vec!["block".to_string(), "deaf".to_string()]);
}

#[tokio::test]
async fn production_decline_trips_grace_and_listening_sibling_settles_uninterrupted() {
    let runner = Arc::new(Scripted::new());
    let mut runs = runs_for(&runner, &["decline", "cooperative"]);
    start_tools(&mut runs);
    let cancel = CancellationToken::new();
    let outcome = join_tool_runs(&mut runs, &cancel, false, &|| true, &|| false).await;
    assert!(!outcome.interrupted_while_waiting);
    assert!(
        matches!(outcome.results[0], ToolRun::Declined { .. }),
        "first result must be the decline"
    );
    assert!(
        matches!(outcome.results[1], ToolRun::Ok { .. }),
        "cooperative sibling must settle Ok"
    );
    assert!(
        runner.cancelled.lock().unwrap().is_empty(),
        "cooperative sibling settled inside the grace window, never interrupted: {:?}",
        runner.cancelled.lock().unwrap()
    );
}

#[tokio::test]
async fn production_defect_and_sibling_completion_settle_in_call_order() {
    // Simultaneous completion/failure: a defect trips the stop, but a
    // sibling that settles Ok inside the cooperative grace keeps its Ok
    // result, and results stay in call order regardless of which lands
    // first (defect-first and completion-first orderings).
    for names in [
        &["defect", "cooperative"][..],
        &["cooperative", "defect"][..],
    ] {
        let runner = Arc::new(Scripted::new());
        let mut runs = runs_for(&runner, names);
        start_tools(&mut runs);
        let cancel = CancellationToken::new();
        let outcome = join_tool_runs(&mut runs, &cancel, false, &|| true, &|| false).await;
        assert!(!outcome.interrupted_while_waiting, "{names:?}");
        for (slot, name) in outcome.results.iter().zip(names.iter()) {
            if *name == "defect" {
                assert!(
                    matches!(slot, ToolRun::Defect(m) if m == "boom"),
                    "{names:?}: defect slot must preserve the defect"
                );
            } else {
                assert!(
                    matches!(slot, ToolRun::Ok { .. }),
                    "{names:?}: sibling completion must be preserved"
                );
            }
        }
        assert!(
            runner.cancelled.lock().unwrap().is_empty(),
            "{names:?}: sibling settled inside grace, never interrupted"
        );
    }
}

#[tokio::test]
async fn production_handoff_interrupted_sibling_does_not_stop_the_rest() {
    // During a handoff, an Interrupted exit is not a failure: it must not stop its
    // sibling. Without the handoff flag the same exit trips the stop immediately.
    for handing_off in [true, false] {
        let runner = Arc::new(Scripted::new());
        let mut runs = runs_for(&runner, &["interrupt", "block"]);
        start_tools(&mut runs);
        let cancel = CancellationToken::new();
        let join_cancel = cancel.clone();
        let runner2 = runner.clone();
        let join = tokio::spawn(async move {
            join_tool_runs(&mut runs, &join_cancel, false, &|| false, &move || {
                handing_off
            })
            .await
        });
        wait_for_started(&runner2, 2).await;
        runner.interrupt_released.store(true, Ordering::Relaxed);
        // Give the join loop its turn to process the Interrupted result.
        for _ in 0..20 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            if !runner.cancelled.lock().unwrap().is_empty() {
                break;
            }
        }
        if handing_off {
            assert!(
                runner.cancelled.lock().unwrap().is_empty(),
                "handoff: interrupted sibling must not stop the block sibling"
            );
            runner.block_released.store(true, Ordering::Relaxed);
        }
        let outcome = join.await.expect("join task");
        assert!(
            matches!(outcome.results[0], ToolRun::Interrupted),
            "interrupt sibling must be Interrupted"
        );
        if handing_off {
            assert!(
                matches!(outcome.results[1], ToolRun::Ok { .. }),
                "cooperative sibling must settle Ok"
            );
            assert!(runner.cancelled.lock().unwrap().is_empty());
        } else {
            assert!(
                matches!(outcome.results[1], ToolRun::Interrupted),
                "tripped sibling must be Interrupted"
            );
            assert_eq!(*runner.cancelled.lock().unwrap(), vec!["block".to_string()]);
        }
    }
}

/// End-to-end provider-stream run: a defect that lands after its sibling completed.
#[tokio::test]
async fn provider_stream_defect_is_reported_after_sibling_completion() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let body = concat!(
        "data: {\"id\":\"chatcmpl-h7\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-test\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[",
        "{\"index\":0,\"id\":\"call-defect\",\"type\":\"function\",\"function\":{\"name\":\"delayed-defect\",\"arguments\":\"{}\"}},",
        "{\"index\":1,\"id\":\"call-sibling\",\"type\":\"function\",\"function\":{\"name\":\"sibling-ok\",\"arguments\":\"{}\"}}",
        "]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    ).as_bytes().to_vec();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let n = socket.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..n]);
            if request.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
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
        "h7-openai-chat",
        oc_ai::protocols::openai_chat::protocol(),
        oc_ai::Endpoint::new(Some(&origin), "/chat/completions"),
        oc_ai::route::Framing::SseWithDone,
    )
    .initial_provider("openai", Some("openai"));
    let language_model = route.model("gpt-test").unwrap();
    let request = LLMRequest::new(language_model).prompt("run both tools");
    let model = ModelRef {
        id: "gpt-test".into(),
        provider_id: "openai".into(),
        variant: None,
    };

    let db = oc_storage::Database::memory().unwrap();
    db.with(|conn| conn.execute_batch(
        "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]');
             INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated)
               VALUES ('ses_h7', 'global', 'h7', '/', '2.4.6', 1, 1);"
    )).unwrap();
    let bus = Bus::new(db);
    let runner = Arc::new(Scripted::new());
    let mut events = bus.subscribe();
    let mut retry = Policy::default();

    let result = attempt(Input {
        bus: bus.clone(),
        client: Client::with_http_client(reqwest::Client::new()),
        session_id: "ses_h7".into(),
        assistant_message_id: "msg_h7".into(),
        agent: "build".into(),
        model,
        provider_metadata_key: "openai".into(),
        cost: vec![],
        request,
        tool_choice_none: false,
        tools: runner.clone(),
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
    })
    .await;

    server.await.unwrap();
    // Upstream v2.4.6 step.ts:418-424: a defect that interrupted no sibling fails its own call and the
    // step completes (see `step_settlement_tests` for the exact event order).
    assert!(
        matches!(
            result,
            Ok(Outcome::Completed {
                needs_continuation: true
            })
        ),
        "expected a completed step, got {}",
        if result.is_ok() { "Ok" } else { "Err" }
    );
    let mut started = runner.started.lock().unwrap().clone();
    started.sort();
    assert_eq!(
        started,
        vec!["delayed-defect".to_string(), "sibling-ok".to_string()]
    );
    assert_eq!(
        *runner.completed.lock().unwrap(),
        vec!["sibling-ok".to_string(), "delayed-defect".to_string()],
        "the stream-driven sibling must complete before the defect, while result slots remain in provider call order"
    );
    assert!(
        runner.cancelled.lock().unwrap().is_empty(),
        "already-completed sibling must not be cancelled"
    );
    let mut observed = Vec::new();
    while let Ok(event) = events.try_recv() {
        observed.push(event.kind.clone());
    }
    assert!(
        observed.iter().any(|kind| kind == "session.step.started"),
        "step start event missing: {observed:?}"
    );
    assert!(
        observed.iter().any(|kind| kind == "session.step.ended"),
        "defect must settle the assistant step: {observed:?}"
    );
    assert!(
        observed.iter().any(|kind| kind == "session.tool.failed"),
        "defect must be published as a failed tool result: {observed:?}"
    );
}
