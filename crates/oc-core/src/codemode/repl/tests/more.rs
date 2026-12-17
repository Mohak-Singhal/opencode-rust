use super::*;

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
