use super::*;
use std::path::PathBuf;

#[test]
fn single_text_result_uses_the_bounding_fast_path_only_when_not_already_truncated() {
    let single = ToolResult::text("one part");
    assert!(has_single_untruncated_text_part(&single));
    assert_eq!(text_of(&single), "one part");

    let mut already_bounded = ToolResult::text("one part");
    let mut metadata = Metadata::new();
    metadata.insert("truncated".into(), json!(false));
    already_bounded.metadata = Some(metadata);
    assert!(!has_single_untruncated_text_part(&already_bounded));

    let mut multiple = ToolResult::text("first");
    multiple.content.push(ToolContent::Text {
        text: "second".into(),
    });
    assert!(!has_single_untruncated_text_part(&multiple));
    assert_eq!(text_of(&multiple), "first\nsecond");
}

#[test]
fn notices() {
    let (description, text, metadata) =
        notice("cm_1", JobStatus::Completed, Some("result: done"), None);
    assert_eq!(description, "Script");
    assert_eq!(
        text,
        "<background-result kind=\"codemode\" id=\"cm_1\" state=\"completed\">\nresult: done\n</background-result>"
    );
    assert_eq!(
        serde_json::to_value(metadata).unwrap(),
        json!({ "source": "codemode", "jobID": "cm_1", "state": "completed" })
    );
    // A failed script reports its error; one still running at a restart was interrupted by it.
    assert_eq!(
        notice("cm_2", JobStatus::Error, None, Some("boom")).1,
        "<background-result kind=\"codemode\" id=\"cm_2\" state=\"error\">\nboom\n</background-result>"
    );
    assert_eq!(
        notice("cm_3", JobStatus::Running, Some("partial"), None).1,
        "<background-result kind=\"codemode\" id=\"cm_3\" state=\"cancelled\">\nInterrupted by server restart.\n</background-result>"
    );
    assert_eq!(
        notice("cm_4", JobStatus::Cancelled, None, None).1,
        "<background-result kind=\"codemode\" id=\"cm_4\" state=\"cancelled\">\ncancelled\n</background-result>"
    );
    let receipt = receipt("cm_5");
    assert_eq!(
        receipt.output,
        Some(
            json!({ "output": "Script cm_5 is still running; its result will arrive in this session.", "toolCalls": [], "files": [] })
        )
    );
    assert_eq!(
        serde_json::to_value(receipt.metadata).unwrap(),
        json!({ "jobID": "cm_5" })
    );
    assert!(id().starts_with("cm_"));
}

#[tokio::test]
async fn recovered_job_keeps_its_job_and_notification_ids_in_background() {
    let temp = tempfile::tempdir().unwrap();
    let mut global = oc_util::Global::resolve();
    global.data = temp.path().join("data");
    std::fs::create_dir_all(&global.data).unwrap();
    let db = oc_storage::Database::open(&global.data.join("opencode.db"), &global.data).unwrap();
    let app = App::new(global, db, "test");
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let host = Arc::new(crate::host::CoreHost {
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
    let ctx = ToolContext {
        automation_id: None,
        session_id: "ses_recovered".into(),
        message_id: "msg_original".into(),
        call_id: "call_original".into(),
        agent: "build".into(),
        directory: PathBuf::from("/tmp"),
        worktree: PathBuf::from("/tmp"),
        project_id: "global".into(),
        workspace_id: None,
        global: app.global.clone(),
        cancel: CancellationToken::new(),
        stop: oc_tools::Stop::none(),
        progress: Arc::new(|_| {}),
        config: Arc::new(oc_tools::tool::ToolConfig::default()),
        host,
        codemode: false,
    };
    let job_id = "cm_recovered".to_string();
    let notification_id = "msg_recovered_notification".to_string();
    let execute: Execute = Box::new(move |_| {
        Box::pin(async move {
            let _ = release_rx.await;
            Ok(ToolResult::text("continued"))
        })
    });
    let result = run(
        app.clone(),
        job_id.clone(),
        ctx,
        Output {
            max_lines: 100,
            max_bytes: 10_000,
            data: temp.path().to_path_buf(),
        },
        execute,
        Options {
            background: true,
            notification_id: Some(notification_id.clone()),
            ..Options::default()
        },
    )
    .await
    .expect("background recovery returns the normal receipt");
    assert_eq!(result.metadata.unwrap().get("jobID"), Some(&json!(job_id)));
    let row = app
        .jobs
        .pending_background()
        .into_iter()
        .find(|row| row["id"] == job_id)
        .expect("recovered job remains pending");
    assert_eq!(row["notificationID"], notification_id);
    assert_eq!(row["recovery"]["jobID"], job_id);
    assert_eq!(row["status"], "running");
    let _ = release_tx.send(());
    let _ = app.jobs.wait("cm_recovered").await;
}

#[tokio::test]
async fn cancelled_foreground_job_settles_the_call_without_waiting_for_its_result() {
    // #68387: a job stopped from inside a child agent settles cancelled while its run
    // future is still in flight (and will never send a result). The blocked call must
    // end interrupted instead of waiting on that result forever.
    let temp = tempfile::tempdir().unwrap();
    let mut global = oc_util::Global::resolve();
    global.data = temp.path().join("data");
    std::fs::create_dir_all(&global.data).unwrap();
    let db = oc_storage::Database::open(&global.data.join("opencode.db"), &global.data).unwrap();
    let app = App::new(global, db, "test");
    let host = Arc::new(crate::host::CoreHost {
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
    let ctx = ToolContext {
        automation_id: None,
        session_id: "ses_child_stop".into(),
        message_id: "msg_child_stop".into(),
        call_id: "call_child_stop".into(),
        agent: "build".into(),
        directory: PathBuf::from("/tmp"),
        worktree: PathBuf::from("/tmp"),
        project_id: "global".into(),
        workspace_id: None,
        global: app.global.clone(),
        cancel: CancellationToken::new(),
        stop: oc_tools::Stop::none(),
        progress: Arc::new(|_| {}),
        config: Arc::new(oc_tools::tool::ToolConfig::default()),
        host,
        codemode: false,
    };
    let job_id = "cm_child_stop".to_string();
    let execute: Execute = Box::new(move |_| Box::pin(std::future::pending::<Exit>()));
    let run_app = app.clone();
    let run_job_id = job_id.clone();
    let call = tokio::spawn(async move {
        run(
            run_app,
            run_job_id,
            ctx,
            Output {
                max_lines: 100,
                max_bytes: 10_000,
                data: temp.path().to_path_buf(),
            },
            execute,
            Options {
                background: false,
                timeout_ms: Some(60_000),
                ..Options::default()
            },
        )
        .await
    });
    // Let the call start and block on its job, then stop the job as a child agent would.
    while app.jobs.get(&job_id).is_none() {
        tokio::task::yield_now().await;
    }
    app.jobs.cancel(&job_id);
    let exit = tokio::time::timeout(std::time::Duration::from_secs(5), call)
        .await
        .expect("cancelled foreground call settles instead of deadlocking")
        .unwrap();
    assert_eq!(exit.unwrap_err().kind, ToolErrorKind::Interrupted);
}

fn bg_test_app() -> (tempfile::TempDir, Arc<App>) {
    let temp = tempfile::tempdir().unwrap();
    let mut global = oc_util::Global::resolve();
    global.data = temp.path().join("data");
    std::fs::create_dir_all(&global.data).unwrap();
    let db = oc_storage::Database::open(&global.data.join("opencode.db"), &global.data).unwrap();
    let app = App::new(global, db, "test");
    (temp, app)
}

fn seed_session(app: &App, session_id: &str) {
    app.db
        .with(|c| {
            c.execute_batch(
                "INSERT OR IGNORE INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/project', 0, 0, '[]');",
            )?;
            c.execute(
                "INSERT OR IGNORE INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated) VALUES (?1, 'global', ?1, '/project', 'test', 0, 0)",
                rusqlite::params![session_id],
            )?;
            Ok(())
        })
        .expect("seed session");
}

fn bg_ctx(app: &Arc<App>, session_id: &str) -> ToolContext {
    ToolContext {
        automation_id: None,
        session_id: session_id.into(),
        message_id: format!("msg_{session_id}"),
        call_id: format!("call_{session_id}"),
        agent: "build".into(),
        directory: PathBuf::from("/tmp"),
        worktree: PathBuf::from("/tmp"),
        project_id: "global".into(),
        workspace_id: None,
        global: app.global.clone(),
        cancel: CancellationToken::new(),
        stop: oc_tools::Stop::none(),
        progress: Arc::new(|_| {}),
        config: Arc::new(oc_tools::tool::ToolConfig::default()),
        host: Arc::new(crate::host::CoreHost {
            app: app.clone(),
            skills: Arc::new(Vec::new()),
            mcp_skill_entries: Arc::new(parking_lot::RwLock::new(Default::default())),
            mcp: None,
            location: None,
            engine: None,
            blocking_parent: None,
            opencode_api_enabled: false,
            env_secret_project: None,
        }),
        codemode: false,
    }
}

async fn start_pending_background(
    app: &Arc<App>,
    temp: &tempfile::TempDir,
    session_id: &str,
) -> String {
    seed_session(app, session_id);
    let execute: Execute = Box::new(move |_| Box::pin(std::future::pending::<Exit>()));
    let receipt = run(
        app.clone(),
        format!("cm_{session_id}"),
        bg_ctx(app, session_id),
        Output {
            max_lines: 100,
            max_bytes: 10_000,
            data: temp.path().to_path_buf(),
        },
        execute,
        Options {
            background: true,
            ..Options::default()
        },
    )
    .await
    .expect("background script starts");
    receipt
        .metadata
        .and_then(|m| m.get("jobID").cloned())
        .and_then(|v| v.as_str().map(str::to_string))
        .expect("receipt carries the job id")
}

fn synthetic_notices(app: &App, session_id: &str) -> Vec<crate::inbox::InboxRow> {
    crate::inbox::list(&app.bus, session_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|row| row.kind == "synthetic")
        .collect()
}

#[tokio::test]
async fn caller_cancel_of_background_script_delivers_cancelled_notice() {
    let (temp, app) = bg_test_app();
    let job_id = start_pending_background(&app, &temp, "ses_bg_cancel").await;
    app.jobs.cancel(&job_id);
    // The cancelled notice is admitted and the outbox row acknowledged.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let notices = synthetic_notices(&app, "ses_bg_cancel");
        if !notices.is_empty() {
            let metadata = &notices[0].payload["metadata"];
            assert_eq!(metadata["jobID"], job_id);
            assert_eq!(metadata["state"], "cancelled");
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "cancelled notice never arrived"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        app.jobs
            .pending_background()
            .iter()
            .all(|row| row["id"] != job_id),
        "outbox row completed after delivery"
    );
}

#[tokio::test]
async fn teardown_cancel_of_background_script_stays_silent() {
    let (temp, app) = bg_test_app();
    let job_id = start_pending_background(&app, &temp, "ses_bg_teardown").await;
    app.jobs.cancel_session("ses_bg_teardown");
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert!(
        synthetic_notices(&app, "ses_bg_teardown").is_empty(),
        "teardown cancel must not wake the session it interrupted"
    );
    assert!(app.jobs.get(&job_id).is_none());
}
