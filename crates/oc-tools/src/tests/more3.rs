use super::*;

#[tokio::test]
async fn patch_tool_flow() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let ctx = context(dir.path(), host.clone());
    std::fs::write(
        dir.path().join("app.py"),
        "def greet():\n    print(\"Hi\")\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("old.txt"), "bye\n").unwrap();
    let tool = tools::patch::PatchTool::new(Arc::new(Formatter::new()));
    let patch = "*** Begin Patch\n*** Add File: hello.txt\n+Hello world\n*** Update File: app.py\n*** Move to: main.py\n@@ def greet():\n-    print(\"Hi\")\n+    print(\"Hello, world!\")\n*** Delete File: old.txt\n*** End Patch";
    let ok = run(&tool, json!({"patchText": patch}), ctx.clone())
        .await
        .unwrap();
    assert_eq!(
        text(&ok),
        "Success. Updated the following files:\nA hello.txt\nM main.py\nD old.txt"
    );
    // tool-patch.test.ts (2.3.0, #63618): the structured output is empty; the files are metadata.
    assert_eq!(ok.output, Some(json!({})));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("hello.txt")).unwrap(),
        "Hello world\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("main.py")).unwrap(),
        "def greet():\n    print(\"Hello, world!\")\n"
    );
    assert!(!dir.path().join("app.py").exists());
    assert!(!dir.path().join("old.txt").exists());
    let request = host.requests.lock().last().cloned().unwrap();
    assert_eq!(
        request.resources,
        vec!["hello.txt", "app.py", "main.py", "old.txt"]
    );
    let metadata = request.metadata.unwrap();
    assert_eq!(
        metadata["filepath"],
        json!("hello.txt, app.py, main.py, old.txt")
    );
    let files = &ok.metadata.as_ref().unwrap()["files"];
    assert_eq!(files[1]["file"], json!("main.py"));
    assert!(
        files[1]["patch"]
            .as_str()
            .unwrap()
            .contains("\n-    print(\"Hi\")\n+    print(\"Hello, world!\")")
    );

    let err = run(&tool, json!({"patchText": "nope"}), ctx.clone())
        .await
        .unwrap_err();
    assert_eq!(
        err.message,
        "patch verification failed: The first line of the patch must be '*** Begin Patch'"
    );
    let err = run(
        &tool,
        json!({"patchText": "*** Begin Patch\n*** End Patch"}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.message, "patch rejected: empty patch");
    let err = run(&tool, json!({"patchText": ""}), ctx.clone())
        .await
        .unwrap_err();
    assert_eq!(err.message, "patchText is required");
    let err = run(
        &tool,
        json!({"patchText": "*** Begin Patch\n*** Delete File: nothere.txt\n*** End Patch"}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.message,
        "patch verification failed: Failed to delete nothere.txt: file does not exist"
    );
    let err = run(&tool, json!({"patchText": "*** Begin Patch\n*** Update File: hello.txt\n@@\n-nothing\n+x\n*** End Patch"}), ctx.clone()).await.unwrap_err();
    assert_eq!(
        err.message,
        "patch verification failed: Failed to find expected lines in hello.txt:\nnothing"
    );
}

#[tokio::test]
async fn question_flow() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let ctx = context(dir.path(), host.clone());
    let input = json!({"questions": [{"question": "Color?", "header": "Color", "options": [{"label": "Red", "description": "r"}]}]});
    let err = run(&tools::question::QuestionTool, input.clone(), ctx.clone())
        .await
        .unwrap_err();
    assert_eq!(err.kind, ToolErrorKind::QuestionDismissed);
    *host.form.lock() = Some(FormResponse::Cancelled {
        message: Some("not now".into()),
    });
    let err = run(&tools::question::QuestionTool, input.clone(), ctx.clone())
        .await
        .unwrap_err();
    assert_eq!(err.model_message(), "not now");
    let mut answer = oc_schema::Metadata::new();
    answer.insert("q0".into(), json!("Red"));
    *host.form.lock() = Some(FormResponse::Answered(answer));
    let ok = run(&tools::question::QuestionTool, input, ctx)
        .await
        .unwrap();
    assert_eq!(
        text(&ok),
        "User has answered your questions: \"Color?\"=\"Red\". You can now continue with the user's answers in mind."
    );
    let request = host.requests.lock()[0].clone();
    assert_eq!(request.action, "question");
    assert!(request.save.is_none());
}

/// `tool-todo.test.ts`: "registers todowrite on the native tool list and summarizes the update".
#[tokio::test]
async fn todo_flow() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let ctx = context(dir.path(), host.clone());
    let todos = json!([
        { "content": "Write tests", "status": "in_progress" },
        { "content": "Ship it", "status": "pending" },
        { "content": "Read the code", "status": "completed" },
        { "content": "Rewrite everything", "status": "cancelled" },
    ]);
    let ok = run(
        &tools::todo::TodoTool,
        json!({ "todos": todos }),
        ctx.clone(),
    )
    .await
    .unwrap();
    assert_eq!(ok.output, Some(json!({ "todos": todos })));
    assert_eq!(
        text(&ok),
        "Todos updated: 1/4 completed, 1 in progress, 1 pending, 1 cancelled. In progress: \"Write tests\""
    );
    assert_eq!(ok.metadata.unwrap()["todos"], todos);
    let request = host.requests.lock()[0].clone();
    assert_eq!(
        (
            request.action.as_str(),
            request.resources.clone(),
            request.save.clone()
        ),
        (
            "todowrite",
            vec!["*".to_string()],
            Some(vec!["*".to_string()])
        )
    );
    let ok = run(&tools::todo::TodoTool, json!({ "todos": [] }), ctx.clone())
        .await
        .unwrap();
    assert_eq!(text(&ok), "Todos cleared");
    let err = run(
        &tools::todo::TodoTool,
        json!({ "todos": [{ "content": "x", "status": "done" }] }),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert!(
        err.message
            .starts_with("Invalid arguments for tool \"todowrite\":\n- todos[0].status: "),
        "{}",
        err.message
    );
    *host.deny.lock() = Some(PermissionError::Corrected {
        feedback: "not now".into(),
    });
    let err = run(&tools::todo::TodoTool, json!({ "todos": [] }), ctx.clone())
        .await
        .unwrap_err();
    assert_eq!(err.message, "Unable to update todos");
    assert_eq!(err.model_message(), "not now");
}

// tool-shell.test.ts "ShellTool stopped" (2.3.0, #62977): a call the user stops keeps the command's output.
#[cfg(unix)]
#[tokio::test]
async fn shell_tool_stopped_by_the_user() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let mut ctx = context(dir.path(), host.clone());
    ctx.config = Arc::new(ToolConfig {
        shell: Some("/bin/sh".into()),
        ..ToolConfig::default()
    });
    let service = crate::shell::service::ShellService::new(dir.path().join(".data"), None);
    let tool = tools::shell::ShellTool::new(service.clone());

    // Stopped once the command printed.
    let stop = crate::Stop::new();
    ctx.stop = stop.clone();
    let call = tokio::spawn({
        let ctx = ctx.clone();
        let tool = tools::shell::ShellTool::new(service.clone());
        async move {
            run(
                &tool,
                json!({"command": "printf 'first\\nsecond\\n'; sleep 60"}),
                ctx,
            )
            .await
        }
    });
    let info = loop {
        if let Some(info) = service
            .list()
            .into_iter()
            .next()
            .filter(|i| service.output(&i.id, None, None).unwrap().size > 0)
        {
            break info;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    assert_eq!(info.metadata.get("callID"), Some(&json!("call_1")));
    assert_eq!(info.metadata.get("sessionID"), Some(&json!("ses_test")));
    assert!(stop.trigger(), "the shell tool listens for its stop");
    let error = call.await.unwrap().unwrap_err();
    let notice = format!(
        "[full output saved to {}]\n\nCommand interrupted by the user (shell ID: {}).",
        info.file, info.id
    );
    assert_eq!(error.to_session_error().kind, "tool.execution");
    assert_eq!(error.model_message(), format!("first\nsecond\n\n{notice}"));
    assert_eq!(
        serde_json::Value::Object(error.metadata.clone().unwrap().as_ref().clone()),
        json!({"interrupted": true, "truncated": false, "shellID": info.id, "notice": notice})
    );
    assert_eq!(
        service.wait(&info.id).await.unwrap().status,
        oc_schema::message::ShellStatus::Killed
    );
    assert_eq!(
        std::fs::read_to_string(&info.file).unwrap(),
        "first\nsecond\n"
    );

    // Already stopped before the command started: it never starts.
    let stop = crate::Stop::new();
    let early = stop.listen().unwrap();
    stop.trigger();
    drop(early);
    ctx.stop = stop;
    let error = run(
        &tool,
        json!({"command": "printf started > started"}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.model_message(),
        "Command interrupted by the user before it started."
    );
    assert!(!dir.path().join("started").exists());
    assert!(service.list().is_empty());
}

// tool-shell.test.ts "stops a command whose call an interrupt cut off, with no handoff to take it over" (2.3.0): an
// interrupted call is dropped wherever it waits, and the drop stops its command (it ends killed, not when it would
// have exited) and cancels its job.
#[cfg(unix)]
#[tokio::test]
async fn shell_tool_interrupted_stops_its_command() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let mut ctx = context(dir.path(), host.clone());
    ctx.config = Arc::new(ToolConfig {
        shell: Some("/bin/sh".into()),
        ..ToolConfig::default()
    });
    let service = crate::shell::service::ShellService::new(dir.path().join(".data"), None);
    let call = tokio::spawn({
        let tool = tools::shell::ShellTool::new(service.clone());
        async move {
            run(
                &tool,
                json!({"command": "printf 'server starting'; sleep 60"}),
                ctx,
            )
            .await
        }
    });
    let info = loop {
        if let Some(info) = service
            .list()
            .into_iter()
            .next()
            .filter(|i| service.output(&i.id, None, None).unwrap().size > 0)
        {
            break info;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    let ended = tokio::time::timeout(std::time::Duration::from_secs(10), service.wait(&info.id))
        .await
        .expect("the command is stopped");
    assert_eq!(
        ended.unwrap().status,
        oc_schema::message::ShellStatus::Killed
    );
    assert_eq!(
        std::fs::read_to_string(&info.file).unwrap(),
        "server starting"
    );
    for _ in 0..500 {
        if !host.cancelled_jobs.lock().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(*host.cancelled_jobs.lock(), vec![info.id.clone()]);
}

#[cfg(unix)]
#[tokio::test]
async fn shell_tool_flow() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let mut ctx = context(dir.path(), host.clone());
    ctx.config = Arc::new(ToolConfig {
        shell: Some("/bin/sh".into()),
        ..ToolConfig::default()
    });
    let service = crate::shell::service::ShellService::new(dir.path().join(".data"), None);
    let tool = tools::shell::ShellTool::new(service.clone());
    let ok = run(
        &tool,
        json!({"command": "echo hello && exit 2"}),
        ctx.clone(),
    )
    .await
    .unwrap();
    assert_eq!(
        ok.content,
        vec![
            oc_schema::ToolContent::Text {
                text: "hello\n".into()
            },
            oc_schema::ToolContent::Text {
                text: "Exit code: 2".into()
            }
        ]
    );
    // tool-shell.test.ts (2.3.0, #63647): the structured output includes exit, truncation and elapsed time.
    let output = ok.output.clone().unwrap();
    assert_eq!(
        output.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["exitCode", "truncated", "wallTimeSeconds", "output"]
    );
    assert_eq!(output["truncated"], json!(false));
    assert_eq!(
        (output["output"].clone(), output["exitCode"].clone()),
        (json!("hello\n"), json!(2))
    );
    assert!(output["wallTimeSeconds"].as_f64().unwrap() >= 0.0);
    let request = host.requests.lock()[0].clone();
    assert_eq!(request.action, "shell");
    assert_eq!(request.resources, vec!["echo hello", "exit 2"]);
    assert_eq!(
        request.save,
        Some(vec!["echo *".to_string(), "exit *".to_string()])
    );
    // tool-shell.test.ts (2.3.1, #63699): a foreground timeout moves the command to the background instead of
    // stopping it, and says so.
    let ok = run(
        &tool,
        json!({"command": "printf started; sleep 1; printf ' done'", "timeout": 10}),
        ctx.clone(),
    )
    .await
    .unwrap();
    let metadata = ok.metadata.clone().unwrap();
    let id = metadata["shellID"].as_str().unwrap().to_string();
    let pid = metadata["pid"].as_u64().unwrap();
    assert_eq!(
        (metadata["status"].clone(), metadata["truncated"].clone()),
        (json!("running"), json!(false))
    );
    assert!(metadata.get("timeout").is_none());
    let output = ok.output.clone().unwrap();
    let file = output["fullOutputPath"].as_str().unwrap().to_string();
    assert_eq!(
        output.as_object().unwrap().keys().collect::<Vec<_>>(),
        [
            "shellID",
            "exitCode",
            "truncated",
            "fullOutputPath",
            "pid",
            "wallTimeSeconds",
            "output"
        ]
    );
    assert!(output["wallTimeSeconds"].as_f64().unwrap() >= 0.01);
    assert_eq!(
        ok.content,
        vec![
            oc_schema::ToolContent::Text {
                text: format!(
                    "Command moved to the background (shell ID: {id}).\nPID: {pid}\nOutput is streaming to: {file}\n\nThe command did not finish within its timeout of 0.01 seconds and was moved to the background. Do not start another copy while it is running."
                )
            },
            oc_schema::ToolContent::Text {
                text: tools::shell::BACKGROUND_INSTRUCTION.into()
            },
        ]
    );
    let finished = tokio::time::timeout(std::time::Duration::from_secs(60), service.wait(&id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (finished.status, finished.exit),
        (oc_schema::message::ShellStatus::Exited, Some(0))
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "started done");
    // A fast foreground command still returns directly, and a timeout of 0 is the default one.
    let ok = run(
        &tool,
        json!({"command": "printf hello", "timeout": 0}),
        ctx.clone(),
    )
    .await
    .unwrap();
    assert_eq!(
        ok.content,
        vec![oc_schema::ToolContent::Text {
            text: "hello".into()
        }]
    );
    // An explicit timeout still stops a background command.
    let ok = run(
        &tool,
        json!({"command": "sleep 30", "background": true, "timeout": 50}),
        ctx.clone(),
    )
    .await
    .unwrap();
    let id = ok.metadata.unwrap()["shellID"]
        .as_str()
        .unwrap()
        .to_string();
    let stopped = tokio::time::timeout(std::time::Duration::from_secs(60), service.wait(&id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stopped.status, oc_schema::message::ShellStatus::Timeout);

    // A background command reports its PID, output file and elapsed time (#63647).
    let ok = run(
        &tool,
        json!({"command": "sleep 0.2", "background": true}),
        ctx.clone(),
    )
    .await
    .unwrap();
    let metadata = ok.metadata.clone().unwrap();
    let pid = metadata["pid"].as_u64().unwrap();
    assert!(pid > 0);
    assert_eq!(
        (metadata["status"].clone(), metadata["truncated"].clone()),
        (json!("running"), json!(false))
    );
    let output = ok.output.clone().unwrap();
    let file = output["fullOutputPath"].as_str().unwrap().to_string();
    assert_eq!(
        output.as_object().unwrap().keys().collect::<Vec<_>>(),
        [
            "shellID",
            "exitCode",
            "truncated",
            "fullOutputPath",
            "pid",
            "wallTimeSeconds",
            "output"
        ]
    );
    assert_eq!(
        (
            output["exitCode"].clone(),
            output["pid"].clone(),
            output["shellID"].clone()
        ),
        (json!(null), json!(pid), metadata["shellID"].clone())
    );
    assert_eq!(
        ok.content[0],
        oc_schema::ToolContent::Text {
            text: format!(
                "Command moved to the background (shell ID: {}).\nPID: {pid}\nOutput is streaming to: {file}",
                metadata["shellID"].as_str().unwrap()
            )
        }
    );
    let err = run(
        &tool,
        json!({"command": "ls", "workdir": "nope"}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.message, "Unable to execute command: ls");
    assert_eq!(
        err.model_message(),
        format!(
            "Working directory does not exist: {}",
            dir.path().join("nope").to_string_lossy()
        )
    );
}

/// shell-daemon.test.ts (2.4.1, #64889): the output directory is created per command, so commands keep working
/// after it is removed while the location stays open.
#[cfg(unix)]
#[tokio::test]
async fn shell_tool_recreates_a_removed_output_directory() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let mut ctx = context(dir.path(), host.clone());
    ctx.config = Arc::new(ToolConfig {
        shell: Some("/bin/sh".into()),
        ..ToolConfig::default()
    });
    let service = crate::shell::service::ShellService::new(dir.path().join(".data"), None);
    let tool = tools::shell::ShellTool::new(service.clone());
    run(&tool, json!({"command": "printf one"}), ctx.clone())
        .await
        .unwrap();
    let output = service.output_dir(&ctx.project_id);
    assert!(output.is_dir());
    std::fs::remove_dir_all(&output).unwrap();
    let ok = run(&tool, json!({"command": "printf two"}), ctx.clone())
        .await
        .unwrap();
    assert_eq!(
        ok.content,
        vec![oc_schema::ToolContent::Text { text: "two".into() }]
    );
    assert!(output.is_dir());
}
