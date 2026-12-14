//! Unit tests for `codemode_repl`.

use super::*;
use futures::future::BoxFuture;
use oc_codemode::codemode::ExecutionLimits;
use oc_codemode::codemode::{CodeMode, ExecResult};
use oc_codemode::host::{Host, ToolCallError};
use oc_codemode::tool_runtime::{ToolDef, ToolEntry};
use rusqlite::OptionalExtension;
#[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
use std::sync::atomic::AtomicBool;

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
#[cfg(all(feature = "bun-prototype", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_bun_psychoscript_snapshot_survives_restart() {
    use oc_codemode::codemode::ExecutionBackend;
    if !std::path::Path::new("/opt/homebrew/bin/bun").exists() {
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

#[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
fn seed_session(db: &Database, session: &str) {
    seed_project_session(db, session);
}

#[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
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

#[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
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
#[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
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

#[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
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

#[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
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

#[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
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

#[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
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

#[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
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
