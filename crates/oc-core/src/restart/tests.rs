//! Unit tests for `restart`.

use super::*;
use crate::app::App;
use tokio::sync::broadcast;

fn test_global(root: &std::path::Path) -> oc_util::Global {
    let mut global = oc_util::Global::resolve();
    for dir in ["data", "config", "cache", "state", "bin", "tmp", "work"] {
        let path = root.join(dir);
        std::fs::create_dir_all(&path).unwrap();
        match dir {
            "data" => global.data = path,
            "config" => global.config = path,
            "cache" => global.cache = path,
            "state" => global.state = path,
            "bin" => global.bin = path,
            "tmp" => global.tmp = path,
            _ => {}
        }
    }
    global
}

/// End to end across a restart at the Engine level: server A stops with a subagent
/// report woken on its parent (`wake_on_restart` row); server B — a fresh Engine on the
/// same database file — boots, runs `resume_suspended`, and the deferred wake starts
/// the parent's execution. (The SQL transitions themselves are covered in `wake::tests`;
/// this pins the boot sweep wiring: `pending_wakes` → deferred notices → `wake_owner`.)
#[tokio::test]
async fn a_restarted_server_wakes_the_parent_a_stopped_one_left_behind() {
    let tmp = tempfile::tempdir().unwrap();
    let global = test_global(tmp.path());
    let db_path = global.data.join("opencode.db");
    // Process A: seed the parent and its synthetic report row, transfer the wake
    // doorbell onto it, then stop (drop the database handle).
    {
        let db = oc_storage::Database::open(&db_path, &global.data).unwrap();
        db.with(|c| {
            c.execute_batch(
                "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]');
                     INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated) VALUES
                       ('ses_p', 'global', 's', '/tmp', 'v', 1, 1);",
            )
        })
        .unwrap();
        db.with(|c| {
            c.execute(
                "INSERT INTO session_inbox (id, session_id, type, delivery, payload, enqueued_seq, time_created) \
                     VALUES ('msg_report','ses_p','synthetic','steer','{}',4,0)",
                [],
            )
        })
        .unwrap();
        db.with(|c| crate::wake::transfer_wake(c, "msg_report", "ses_p"))
            .unwrap();
        let wake: i64 = db
            .with(|c| {
                c.query_row(
                    "SELECT wake_on_restart FROM session_inbox WHERE id = 'msg_report'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(wake, 1, "process A left a restart doorbell on the parent");
    }

    // Process B: fresh Engine on the same database file.
    let db = oc_storage::Database::open(&db_path, &global.data).unwrap();
    let app = App::new(global, db, "2.4.6");
    let engine = crate::runner::Engine::new(app.clone(), &crate::services::default_services(&app));
    engine.install();
    let mut events = app.bus.subscribe();

    let resumed = engine
        .resume_suspended()
        .await
        .expect("boot sweep succeeds");
    assert_eq!(resumed, 0, "no background jobs were pending to resume");

    // The deferred wake must start the parent's execution.
    let started = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Ok(ev) => {
                    if ev.kind == "session.execution.started"
                        && ev.data.get("sessionID").and_then(Value::as_str) == Some("ses_p")
                    {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => {
                    panic!("bus closed before execution started")
                }
            }
        }
    })
    .await;
    assert!(
        started.is_ok(),
        "restarted server never woke the parent session"
    );
}

/// b6dd1d3f39 (#68382): a still-running backgrounded Code Mode script that this boot cannot
/// resume (no saved continuation) reports its interruption notice with a wake, so an idle
/// non-worker owner actually runs and reads it instead of the notice sitting unpromoted.
#[tokio::test]
async fn failed_codemode_resume_wakes_idle_owner_at_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let global = test_global(tmp.path());
    let db_path = global.data.join("opencode.db");
    let work = global.data.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(
        work.join("opencode.json"),
        r#"{"experimental":{"full_codemode":true}}"#,
    )
    .unwrap();
    let directory = work.display().to_string();
    {
        let db = oc_storage::Database::open(&db_path, &global.data).unwrap();
        db.with(|c| {
            c.execute_batch(
                "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]');",
            )?;
            c.execute(
                "INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated) VALUES ('ses_owner', 'global', 's', ?1, 'v', 1, 1)",
                [&directory],
            )?;
            c.execute(
                "INSERT INTO job (notification_id, id, session_id, kind, title, status, recovery, time_created, time_updated) \
                 VALUES ('msg_cm_failed', 'cm_failed', 'ses_owner', 'codemode', 'Script', 'running', \
                         '{\"kind\":\"codemode\",\"sessionID\":\"ses_owner\",\"jobID\":\"cm_failed\"}', 0, 0)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    }

    let db = oc_storage::Database::open(&db_path, &global.data).unwrap();
    let app = App::new(global, db, "2.4.6");
    let engine = crate::runner::Engine::new(app.clone(), &crate::services::default_services(&app));
    engine.install();
    let mut events = app.bus.subscribe();
    engine
        .resume_suspended()
        .await
        .expect("boot sweep succeeds");

    // The notice is admitted and its outbox row acknowledged…
    let notices = crate::inbox::list(&app.bus, "ses_owner").unwrap_or_default();
    let messages = app.db.session_messages("ses_owner").unwrap_or_default();
    let admitted = notices.iter().any(|row| row.kind == "synthetic")
        || messages.iter().any(|(_, m)| {
            matches!(m, oc_schema::Message::Synthetic { text, .. } if text.contains("Interrupted by server restart"))
        });
    assert!(admitted, "interruption notice admitted for the owner");
    assert!(
        app.jobs
            .pending_background()
            .iter()
            .all(|row| row["id"] != "cm_failed"),
        "job row completed after delivery"
    );

    // …and the deferred wake starts the idle owner's execution so it can read the notice.
    let started = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Ok(ev) => {
                    if ev.kind == "session.execution.started"
                        && ev.data.get("sessionID").and_then(Value::as_str) == Some("ses_owner")
                    {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => {
                    panic!("bus closed before execution started")
                }
            }
        }
    })
    .await;
    assert!(
        started.is_ok(),
        "failed-resume notice never woke the idle owner"
    );
}

/// Combined live-provider recovery (G7): a real provider stream (local stub)
/// drives parent → subagent tool → child blocked mid-stream; Engine A is
/// shut down mid-child; Engine B resumes the child against the same stub,
/// which now answers; the child completes and reports to the parent
/// exactly once, and the parent runs again to completion.
#[tokio::test]
async fn a_child_blocked_on_a_live_provider_is_resumed_by_a_fresh_engine() {
    use std::sync::Arc as StdArc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // --- stub provider: route by sniffing the request body ---
    let release_child = StdArc::new(AtomicBool::new(false));
    let child_hits = StdArc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let stub = {
        let release_child = release_child.clone();
        let child_hits = child_hits.clone();
        let origin_c = origin.clone();
        tokio::spawn(async move {
            let _ = origin_c;
            loop {
                let mut stream = match listener.accept().await {
                    Ok((s, _)) => s,
                    Err(_) => continue,
                };
                let release_child = release_child.clone();
                let child_hits = child_hits.clone();
                tokio::spawn(async move {
                    // Read one HTTP request (headers + content-length body).
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 8192];
                    let mut body_at = None;
                    let mut need = 0usize;
                    loop {
                        match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => {
                                buf.extend_from_slice(&tmp[..n]);
                                if body_at.is_none()
                                    && let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                                {
                                    let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                                    need = head
                                        .lines()
                                        .find_map(|l| {
                                            l.strip_prefix("content-length:")
                                                .and_then(|v| v.trim().parse().ok())
                                        })
                                        .unwrap_or(0);
                                    body_at = Some(p + 4);
                                    if head.contains("expect: 100-continue") {
                                        let _ = stream
                                            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                                            .await;
                                    }
                                }
                                if let Some(at) = body_at
                                    && buf.len() >= at + need
                                {
                                    break;
                                }
                            }
                        }
                    }
                    let at = body_at.unwrap_or(buf.len());
                    let body = String::from_utf8_lossy(&buf[at..]).into_owned();
                    let _ = body;
                    let req_body = String::from_utf8_lossy(&buf[at..]).into_owned();
                    let has_tool_role = req_body.contains("\"role\":\"tool\"")
                        || req_body.contains("\"role\": \"tool\"");
                    let chunk = |delta: Value, finish: Option<&str>| -> String {
                        format!(
                            "data: {}\n\n",
                            json!({"id":"chatcmpl-stub","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":delta,"finish_reason":finish}]})
                        )
                    };
                    let sse = |parts: Vec<String>| -> String {
                        let mut out = String::new();
                        for p in parts {
                            out.push_str(&p);
                        }
                        out.push_str("data: [DONE]\n\n");
                        out
                    };
                    // Route by parsed user texts (substring routing misfires
                    // on system-prompt prose).
                    let parsed: Value = serde_json::from_str(&req_body).unwrap_or(Value::Null);
                    let user_texts: Vec<String> = parsed
                        .get("messages")
                        .and_then(|m| m.as_array())
                        .map(|ms| {
                            ms.iter()
                                .filter(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
                                .filter_map(|m| match m.get("content") {
                                    Some(Value::String(s)) => Some(s.clone()),
                                    Some(Value::Array(parts)) => Some(
                                        parts
                                            .iter()
                                            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                                            .collect::<Vec<_>>()
                                            .join("\n"),
                                    ),
                                    _ => None,
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let is_child =
                        user_texts.iter().any(|t| t.ends_with("\ndo it")) && !has_tool_role;
                    let payload: String = if req_body.contains("name conversations") {
                        sse(vec![
                            chunk(json!({"role":"assistant","content":"Title"}), None),
                            chunk(json!({}), Some("stop")),
                        ])
                    } else if is_child {
                        // Child (subagent) request: block the first one
                        // until released (simulates mid-stream kill), then
                        // answer on the resumed attempt.
                        let hit = child_hits.fetch_add(1, Ordering::SeqCst) + 1;
                        if hit == 1 {
                            while !release_child.load(Ordering::SeqCst) {
                                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                            }
                        }
                        sse(vec![
                            chunk(json!({"role":"assistant","content":"child done"}), None),
                            chunk(json!({}), Some("stop")),
                        ])
                    } else if has_tool_role {
                        sse(vec![
                            chunk(json!({"role":"assistant","content":"parent done"}), None),
                            chunk(json!({}), Some("stop")),
                        ])
                    } else {
                        sse(vec![
                            chunk(
                                json!({"role":"assistant","tool_calls":[{"index":0,"id":"call_stub_0","type":"function","function":{"name":"subagent","arguments":json!({"agent":"explore","description":"probe task","prompt":"do it"}).to_string()}}]}),
                                None,
                            ),
                            chunk(json!({}), Some("tool_calls")),
                        ])
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\n\r\n{payload}"
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.flush().await;
                });
            }
        })
    };

    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(
        work.join("opencode.json"),
        json!({
            "provider": {"probe": {"npm": "@ai-sdk/openai-compatible", "options": {"baseURL": format!("{origin}/v1"), "apiKey": "sk-test"}, "models": {"m": {"id": "m", "name": "Probe Model"}}}},
            "model": "probe/m"
        })
        .to_string(),
    )
    .unwrap();
    let work_dir = work.to_string_lossy().into_owned();
    let db_path = tmp.path().join("data").join("opencode.db");
    std::fs::create_dir_all(tmp.path().join("data")).unwrap();

    let idle_succeeded = |db: &oc_storage::Database, session_id: &str| -> i64 {
        db.with(|c| {
            let n: i64 = c.query_row(
                "SELECT COUNT(*) FROM session_message WHERE session_id = ? AND type = 'idle' AND data LIKE '%\"outcome\":\"succeeded\"%'",
                [session_id],
                |r| r.get(0),
            )?;
            Ok(n)
        })
        .unwrap_or(0)
    };

    // --- Process A: parent prompts, subagent launches, child blocks ---
    let parent_id: String;
    {
        let global = test_global(tmp.path());
        let db = oc_storage::Database::open(&db_path, &global.data).unwrap();
        let app = App::new(global, db, "2.4.6");
        let engine =
            crate::runner::Engine::new(app.clone(), &crate::services::default_services(&app));
        engine.install();
        engine.location(&work_dir).await.expect("location loads");
        let parent = app
            .sessions
            .create(crate::session::CreateInput {
                id: None,
                parent_id: None,
                location: Some(oc_schema::types::LocationRef {
                    directory: work_dir.clone(),
                    workspace_id: None,
                }),
                title: None,
                agent: Some("build".into()),
                model: Some(oc_schema::types::ModelRef {
                    provider_id: "probe".into(),
                    id: "m".into(),
                    variant: None,
                }),
                metadata: None,
                permissions: None,
            })
            .await
            .expect("parent session creates");
        parent_id = parent.id.clone();
        app.sessions
            .prompt(
                &parent_id,
                crate::session::PromptInput {
                    id: None,
                    text: "start task".into(),
                    files: None,
                    agents: None,
                    skills: None,
                    metadata: None,
                    delivery: None,
                },
            )
            .await
            .expect("prompt admitted");
        let coordinator = app.coordinator().clone();
        let run_parent = parent_id.clone();
        let run_task = tokio::spawn(async move { coordinator.run(&run_parent).await });
        // Parent finishes its first turn once the subagent is launched.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            if idle_succeeded(&app.db, &parent_id) >= 1 && child_hits.load(Ordering::SeqCst) >= 1 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "parent never settled its first turn / child never started (idle-succeeded={}, child_hits={})",
                idle_succeeded(&app.db, &parent_id),
                child_hits.load(Ordering::SeqCst)
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let running_sub = app
            .jobs
            .pending_background()
            .iter()
            .any(|r| r["status"] == "running" && r["recovery"]["kind"] == "subagent");
        assert!(
            running_sub,
            "subagent job row must be Running before shutdown"
        );
        // Kill: shutdown interrupts the child, keeping claim + job row.
        app.coordinator().shutdown().await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), run_task).await;
    }
    release_child.store(true, Ordering::SeqCst);

    // --- Process B: fresh Engine resumes the child on the same DB ---
    let global = test_global(tmp.path());
    let db = oc_storage::Database::open(&db_path, &global.data).unwrap();
    let app = App::new(global, db, "2.4.6");
    let engine = crate::runner::Engine::new(app.clone(), &crate::services::default_services(&app));
    engine.install();
    let resumed = engine
        .resume_suspended()
        .await
        .expect("boot sweep succeeds");
    assert!(resumed >= 1, "suspended child was not resumed");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut saw_report = false;
    loop {
        let reports: i64 = app
            .db
            .with(|c| {
                let n: i64 = c.query_row(
                    "SELECT COUNT(*) FROM session_message WHERE session_id = ? AND type = 'synthetic'",
                    [&parent_id],
                    |r| r.get(0),
                )?;
                Ok(n)
            })
            .unwrap_or(0);
        let parent_idle = idle_succeeded(&app.db, &parent_id);
        // The inbox row is consumed when the parent's resumed execution
        // promotes it, so observe it rather than recounting at the end.
        if reports >= 1 {
            saw_report = true;
        }
        if saw_report && parent_idle >= 2 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "child never resumed/reported (reports={reports}, parent_idle_succeeded={parent_idle})"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let reports: i64 = app
        .db
        .with(|c| {
            let n: i64 = c.query_row(
                "SELECT COUNT(*) FROM session_message WHERE session_id = ? AND type = 'synthetic'",
                [&parent_id],
                |r| r.get(0),
            )?;
            Ok(n)
        })
        .unwrap_or(0);
    assert!(saw_report, "parent receives exactly one subagent report");
    assert_eq!(reports, 1, "parent receives exactly one subagent report");
    stub.abort();
}
