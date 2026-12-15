//! Unit tests for `step`.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

mod more;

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
