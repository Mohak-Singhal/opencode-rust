//! Unit tests for `codemode::repl`.

use super::*;
use futures::future::BoxFuture;
use oc_codemode::codemode::ExecutionLimits;
use oc_codemode::codemode::{CodeMode, ExecResult};
use oc_codemode::host::{Host, ToolCallError};
use oc_codemode::tool_runtime::{ToolDef, ToolEntry};
use oc_schema::message::{AssistantContent, Message, ToolState};
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde_json::{Value as Json, json};
#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
use std::sync::atomic::AtomicBool;

#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
fn bun_available() -> bool {
    let program = std::env::var_os("OPENCODE_RS_CODEMODE_BUN").unwrap_or_else(|| "bun".into());
    std::process::Command::new(program)
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

struct PingHost;
impl Host for PingHost {
    fn call(
        &self,
        path: &str,
        input: Option<Json>,
    ) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
        let path = path.to_string();
        Box::pin(async move {
            match path.as_str() {
                "ping" => {
                    let n = input
                        .as_ref()
                        .and_then(|v| v.get("n"))
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0);
                    Ok(Some(json!({"out": n + 1.0})))
                }
                "pong" => Ok(Some(json!({"ok": true}))),
                _ => Err(ToolCallError::failure("unknown tool")),
            }
        })
    }
}

fn runtime(with_pong: bool) -> Arc<CodeMode> {
    let mut tools = vec![ToolEntry::Tool(Box::new(
        ToolDef::new(
            "ping",
            "ping",
            json!({"type": "object", "properties": {"n": {"type": "number"}}, "required": ["n"]}),
        )
        .with_output(json!({"type": "object", "properties": {"out": {"type": "number"}}})),
    ))];
    if with_pong {
        tools.push(ToolEntry::Tool(Box::new(
            ToolDef::new("pong", "pong", json!({"type": "object", "properties": {}}))
                .with_output(json!({"type": "object", "properties": {"ok": {"type": "boolean"}}})),
        )));
    }
    Arc::new(
        CodeMode::new(
            tools,
            Arc::new(PingHost),
            vec![],
            ExecutionLimits::default(),
        )
        .unwrap(),
    )
}

/// Leaf-1.2.5 (G8): an armed cell on the Bun backend must persist a
/// psychoscript snapshot through the core ReplService and restore it in a
/// fresh service on the same DB (cross-restart byte compatibility).
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_bun_psychoscript_snapshot_survives_restart() {
    use oc_codemode::codemode::ExecutionBackend;
    if !bun_available() {
        eprintln!("skipping Bun psychoscript test: no bun binary");
        return;
    }
    let t = test_db();
    let svc = ReplService::new(t.db.clone());
    let rt = Arc::new(
        (*runtime(false))
            .clone()
            .with_execution_backend(ExecutionBackend::BunCodeMode),
    );
    let r1 = cell(
        &svc,
        "ses_repl_1",
        "b1",
        &rt,
        "const marker = 'psy'.repeat(6000); const fn = async () => marker.length; marker.length",
    );
    assert_eq!(value(&r1), json!(18000));
    // Persisted root snapshot must be a psychoscript snapshot (header
    // module tag), not the Rust graph format.
    let (root_blob, metadata): (Vec<u8>, String) = t
        .db
        .with(|c| {
            c.query_row(
                "SELECT root_blob, metadata FROM codemode_repl_session WHERE session_id = 'ses_repl_1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
        })
        .unwrap()
        .expect("persisted REPL row");
    let raw = decompress(&root_blob).expect("root blob decompresses");
    assert!(
        oc_codemode::repl::is_psychoscript_snapshot(&raw),
        "persisted snapshot is not psychoscript: first bytes {:?}",
        &raw[..raw.len().min(16)]
    );
    assert!(
        metadata.contains("\"build\":\"") && metadata.contains("bun"),
        "metadata build must name the Bun backend: {metadata}"
    );
    drop(svc);
    let svc2 = ReplService::new(t.db.clone());
    let rt2 = Arc::new(
        (*runtime(true))
            .clone()
            .with_execution_backend(ExecutionBackend::BunCodeMode),
    );
    let r2 = cell(
        &svc2,
        "ses_repl_1",
        "b2",
        &rt2,
        "[await fn(), (await tools.pong({})).ok, typeof marker]",
    );
    assert_eq!(value(&r2), json!([18000, true, "string"]));
}

/// A planned handoff must store the in-flight Bun program, and a fresh ReplService must resume that same run ID.
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_bun_handoff_snapshot_resumes_on_fresh_service() {
    use oc_codemode::codemode::ExecutionBackend;
    use tokio::sync::Notify;

    struct HandoffHost {
        entered: Arc<Notify>,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl Host for HandoffHost {
        fn call(
            &self,
            path: &str,
            input: Option<Json>,
        ) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
            let entered = self.entered.clone();
            let calls = self.calls.clone();
            let add = input
                .as_ref()
                .and_then(|value| value.get("add"))
                .and_then(Json::as_u64)
                .unwrap_or(0);
            let path = path.to_string();
            Box::pin(async move {
                if path != "waitNum" {
                    return Err(ToolCallError::failure("unknown tool"));
                }
                if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    entered.notify_one();
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                }
                Ok(Some(json!({"value": add + 40})))
            })
        }
    }

    let t = test_db();
    // Distinct session id: the Bun worker pool is a process-global pin keyed by
    // session id, so sharing `ses_repl_1` with the psychoscript restart test
    // would let the two parallel tests steal each other's pinned worker.
    seed_project_session(&t.db, "ses_repl_handoff");
    let entered = Arc::new(Notify::new());
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let entered_for_runtime = entered.clone();
    let calls_for_runtime = calls.clone();
    let runtime = Arc::new(move || {
        Arc::new(
            CodeMode::new(
                vec![ToolEntry::Tool(Box::new(
                    ToolDef::new(
                        "waitNum",
                        "wait for a number",
                        json!({"type": "object", "properties": {"add": {"type": "integer"}}, "required": ["add"]}),
                    )
                    .with_output(json!({"type": "object", "properties": {"value": {"type": "integer"}}}))
                    .with_idempotent(true),
                ))],
                Arc::new(HandoffHost {
                    entered: entered_for_runtime.clone(),
                    calls: calls_for_runtime.clone(),
                }),
                vec![],
                oc_codemode::codemode::ExecutionLimits::default(),
            )
            .unwrap()
            .with_execution_backend(ExecutionBackend::BunCodeMode),
        )
    });
    let service = ReplService::new(t.db.clone());
    let service_for_run = service.clone();
    let runtime_for_run = runtime.clone();
    let run = tokio::spawn(async move {
        service_for_run.run_cell(
        "ses_repl_handoff",
        Some("msg_handoff"),
        "call_handoff",
        "full:plain",
        false,
        Some("/project\0".into()),
        runtime_for_run(),
        "const before = 40; const result = await tools.waitNum({add: 2}); [before, result.value]",
        &[],
        None,
        ).await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("cell reaches its host wait");
    let saved = service
        .suspend_all(std::time::Duration::from_millis(1_500))
        .await;
    assert_eq!(saved, 1, "handoff should persist one run continuation");
    assert!(service.has_suspended_run("ses_repl_handoff", "call_handoff"));
    let first_exit = tokio::time::timeout(std::time::Duration::from_secs(5), run)
        .await
        .expect("suspended cell returns to its caller")
        .expect("cell task joins");
    assert!(
        !first_exit.ok(),
        "the handoff detaches the original in-process cell"
    );
    drop(service);

    let resumed_service = ReplService::new(t.db.clone());
    let resumed = cell(
        &resumed_service,
        "ses_repl_handoff",
        "call_handoff",
        &runtime(),
        "const before = 40; const result = await tools.waitNum({add: 2}); [before, result.value]",
    );
    assert_eq!(value(&resumed), json!([40, 42]));
    assert!(!resumed_service.has_suspended_run("ses_repl_handoff", "call_handoff"));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

/// Rust-backend mirror of the Bun handoff test: a planned handoff cancels the
/// in-flight cell, persists a resumable snapshot (replay semantics: the host
/// call is made again on resume), and a fresh service resumes the same run ID
/// by restoring the snapshot and replaying the cell source (redeclaration of
/// the cell's own top-level names is cleared by the actor's REPL pre-pass).
#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_rust_handoff_snapshot_resumes_on_fresh_service() {
    use tokio::sync::Notify;

    struct HandoffHost {
        entered: Arc<Notify>,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl Host for HandoffHost {
        fn call(
            &self,
            path: &str,
            input: Option<Json>,
        ) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
            let entered = self.entered.clone();
            let calls = self.calls.clone();
            let add = input
                .as_ref()
                .and_then(|value| value.get("add"))
                .and_then(Json::as_u64)
                .unwrap_or(0);
            let path = path.to_string();
            Box::pin(async move {
                if path != "waitNum" {
                    return Err(ToolCallError::failure("unknown tool"));
                }
                if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    entered.notify_one();
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                }
                Ok(Some(json!({"value": add + 40})))
            })
        }
    }

    let t = test_db();
    seed_project_session(&t.db, "ses_repl_handoff_rust");
    let entered = Arc::new(Notify::new());
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let entered_for_runtime = entered.clone();
    let calls_for_runtime = calls.clone();
    let runtime = Arc::new(move || {
        Arc::new(
            CodeMode::new(
                vec![ToolEntry::Tool(Box::new(
                    ToolDef::new(
                        "waitNum",
                        "wait for a number",
                        json!({"type": "object", "properties": {"add": {"type": "integer"}}, "required": ["add"]}),
                    )
                    .with_output(json!({"type": "object", "properties": {"value": {"type": "integer"}}}))
                    .with_idempotent(true),
                ))],
                Arc::new(HandoffHost {
                    entered: entered_for_runtime.clone(),
                    calls: calls_for_runtime.clone(),
                }),
                vec![],
                oc_codemode::codemode::ExecutionLimits::default(),
            )
            .unwrap(),
        )
    });
    let service = ReplService::new(t.db.clone());
    let service_for_run = service.clone();
    let runtime_for_run = runtime.clone();
    let run = tokio::spawn(async move {
        service_for_run.run_cell(
            "ses_repl_handoff_rust",
            Some("msg_handoff"),
            "call_handoff",
            "full:plain",
            false,
            Some("/project\0".into()),
            runtime_for_run(),
            "const before = 40; const result = await tools.waitNum({add: 2}); [before, result.value]",
            &[],
            None,
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("cell reaches its host wait");
    let saved = service.suspend_all(std::time::Duration::from_secs(5)).await;
    assert_eq!(saved, 1, "handoff should persist one run continuation");
    assert!(service.has_suspended_run("ses_repl_handoff_rust", "call_handoff"));
    let first_exit = tokio::time::timeout(std::time::Duration::from_secs(5), run)
        .await
        .expect("suspended cell returns to its caller")
        .expect("cell task joins");
    assert!(
        !first_exit.ok(),
        "the handoff detaches the original in-process cell"
    );
    drop(service);

    let resumed_service = ReplService::new(t.db.clone());
    let resumed = cell(
        &resumed_service,
        "ses_repl_handoff_rust",
        "call_handoff",
        &runtime(),
        "const before = 40; const result = await tools.waitNum({add: 2}); [before, result.value]",
    );
    assert_eq!(value(&resumed), json!([40, 42]));
    assert!(!resumed_service.has_suspended_run("ses_repl_handoff_rust", "call_handoff"));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

/// Upstream 5ddb4ca83c test 8: two co-active cells suspend into one shared snapshot;
/// pre-discarding one sibling before resume drops only that sibling, and the resumed
/// commit does not rewind `visible_seq` to the low message it resumed under.
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_bun_predropped_sibling_resumes_without_rewinding() {
    use oc_codemode::codemode::ExecutionBackend;
    use tokio::sync::Notify;

    struct SiblingHost {
        entered_a: Arc<Notify>,
        entered_b: Arc<Notify>,
        calls_a: std::sync::atomic::AtomicUsize,
        calls_b: std::sync::atomic::AtomicUsize,
    }
    impl Host for SiblingHost {
        fn call(
            &self,
            path: &str,
            _input: Option<Json>,
        ) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
            let (entered, calls, value) = match path {
                "waitA" => (self.entered_a.clone(), &self.calls_a, 10),
                "waitB" => (self.entered_b.clone(), &self.calls_b, 20),
                _ => {
                    return Box::pin(async { Err(ToolCallError::failure("unknown tool")) });
                }
            };
            let first = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
            Box::pin(async move {
                if first {
                    entered.notify_one();
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                }
                Ok(Some(json!({"value": value})))
            })
        }
    }

    let t = test_db();
    seed_project_session(&t.db, "ses_repl_predrop");
    insert_message(&t.db, "ses_repl_predrop", "msg_high", 20);
    insert_message(&t.db, "ses_repl_predrop", "msg_low", 5);
    let host = Arc::new(SiblingHost {
        entered_a: Arc::new(Notify::new()),
        entered_b: Arc::new(Notify::new()),
        calls_a: std::sync::atomic::AtomicUsize::new(0),
        calls_b: std::sync::atomic::AtomicUsize::new(0),
    });
    let make_runtime = |host: Arc<SiblingHost>| {
        Arc::new(
            CodeMode::new(
                vec![
                    ToolEntry::Tool(Box::new(
                        ToolDef::new(
                            "waitA",
                            "wait A",
                            json!({"type": "object", "properties": {}}),
                        )
                        .with_output(
                            json!({"type": "object", "properties": {"value": {"type": "number"}}}),
                        )
                        .with_idempotent(true),
                    )),
                    ToolEntry::Tool(Box::new(
                        ToolDef::new(
                            "waitB",
                            "wait B",
                            json!({"type": "object", "properties": {}}),
                        )
                        .with_output(
                            json!({"type": "object", "properties": {"value": {"type": "number"}}}),
                        )
                        .with_idempotent(true),
                    )),
                ],
                host,
                vec![],
                oc_codemode::codemode::ExecutionLimits::default(),
            )
            .unwrap()
            .with_execution_backend(ExecutionBackend::BunCodeMode),
        )
    };
    let runtime = make_runtime(host.clone());
    let service = ReplService::new(t.db.clone());
    let seed = service
        .run_cell(
            "ses_repl_predrop",
            Some("msg_high"),
            "seed",
            "full:plain",
            false,
            Some("/project\0".into()),
            runtime.clone(),
            "const base = 7; base",
            &[],
            None,
        )
        .await;
    assert_eq!(value(&seed), json!(7));

    let spawn_cell = |service: Arc<ReplService>,
                      runtime: Arc<CodeMode>,
                      run: &'static str,
                      code: &'static str| {
        tokio::spawn(async move {
            service
                .run_cell(
                    "ses_repl_predrop",
                    None,
                    run,
                    "full:plain",
                    false,
                    Some("/project\0".into()),
                    runtime,
                    code,
                    &[],
                    None,
                )
                .await
        })
    };
    let fib_a = spawn_cell(
        service.clone(),
        runtime.clone(),
        "run_a",
        "const a = await tools.waitA(); base + a.value",
    );
    let fib_b = spawn_cell(
        service.clone(),
        runtime.clone(),
        "run_b",
        "const b = await tools.waitB(); base + b.value",
    );
    tokio::time::timeout(std::time::Duration::from_secs(5), host.entered_a.notified())
        .await
        .expect("run_a reaches its wait");
    tokio::time::timeout(std::time::Duration::from_secs(5), host.entered_b.notified())
        .await
        .expect("run_b reaches its wait");
    // Generous budget: both cells must answer the suspend demux, and the
    // full workspace suite can schedule their workers slowly under load.
    let saved = service
        .suspend_all(std::time::Duration::from_secs(10))
        .await;
    assert_eq!(
        saved, 2,
        "both co-active runs persist in the shared snapshot"
    );
    assert!(service.has_suspended_run("ses_repl_predrop", "run_a"));
    assert!(service.has_suspended_run("ses_repl_predrop", "run_b"));
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), fib_a).await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), fib_b).await;
    drop(service);

    // Fresh service: pre-drop run_b (restart-recovery ordering), then resume run_a
    // under the low message seq5 — its tools answer immediately on second call.
    let resumed_service = ReplService::new(t.db.clone());
    resumed_service
        .drop_resumed("ses_repl_predrop", "run_b", "full:plain", runtime.clone())
        .await
        .expect("drop_resumed succeeds");
    let resumed = cell_msg(
        &resumed_service,
        "ses_repl_predrop",
        Some("msg_low"),
        "run_a",
        &runtime,
        "const a = await tools.waitA(); base + a.value",
        &[],
    );
    assert_eq!(value(&resumed), json!(17));
    let visible_seq: i64 = t
        .db
        .with(|c| {
            c.query_row(
                "SELECT visible_seq FROM codemode_repl_session WHERE session_id = 'ses_repl_predrop'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(visible_seq, 20, "resume commit must not rewind visible_seq");
    assert!(
        resumed_service.sweep_idle(now_ms() + IDLE_TTL_MS + 100) >= 1,
        "resumed entry evicts after idle TTL"
    );
    assert!(!resumed_service.is_warm("ses_repl_predrop"));
}

// `dir` is RAII keep-alive for the temp DB directory; only the
// Rust-backend tests read it back.
#[allow(dead_code)]
struct TestDb {
    dir: tempfile::TempDir,
    db: Database,
}

fn test_db() -> TestDb {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("repl.db");
    let db = Database::open(&path, dir.path()).expect("open db");
    seed_project_session(&db, "ses_repl_1");
    TestDb { dir, db }
}

fn seed_project_session(db: &Database, session: &str) {
    db.with(|c| {
        c.execute_batch(
            "INSERT OR IGNORE INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/project', 0, 0, '[]');",
        )?;
        c.execute(
            "INSERT OR IGNORE INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated) VALUES (?1, 'global', ?1, '/project', 'test', 0, 0)",
            params![session],
        )?;
        Ok(())
    })
    .expect("seed session");
}

#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
fn seed_session(db: &Database, session: &str) {
    seed_project_session(db, session);
}

fn insert_message(db: &Database, session: &str, id: &str, seq: i64) {
    db.with(|c| {
        c.execute(
            "INSERT INTO session_message (id, session_id, seq, type, data, time_created, time_updated) VALUES (?1, ?2, ?3, 'assistant', '{}', 0, 0)",
            params![id, session, seq],
        )?;
        Ok(())
    })
    .expect("insert message");
}

fn cell(
    svc: &Arc<ReplService>,
    session: &str,
    run: &str,
    rt: &Arc<CodeMode>,
    code: &str,
) -> ExecResult {
    cell_msg(svc, session, None, run, rt, code, &[])
}

fn cell_msg(
    svc: &Arc<ReplService>,
    session: &str,
    message: Option<&str>,
    run: &str,
    rt: &Arc<CodeMode>,
    code: &str,
    bindings: &[(String, Json)],
) -> ExecResult {
    let fut = svc.run_cell(
        session,
        message,
        run,
        "full:plain",
        false,
        Some("/project\0".into()),
        rt.clone(),
        code,
        bindings,
        None,
    );
    futures::executor::block_on(fut)
}

fn value(result: &ExecResult) -> Json {
    match result {
        ExecResult::Success { value, .. } => value.clone(),
        other => panic!("expected success, got {other:?}"),
    }
}

#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
fn blob_count(db: &Database) -> i64 {
    db.with(|c| {
        c.query_row("SELECT COUNT(*) FROM codemode_repl_blob", [], |r| {
            r.get::<_, i64>(0)
        })
    })
    .unwrap()
}

#[test]
fn codemode_repl_suspend_gate_consumed_and_predropped() {
    let mut gate = SuspendGate::default();
    assert!(gate.consume("hash-a"));
    assert!(
        !gate.consume("hash-a"),
        "second resume of same snapshot must fail"
    );
    assert!(gate.is_consumed("hash-a"));
    gate.pre_drop("hash-b", "run_b");
    gate.pre_drop("hash-b", "run_c");
    // Already-consumed hash ignores late pre-drops.
    gate.pre_drop("hash-a", "run_x");
    assert_eq!(gate.take_dropped("hash-a").len(), 0);
    let dropped = gate.take_dropped("hash-b");
    assert!(dropped.contains("run_b") && dropped.contains("run_c"));
    assert_eq!(gate.take_dropped("hash-b").len(), 0, "drained once");
}

#[test]
fn codemode_repl_flush_suspended_blobs_without_root_row() {
    let t = test_db();
    let staged = vec![
        ("h1".to_string(), 3usize, vec![1u8, 2, 3]),
        ("h2".to_string(), 2usize, vec![4u8, 5]),
    ];
    let flushed =
        t.db.immediate(|c| {
            flush_suspended_blobs_in_tx(c, "ses_repl_1", &staged).map_err(|e| anyhow::anyhow!(e))
        })
        .expect("flush");
    assert_eq!(flushed, vec!["h1".to_string(), "h2".to_string()]);
    let (blobs, refs, roots): (i64, i64, i64) =
        t.db.with(|c| {
            Ok((
                c.query_row("SELECT COUNT(*) FROM codemode_repl_blob", [], |r| r.get(0))?,
                c.query_row(
                    "SELECT COUNT(*) FROM codemode_repl_blob_ref WHERE session_id = 'ses_repl_1'",
                    [],
                    |r| r.get(0),
                )?,
                c.query_row("SELECT COUNT(*) FROM codemode_repl_session", [], |r| {
                    r.get(0)
                })?,
            ))
        })
        .unwrap();
    assert_eq!((blobs, refs), (2, 2));
    assert_eq!(roots, 0, "suspend flush must not write a root snapshot row");
}

// Rust-backend ReplService tests: in supported (bun-prototype/macOS)
// builds spawn_warm_handle refuses the Rust backend (Phase 9), so these
// run only where Rust is the REPL backend; Bun coverage is the
// codemode_repl_bun_psychoscript_snapshot_survives_restart test.
#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_persists_across_forget_and_spills() {
    let t = test_db();
    let svc = ReplService::new(t.db.clone());
    let rt = runtime(false);
    insert_message(&t.db, "ses_repl_1", "msg_1", 1);
    let r = cell_msg(
        &svc,
        "ses_repl_1",
        Some("msg_1"),
        "r1",
        &rt,
        "const old = 'x'.repeat(20000); const fn = async () => old.length + (await tools.ping({n: 4})).out; old.length",
        &[],
    );
    assert_eq!(value(&r), json!(20000));
    for i in 2..=(UNLOAD_AFTER_CELLS + 2) {
        let r = cell(
            &svc,
            "ses_repl_1",
            &format!("r{i}"),
            &rt,
            &format!("const v{i} = {i}; v{i}"),
        );
        assert_eq!(value(&r), json!(i));
    }
    assert!(blob_count(&t.db) > 0, "cold bindings spilled to blobs");
    svc.forget("ses_repl_1");
    assert!(!svc.is_warm("ses_repl_1"));
    let r = cell(&svc, "ses_repl_1", "r_after", &rt, "await fn()");
    assert_eq!(value(&r), json!(20005));
    assert!(!svc.is_empty("ses_repl_1", "full:plain"));
}

#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_restart_survival_tempfile_kill_and_inventory_change() {
    // Kill simulation: service A (and every warm actor thread) is dropped
    // entirely; service B opens the same temp-FILE database with a changed
    // tool inventory and must restore bindings from SQLite alone.
    let t = test_db();
    let path = t.db.path.clone();
    let dir = t.dir.path().to_path_buf();
    {
        let svc = ReplService::new(t.db.clone());
        let rt = runtime(false);
        insert_message(&t.db, "ses_repl_1", "msg_1", 1);
        let r = cell_msg(
            &svc,
            "ses_repl_1",
            Some("msg_1"),
            "r1",
            &rt,
            "const old = 'x'.repeat(20000); const fn = async () => old.length + (await tools.ping({n: 4})).out; globalThis.x = 42; old.length",
            &[],
        );
        assert_eq!(value(&r), json!(20000));
        for i in 2..=(UNLOAD_AFTER_CELLS + 1) {
            let _ = cell(
                &svc,
                "ses_repl_1",
                &format!("r{i}"),
                &rt,
                &format!("const v{i} = {i}; v{i}"),
            );
        }
        assert!(blob_count(&t.db) > 0);
        // svc dropped here: warm actors torn down, no flush beyond commits.
    }
    let db_b = Database::open(&path, &dir).expect("reopen db");
    let svc_b = ReplService::new(db_b.clone());
    let rt2 = runtime(true);
    assert!(
        !svc_b.is_empty("ses_repl_1", "full:plain"),
        "row survives kill"
    );
    let r = cell(&svc_b, "ses_repl_1", "rb1", &rt2, "await fn()");
    assert_eq!(
        value(&r),
        json!(20005),
        "closure + spilled binding restored"
    );
    let r = cell(
        &svc_b,
        "ses_repl_1",
        "rb2",
        &rt2,
        "[old.length, (await tools.pong({})).ok, globalThis.x]",
    );
    assert_eq!(
        value(&r),
        json!([20000, true, 42]),
        "new-inventory runtime works"
    );
}

#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_fork_release_revert_and_orphan_gc() {
    let t = test_db();
    let svc = ReplService::new(t.db.clone());
    let rt = runtime(false);
    insert_message(&t.db, "ses_repl_1", "msg_1", 1);
    let r = cell_msg(
        &svc,
        "ses_repl_1",
        Some("msg_1"),
        "r1",
        &rt,
        "const old = 'x'.repeat(20000); old.length",
        &[],
    );
    assert_eq!(value(&r), json!(20000));
    for i in 2..=(UNLOAD_AFTER_CELLS + 1) {
        let _ = cell(
            &svc,
            "ses_repl_1",
            &format!("r{i}"),
            &rt,
            &format!("const v{i} = {i}; v{i}"),
        );
    }
    let blobs_before = blob_count(&t.db);
    assert!(blobs_before > 0);
    seed_session(&t.db, "ses_fork");
    svc.fork("ses_repl_1", "ses_fork", Some(1));
    svc.release_session("ses_repl_1");
    let r = cell(&svc, "ses_fork", "rf1", &rt, "old.length");
    assert_eq!(
        value(&r),
        json!(20000),
        "fork owns shared blobs after parent release"
    );
    assert!(blob_count(&t.db) >= 1, "shared blobs not collected");
    // Early fork (before latest visible_seq) starts empty.
    seed_session(&t.db, "ses_early");
    svc.fork("ses_fork", "ses_early", Some(-1));
    assert!(svc.is_empty("ses_early", "full:plain"));
    let r = cell(&svc, "ses_early", "re1", &rt, "typeof old");
    assert_eq!(value(&r), json!("undefined"));
    // Revert past visible_seq deletes row + unreferenced blobs, idempotently.
    svc.release_from("ses_fork", 0);
    svc.release_from("ses_fork", 0);
    assert_eq!(blob_count(&t.db), 0);
    assert!(svc.is_empty("ses_fork", "full:plain"));
    let r = cell(&svc, "ses_fork", "rf2", &rt, "typeof old");
    assert_eq!(value(&r), json!("undefined"));
}

#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_mode_mismatch_and_is_empty_readonly() {
    let t = test_db();
    let svc = ReplService::new(t.db.clone());
    let rt = runtime(false);
    insert_message(&t.db, "ses_repl_1", "msg_1", 12);
    let r = cell_msg(
        &svc,
        "ses_repl_1",
        Some("msg_1"),
        "seed",
        &rt,
        "const base = 7; base",
        &[],
    );
    assert_eq!(value(&r), json!(7));
    svc.forget("ses_repl_1");
    assert!(
        svc.is_empty("ses_repl_1", "full:agents"),
        "mode mismatch reads empty"
    );
    let seq: i64 =
        t.db.with(|c| {
            c.query_row(
                "SELECT visible_seq FROM codemode_repl_session WHERE session_id = 'ses_repl_1'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(seq, 12, "is_empty must not delete or rewind the row");
    let fut = svc.run_cell(
        "ses_repl_1",
        None,
        "a3",
        "full:agents",
        false,
        None,
        rt.clone(),
        "const fresh = 7; [typeof base, fresh]",
        &[],
        None,
    );
    let r = futures::executor::block_on(fut);
    assert_eq!(
        value(&r),
        json!(["undefined", 7]),
        "mode change resets bindings"
    );
}

#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_empty_first_cell_writes_no_row_and_inputs_scoping() {
    let t = test_db();
    let svc = ReplService::new(t.db.clone());
    let rt = runtime(false);
    seed_session(&t.db, "ses_empty_skip");
    let r = cell(&svc, "ses_empty_skip", "e1", &rt, "1 + 1");
    assert_eq!(value(&r), json!(2));
    let rows: i64 =
        t.db.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM codemode_repl_session WHERE session_id = 'ses_empty_skip'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(rows, 0, "zero-binding first cell persists no row");
    let r = cell_msg(
        &svc,
        "ses_empty_skip",
        None,
        "a1",
        &rt,
        "const keep = inputs.text; keep",
        &[("inputs".into(), json!({"text": "hello"}))],
    );
    assert_eq!(value(&r), json!("hello"));
    let r = cell(&svc, "ses_empty_skip", "a2", &rt, "[keep, typeof inputs]");
    assert_eq!(value(&r), json!(["hello", "undefined"]));
    let _ = AtomicBool::new(false);
}

#[test]
fn codemode_repl_needs_empty_notice_truth_table() {
    use serde_json::json as j;
    let notice = Message::Synthetic {
        id: "m1".into(),
        metadata: Some([("notice".into(), j!("repl-reset"))].into_iter().collect()),
        time: Default::default(),
        text: EMPTY_NOTICE.into(),
        description: None,
    };
    assert!(!needs_empty_notice(&[]));
    assert!(!needs_empty_notice(std::slice::from_ref(&notice)));
    // Assistant with completed execute triggers.
    let exec_done = Message::Assistant(Box::new(oc_schema::message::Assistant {
        id: "m2".into(),
        metadata: None,
        time: Default::default(),
        agent: "build".into(),
        model: oc_schema::types::ModelRef {
            provider_id: "p".into(),
            id: "m".into(),
            variant: None,
        },
        content: vec![AssistantContent::Tool {
            id: "c1".into(),
            name: "execute".into(),
            executed: None,
            native: None,
            state: Box::new(ToolState::Completed {
                input: Default::default(),
                content: vec![],
                metadata: None,
            }),
            time: Default::default(),
        }],
        snapshot: None,
        finish: None,
        raw_finish: None,
        native: None,
        cost: None,
        tokens: None,
        error: None,
        retry: None,
    }));
    assert!(needs_empty_notice(std::slice::from_ref(&exec_done)));
    assert!(!needs_empty_notice(&[exec_done, notice]));
}

#[test]
fn codemode_repl_final_schema_has_no_mode_key_or_binding_names() {
    let t = test_db();
    let cols: Vec<String> =
        t.db.with(|c| {
            let mut stmt = c.prepare("PRAGMA table_info(codemode_repl_session)")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .unwrap();
    assert!(
        cols.iter().any(|c| c == "metadata"),
        "metadata column: {cols:?}"
    );
    assert!(
        !cols.iter().any(|c| c == "mode_key"),
        "mode_key dropped: {cols:?}"
    );
    assert!(
        !cols.iter().any(|c| c == "binding_names"),
        "binding_names dropped: {cols:?}"
    );
    for table in ["codemode_repl_blob", "codemode_repl_blob_ref"] {
        let n: i64 =
            t.db.with(|c| c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)))
                .unwrap_or(-1);
        assert_eq!(n, 0, "{table} exists and is empty");
    }
}

#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_idle_eviction_and_background_markers() {
    let t = test_db();
    let svc = ReplService::new(t.db.clone());
    let rt = runtime(false);
    seed_session(&t.db, "ses_child");
    let fut = svc.run_cell(
        "ses_child",
        None,
        "c1",
        "full:plain",
        true,
        Some("/project\0".into()),
        rt.clone(),
        "const val = 'child'; val",
        &[],
        None,
    );
    assert_eq!(value(&futures::executor::block_on(fut)), json!("child"));
    assert!(svc.is_warm("ses_child"));
    // Non-REPL background marker before any run is not exposed.
    svc.mark_background("ses_child", "non_repl_run");
    assert_eq!(svc.background_runs("ses_child"), Vec::<String>::new());
    svc.unmark_background("non_repl_run");
    let now = now_ms();
    assert_eq!(
        svc.sweep_idle(now + SUBAGENT_IDLE_TTL_MS + 1),
        1,
        "subagent evicted at 5m"
    );
    assert!(!svc.is_warm("ses_child"));
    let r = cell(&svc, "ses_child", "c2", &rt, "val");
    assert_eq!(
        value(&r),
        json!("child"),
        "evicted subagent restores from SQLite"
    );
}

/// Upstream eviction test (5ddb4ca83c), ported pieces: primary sessions keep the 30m TTL,
/// busy entries are skipped by both sweep and location teardown, and a cell at a new
/// location re-tags the entry so tearing down the old location leaves it warm.
#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_eviction_primary_busy_and_location_retag() {
    let t = test_db();
    let svc = ReplService::new(t.db.clone());
    let rt = runtime(false);
    seed_session(&t.db, "ses_primary");
    seed_session(&t.db, "ses_busy");
    let run_at = |svc: &Arc<ReplService>, sid: &str, run: &str, loc: &str, code: &str| {
        let fut = svc.run_cell(
            sid,
            None,
            run,
            "full:plain",
            false,
            Some(loc.to_string()),
            rt.clone(),
            code,
            &[],
            None,
        );
        value(&futures::executor::block_on(fut))
    };
    assert_eq!(
        run_at(
            &svc,
            "ses_primary",
            "p1",
            "/project/a\0",
            "const val = 'primary'; val"
        ),
        json!("primary")
    );
    assert_eq!(
        run_at(
            &svc,
            "ses_busy",
            "b1",
            "/project/a\0",
            "const val = 'busy'; val"
        ),
        json!("busy")
    );
    let now = now_ms();
    // Primary sessions survive the subagent TTL; only subagents evict at 5m.
    assert_eq!(svc.sweep_idle(now + SUBAGENT_IDLE_TTL_MS + 1), 0);
    assert!(svc.is_warm("ses_primary"));

    // Moving the primary to locB re-tags it: tearing down locA must leave it warm.
    assert_eq!(
        run_at(&svc, "ses_primary", "p2", "/project/b\0", "val"),
        json!("primary")
    );
    // Mark the busy entry busy (as run_cell_blocking does while its cell runs): both
    // sweep and location teardown must skip it.
    {
        let entry = svc.entries.lock().get("ses_busy").cloned().unwrap();
        entry.state.lock().busy = true;
    }
    assert_eq!(
        svc.forget_location("/project/a"),
        0,
        "busy/idle-at-other-location kept"
    );
    assert!(
        svc.is_warm("ses_primary"),
        "re-tagged primary survives locA teardown"
    );
    assert!(svc.is_warm("ses_busy"), "busy entry survives locA teardown");
    assert_eq!(
        svc.sweep_idle(now + IDLE_TTL_MS + 100_000),
        1,
        "only the idle primary evicts at 30m; busy entry is skipped"
    );
    assert!(!svc.is_warm("ses_primary"));
    assert!(svc.is_warm("ses_busy"));
}

/// Upstream epoch guard (5ddb4ca83c): `forget` bumps the lock epoch, so a cell that was
/// in flight across the forget must not persist its commit over the forgotten state.
#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_forget_mid_cell_blocks_commit() {
    use tokio::sync::Notify;

    struct WaitHost {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }
    impl Host for WaitHost {
        fn call(
            &self,
            path: &str,
            _input: Option<Json>,
        ) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
            let entered = self.entered.clone();
            let release = self.release.clone();
            let path = path.to_string();
            Box::pin(async move {
                if path != "wait" {
                    return Err(ToolCallError::failure("unknown tool"));
                }
                entered.notify_one();
                release.notified().await;
                Ok(Some(json!({"value": 42})))
            })
        }
    }

    let t = test_db();
    let svc = ReplService::new(t.db.clone());
    seed_session(&t.db, "ses_epoch");
    insert_message(&t.db, "ses_epoch", "msg_epoch", 1);
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let rt = Arc::new(
        CodeMode::new(
            vec![ToolEntry::Tool(Box::new(
                ToolDef::new("wait", "block", json!({"type": "object", "properties": {}}))
                    .with_output(
                        json!({"type": "object", "properties": {"value": {"type": "number"}}}),
                    )
                    .with_idempotent(true),
            ))],
            Arc::new(WaitHost {
                entered: entered.clone(),
                release: release.clone(),
            }),
            vec![],
            ExecutionLimits::default(),
        )
        .unwrap(),
    );
    let cell_svc = svc.clone();
    let cell_rt = rt.clone();
    let cell = tokio::spawn(async move {
        cell_svc
            .run_cell(
                "ses_epoch",
                Some("msg_epoch"),
                "epoch_run",
                "full:plain",
                false,
                None,
                cell_rt,
                "const x = await tools.wait(); x.value",
                &[],
                None,
            )
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("cell reaches its wait");
    svc.forget("ses_epoch");
    release.notify_one();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), cell)
        .await
        .expect("cell settles after forget")
        .unwrap();
    assert_eq!(value(&outcome), json!(42), "cell result still delivered");
    let rows: i64 =
        t.db.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM codemode_repl_session WHERE session_id = 'ses_epoch'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(rows, 0, "forgotten cell's commit must not persist");

    // A fresh cell afterwards commits normally under the new entry's epoch.
    let r = cell_msg(
        &svc,
        "ses_epoch",
        Some("msg_epoch"),
        "epoch_after",
        &rt,
        "const y = 1; y",
        &[],
    );
    assert_eq!(value(&r), json!(1));
    let rows: i64 =
        t.db.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM codemode_repl_session WHERE session_id = 'ses_epoch'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(rows, 1, "post-forget cell persists under the fresh epoch");
}

/// Upstream epoch guard (5ddb4ca83c): a blob write failure during commit bumps the
/// entry epoch, invalidating sibling commits captured under the older epoch. The
/// failure is injected by dropping `codemode_repl_blob`: the sibling's commit
/// spills its cold binding, the flush inside the save transaction fails, the epoch
/// bumps and nothing persists. After the table is restored the next cell commits
/// normally and every persisted blob ref resolves (live keys recomputed per commit).
#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_blob_failure_bumps_epoch_and_blocks_sibling_commit() {
    use tokio::sync::Notify;

    struct WaitHost {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }
    impl Host for WaitHost {
        fn call(
            &self,
            path: &str,
            _input: Option<Json>,
        ) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
            let entered = self.entered.clone();
            let release = self.release.clone();
            let path = path.to_string();
            Box::pin(async move {
                if path != "wait" {
                    return Err(ToolCallError::failure("unknown tool"));
                }
                entered.notify_one();
                release.notified().await;
                Ok(Some(json!({"value": 42})))
            })
        }
    }

    let t = test_db();
    let svc = ReplService::new(t.db.clone());
    seed_session(&t.db, "ses_blobfail");
    for i in 1..=7 {
        insert_message(&t.db, "ses_blobfail", &format!("msg_bf{i}"), i);
    }
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let rt = Arc::new(
        CodeMode::new(
            vec![ToolEntry::Tool(Box::new(
                ToolDef::new("wait", "block", json!({"type": "object", "properties": {}}))
                    .with_output(
                        json!({"type": "object", "properties": {"value": {"type": "number"}}}),
                    )
                    .with_idempotent(true),
            ))],
            Arc::new(WaitHost {
                entered: entered.clone(),
                release: release.clone(),
            }),
            vec![],
            ExecutionLimits::default(),
        )
        .unwrap(),
    );
    let visible_seq = |db: &Database| {
        db.with(|c| {
            c.query_row(
                "SELECT visible_seq FROM codemode_repl_session WHERE session_id = 'ses_blobfail'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .optional()
        })
        .unwrap()
        .unwrap_or(-1)
    };
    let epoch = |svc: &ReplService| {
        svc.entries
            .lock()
            .get("ses_blobfail")
            .map(|entry| entry.state.lock().epoch)
            .unwrap_or(0)
    };

    // Cell 1 creates the large binding; cells 2..=5 age it toward the cold set
    // (last_cell 1 + UNLOAD_AFTER_CELLS), so the sibling's commit (cell 6) spills it.
    let r = cell_msg(
        &svc,
        "ses_blobfail",
        Some("msg_bf1"),
        "bf1",
        &rt,
        "const old = 'x'.repeat(20000); old.length",
        &[],
    );
    assert_eq!(value(&r), json!(20000));
    for i in 2..=5 {
        let r = cell_msg(
            &svc,
            "ses_blobfail",
            Some(&format!("msg_bf{i}")),
            &format!("bf{i}"),
            &rt,
            "1",
            &[],
        );
        assert_eq!(value(&r), json!(1));
    }
    assert_eq!(visible_seq(&t.db), 5);
    let epoch_before = epoch(&svc);

    // Sibling cell in flight across the failure (captures the pre-bump epoch).
    let cell_svc = svc.clone();
    let cell_rt = rt.clone();
    let sibling = tokio::spawn(async move {
        cell_svc
            .run_cell(
                "ses_blobfail",
                Some("msg_bf6"),
                "bf_sibling",
                "full:plain",
                false,
                None,
                cell_rt,
                "const w = await tools.wait(); w.value",
                &[],
                None,
            )
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("sibling reaches its wait");

    // Inject the blob failure, then let the sibling commit.
    t.db.with(|c| c.execute_batch("DROP TABLE codemode_repl_blob;"))
        .unwrap();
    release.notify_one();
    let sibling_outcome = tokio::time::timeout(std::time::Duration::from_secs(5), sibling)
        .await
        .expect("sibling settles")
        .unwrap();
    assert_eq!(
        value(&sibling_outcome),
        json!(42),
        "sibling result delivered"
    );
    assert_eq!(
        visible_seq(&t.db),
        5,
        "blob-failure commit must not persist over the last good row"
    );
    assert_eq!(
        epoch(&svc),
        epoch_before + 1,
        "blob failure bumps the entry epoch exactly once"
    );

    // Restore the table; the next cell commits normally (fresh epoch captured,
    // live keys recomputed) and every persisted ref resolves to a stored blob.
    t.db.with(|c| {
        c.execute_batch(
            "CREATE TABLE codemode_repl_blob (hash text PRIMARY KEY, bytes integer NOT NULL, data blob NOT NULL);",
        )
    })
    .unwrap();
    let r = cell_msg(
        &svc,
        "ses_blobfail",
        Some("msg_bf7"),
        "bf7",
        &rt,
        "const z = 3; z",
        &[],
    );
    assert_eq!(value(&r), json!(3));
    assert_eq!(visible_seq(&t.db), 7, "post-failure cell persists");
    let dangling: i64 =
        t.db.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM codemode_repl_blob_ref r \
                 LEFT JOIN codemode_repl_blob b ON b.hash = r.hash \
                 WHERE r.session_id = 'ses_blobfail' AND b.hash IS NULL",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(dangling, 0, "every persisted blob ref resolves to a blob");
}

/// Deferred blob cleanup (upstream `pendingCleanup`): releasing persisted
/// state while a sibling cell is live on the entry must not delete the
/// exclusively-owned blobs out from under the sibling; deletion flushes when
/// the last run settles.
#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_release_defers_blob_deletion_while_sibling_live() {
    let t = test_db();
    let svc = ReplService::new(t.db.clone());
    seed_session(&t.db, "ses_defer");
    insert_message(&t.db, "ses_defer", "msg_defer", 1);
    let rt = Arc::new(
        CodeMode::new(
            vec![ToolEntry::Tool(Box::new(
                ToolDef::new("wait", "block", json!({"type": "object", "properties": {}}))
                    .with_output(
                        json!({"type": "object", "properties": {"value": {"type": "number"}}}),
                    )
                    .with_idempotent(true),
            ))],
            Arc::new(PingHost),
            vec![],
            ExecutionLimits::default(),
        )
        .unwrap(),
    );
    let r = cell_msg(
        &svc,
        "ses_defer",
        Some("msg_defer"),
        "defer1",
        &rt,
        "var old = 'x'.repeat(600000); old.length",
        &[],
    );
    assert_eq!(value(&r), json!(600000));
    let hash: String =
        t.db.with(|c| {
            c.query_row(
                "SELECT hash FROM codemode_repl_blob_ref WHERE session_id = 'ses_defer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    let blob_exists = |db: &Database| {
        db.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM codemode_repl_blob WHERE hash = ?1",
                params![hash],
                |r| r.get::<_, i64>(0),
            )
        })
        .unwrap()
    };
    assert_eq!(blob_exists(&t.db), 1, "seed cell spills old to a blob");

    // Simulate a sibling cell live on the entry across the release.
    let entry = svc.entries.lock().get("ses_defer").cloned().unwrap();
    entry.active_runs.lock().insert("ghost_sibling".to_string());
    {
        let mut st = entry.state.lock();
        st.active_runs.insert("ghost_sibling".to_string());
        st.busy = true;
    }
    svc.release_session("ses_defer");
    let refs: i64 =
        t.db.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM codemode_repl_blob_ref WHERE session_id = 'ses_defer'",
                [],
                |r| r.get::<_, i64>(0),
            )
        })
        .unwrap();
    assert_eq!(refs, 0, "refs are deleted immediately");
    assert_eq!(
        blob_exists(&t.db),
        1,
        "blob deletion deferred while the sibling is live"
    );

    // Sibling settles: flush runs and the orphan blob is deleted.
    entry.active_runs.lock().remove("ghost_sibling");
    super::store::flush_pending_blob_deletes(&t.db, &entry);
    assert_eq!(blob_exists(&t.db), 0, "deferred blob deleted after settle");
}
