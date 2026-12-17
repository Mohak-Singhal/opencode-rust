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

mod more;
mod more2;
#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
mod more3;
