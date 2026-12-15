use super::*;
use std::sync::Arc;

#[test]
fn child_codemode_scripts_filters_by_kind_and_owner_session() {
    let temp = tempfile::tempdir().unwrap();
    let mut global = oc_util::Global::resolve();
    global.data = temp.path().join("data");
    std::fs::create_dir_all(&global.data).unwrap();
    let db = oc_storage::Database::open(&global.data.join("opencode.db"), &global.data).unwrap();
    let app = crate::app::App::new(global, db, "test");
    let host = CoreHost {
        app: app.clone(),
        skills: Arc::new(Vec::new()),
        mcp_skill_entries: Arc::new(parking_lot::RwLock::new(Default::default())),
        mcp: None,
        location: None,
        engine: None,
        blocking_parent: None,
        opencode_api_enabled: false,
        env_secret_project: None,
    };
    // Persisted background rows: the child's running + settled scripts, another
    // session's script, and the child's shell job (deliberately outliving its turn).
    let rows: [(&str, &str, &str, &str); 4] = [
        (
            "cm_child_running",
            "running",
            r#"{"kind":"codemode","sessionID":"ses_child","jobID":"cm_child_running"}"#,
            "ses_child",
        ),
        (
            "cm_child_done",
            "completed",
            r#"{"kind":"codemode","sessionID":"ses_child","jobID":"cm_child_done"}"#,
            "ses_child",
        ),
        (
            "cm_other",
            "running",
            r#"{"kind":"codemode","sessionID":"ses_other","jobID":"cm_other"}"#,
            "ses_other",
        ),
        (
            "sh_child",
            "running",
            r#"{"kind":"shell","sessionID":"ses_child","shellID":"sh_child","command":"sleep 1"}"#,
            "ses_child",
        ),
    ];
    app.db
        .with(|c| {
            for (i, (id, status, recovery, session)) in rows.iter().enumerate() {
                c.execute(
                    "INSERT INTO job (notification_id, id, session_id, kind, status, recovery, time_created, time_updated) VALUES (?1, ?2, ?3, 'codemode', ?4, ?5, ?6, ?6)",
                    rusqlite::params![
                        format!("msg_{id}"),
                        id,
                        session,
                        status,
                        recovery,
                        i as i64,
                    ],
                )?;
            }
            Ok(())
        })
        .expect("seed job rows");
    assert_eq!(
        host.child_codemode_scripts("ses_child"),
        vec![
            ("cm_child_running".to_string(), true),
            ("cm_child_done".to_string(), false),
        ],
        "only the child's own codemode scripts, running flag from persisted status"
    );
    assert!(host.child_codemode_scripts("ses_unknown").is_empty());
}

/// Stub coordinator driver: records drains and promotes pending inbox rows like a real drain.
struct StubDriver {
    app: Arc<crate::app::App>,
    drained: Arc<parking_lot::Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl crate::coordinator::Driver for StubDriver {
    async fn started(&self, _key: &str) {}

    async fn drain(
        &self,
        key: &str,
        _force: bool,
        scope: crate::inbox::Scope,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<(), crate::coordinator::DrainError> {
        self.drained.lock().push(key.to_string());
        let _ = crate::inbox::promote(&self.app.bus, &self.app.sessions.locks, key, scope).await;
        Ok(())
    }

    async fn settled(
        &self,
        _key: &str,
        _exit: &crate::coordinator::Exit,
        _reason: Option<crate::coordinator::Reason>,
    ) {
    }
}

/// Live resume path (#68385): the child ends its turn while its own backgrounded script is
/// still running; when the script settles caller-cancelled, its notice wakes the child and
/// `await_child_scripts` resumes it (observed as a drain) before returning.
#[tokio::test]
async fn await_child_scripts_resumes_child_on_script_notice() {
    let temp = tempfile::tempdir().unwrap();
    let mut global = oc_util::Global::resolve();
    global.data = temp.path().join("data");
    std::fs::create_dir_all(&global.data).unwrap();
    let db = oc_storage::Database::open(&global.data.join("opencode.db"), &global.data).unwrap();
    let app = crate::app::App::new(global, db, "test");
    app.db
        .with(|c| {
            c.execute_batch(
                "INSERT OR IGNORE INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/project', 0, 0, '[]');",
            )?;
            c.execute(
                "INSERT OR IGNORE INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated) VALUES ('ses_child', 'global', 's', '/project', 'test', 0, 0)",
                [],
            )?;
            Ok(())
        })
        .expect("seed session");
    let host = Arc::new(CoreHost {
        app: app.clone(),
        skills: Arc::new(Vec::new()),
        mcp_skill_entries: Arc::new(parking_lot::RwLock::new(Default::default())),
        mcp: None,
        location: None,
        engine: None,
        blocking_parent: None,
        opencode_api_enabled: false,
        env_secret_project: None,
    });
    let drained = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let coordinator = crate::coordinator::Coordinator::new(Arc::new(StubDriver {
        app: app.clone(),
        drained: drained.clone(),
    }));

    let ctx = oc_tools::tool::ToolContext {
        automation_id: None,
        session_id: "ses_child".into(),
        message_id: "msg_child_script".into(),
        call_id: "call_child_script".into(),
        agent: "build".into(),
        directory: std::path::PathBuf::from("/tmp"),
        worktree: std::path::PathBuf::from("/tmp"),
        project_id: "global".into(),
        workspace_id: None,
        global: app.global.clone(),
        cancel: tokio_util::sync::CancellationToken::new(),
        stop: oc_tools::Stop::none(),
        progress: Arc::new(|_| {}),
        config: Arc::new(oc_tools::tool::ToolConfig::default()),
        host: host.clone() as Arc<dyn oc_tools::ToolHost>,
        codemode: false,
    };
    let execute: crate::codemode::job::Execute = Box::new(move |_| {
        Box::pin(std::future::pending::<
            Result<oc_tools::ToolResult, oc_tools::ToolError>,
        >())
    });
    let receipt = crate::codemode::job::run(
        app.clone(),
        "cm_child_wait".into(),
        ctx,
        crate::codemode::job::Output {
            max_lines: 100,
            max_bytes: 10_000,
            data: temp.path().to_path_buf(),
        },
        execute,
        crate::codemode::job::Options {
            background: true,
            ..crate::codemode::job::Options::default()
        },
    )
    .await
    .expect("background script starts");
    let job_id = receipt
        .metadata
        .and_then(|m| m.get("jobID").cloned())
        .and_then(|v| v.as_str().map(str::to_string))
        .expect("receipt carries job id");

    let cancel = tokio_util::sync::CancellationToken::new();
    let waiting = {
        let host = host.clone();
        let coordinator = coordinator.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            host.await_child_scripts("ses_child", &coordinator, &cancel)
                .await
        })
    };
    // Let the waiter observe the running script, then settle it caller-cancelled.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    app.jobs.cancel(&job_id);
    tokio::time::timeout(std::time::Duration::from_secs(10), waiting)
        .await
        .expect("await_child_scripts settles after the notice")
        .unwrap()
        .expect("await_child_scripts succeeds");
    assert!(
        drained.lock().iter().any(|key| key == "ses_child"),
        "child was resumed (drained) on the script notice: {:?}",
        drained.lock()
    );
    assert!(
        crate::inbox::list(&app.bus, "ses_child")
            .unwrap_or_default()
            .iter()
            .all(|row| row.kind != "synthetic"),
        "synthetic notice promoted/consumed by the resumed drain"
    );
}
