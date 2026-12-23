use super::*;

/// tool-shell.test.ts (2.4.1, #65269): commands the scanner can't analyze.
#[cfg(unix)]
#[tokio::test]
async fn shell_tool_unanalyzable_commands() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let mut ctx = context(dir.path(), host.clone());
    ctx.config = Arc::new(ToolConfig {
        shell: Some("/bin/sh".into()),
        ..ToolConfig::default()
    });
    let service = crate::shell::service::ShellService::new(dir.path().join(".data"), None);
    let tool = tools::shell::ShellTool::new(service);
    let marker = dir.path().join("marker");
    let command = "alias p=true; printf hello > marker";
    let rule = |action: &str, resource: &str, effect: Effect| PermissionRule {
        action: action.into(),
        resource: resource.into(),
        effect,
    };

    // Denied when a shell deny rule could be bypassed.
    *host.rules.lock() = vec![
        rule("*", "*", Effect::Allow),
        rule("shell", "rm *", Effect::Deny),
    ];
    let err = run(&tool, json!({"command": command}), ctx.clone())
        .await
        .unwrap_err();
    assert!(
        err.model_message().contains("Portable shell scanner cannot analyze command: dynamic-execution. A shell deny rule is configured"),
        "{}",
        err.model_message()
    );
    assert!(host.requests.lock().is_empty());
    assert!(!marker.exists());

    // Otherwise asks for the exact command and any directory, without saving.
    *host.rules.lock() = vec![rule("shell", "alias *", Effect::Allow)];
    run(&tool, json!({"command": command}), ctx.clone())
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "hello");
    let requests: Vec<_> = host
        .requests
        .lock()
        .drain(..)
        .map(|r| (r.action, r.resources, r.save, r.metadata.map(Value::Object)))
        .collect();
    assert_eq!(
        requests,
        vec![
            (
                "external_directory".to_string(),
                vec!["*".to_string()],
                None,
                None
            ),
            (
                "shell".to_string(),
                vec![command.to_string()],
                None,
                Some(json!({"reason": "dynamic-execution"}))
            ),
        ]
    );

    // Malformed syntax asks too, and a rejected approval runs nothing.
    std::fs::remove_file(&marker).unwrap();
    let malformed = "printf hello > marker\necho \"";
    *host.denied_resource.lock() = Some(malformed.to_string());
    let err = run(&tool, json!({"command": malformed}), ctx.clone())
        .await
        .unwrap_err();
    assert!(
        err.model_message().contains("Permission denied: shell"),
        "{}",
        err.model_message()
    );
    let requests: Vec<_> = host
        .requests
        .lock()
        .drain(..)
        .map(|r| (r.action, r.resources, r.save, r.metadata.map(Value::Object)))
        .collect();
    assert_eq!(
        requests,
        vec![
            (
                "external_directory".to_string(),
                vec!["*".to_string()],
                None,
                None
            ),
            (
                "shell".to_string(),
                vec![malformed.to_string()],
                None,
                Some(json!({"reason": "unterminated-quote"}))
            ),
        ]
    );
    assert!(!marker.exists());
}

#[tokio::test]
async fn registry_snapshot_and_execute() {
    let dir = tempfile::tempdir().unwrap();
    let http = reqwest::Client::new();
    let store: Arc<dyn crate::websearch::WebSearchStore> = Arc::new(NullStore);
    let services = tools::Services {
        formatter: Arc::new(Formatter::new()),
        ripgrep: Arc::new(crate::ripgrep::Ripgrep::new(
            dir.path().join("bin"),
            http.clone(),
        )),
        shell: crate::shell::service::ShellService::new(dir.path().to_path_buf(), None),
        websearch: Arc::new(crate::websearch::WebSearch::new(store, http.clone())),
        http,
    };
    let mut registry = Registry::new();
    tools::register_builtins(&mut registry, &services);
    assert!(registry.errors().is_empty());
    let rules = vec![PermissionRule {
        action: "webfetch".into(),
        resource: "*".into(),
        effect: Effect::Deny,
    }];
    let snapshot = registry.snapshot(&rules);
    let names: Vec<String> = snapshot
        .registered_definitions()
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert_eq!(
        names,
        vec![
            "edit",
            "glob",
            "grep",
            "patch",
            "question",
            "read",
            "shell",
            "skill",
            "subagent",
            "todowrite",
            "websearch",
            "write"
        ]
    );
    // 12 since v2.6.3 alignment (f731ca0) added opencode_session_create
    // as a codemode tool.
    assert_eq!(snapshot.codemode.len(), 12);
    assert!(snapshot.codemode_tool("opencode_session_create").is_some());
    assert!(snapshot.codemode_tool("cd").is_some());
    assert!(snapshot.codemode_tool("generate_image").is_some());
    assert!(snapshot.direct_tool("generate_image").is_none());
    assert!(snapshot.codemode_tool("generate_video").is_some());
    assert!(snapshot.direct_tool("generate_video").is_none());
    let claude = DefinitionContext {
        model_id: Some("claude-sonnet".into()),
        shell: Some("/bin/bash".into()),
        ..Default::default()
    };
    let defs = snapshot.definitions(&claude, None);
    let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    assert!(!names.contains(&"patch"));
    assert!(
        defs.iter()
            .find(|d| d.name == "shell")
            .unwrap()
            .description
            .contains("using bash.")
    );
    let gpt = DefinitionContext {
        model_id: Some("gpt-5".into()),
        ..Default::default()
    };
    let names: Vec<String> = snapshot
        .definitions(&gpt, None)
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert!(
        names.contains(&"patch".to_string())
            && !names.contains(&"edit".to_string())
            && !names.contains(&"write".to_string())
    );

    let host = Arc::new(MockHost::default());
    let ctx = context(dir.path(), host);
    let advertised: HashSet<String> = names.into_iter().collect();
    let err = snapshot
        .execute("edit", json!({}), ctx.clone(), Some(&advertised), &NoHooks)
        .await
        .unwrap_err();
    assert_eq!(err.message, "Tool is not available for this request: edit");
    let err = snapshot
        .execute("nope", json!({}), ctx.clone(), None, &NoHooks)
        .await
        .unwrap_err();
    assert_eq!(
        err.message,
        "No tool named \"nope\" is currently available. Please use a tool from the available tool list."
    );
    let err = snapshot
        .execute("webfetch", json!({}), ctx.clone(), None, &NoHooks)
        .await
        .unwrap_err();
    assert!(err.message.starts_with("No tool named \"webfetch\""));
    let disabled = registry.snapshot(&[PermissionRule {
        action: "*".into(),
        resource: "*".into(),
        effect: Effect::Deny,
    }]);
    assert!(disabled.direct.is_empty());
    assert!(!disabled.execute_enabled);
}

/// tool-shell.test.ts (2.3.1, #64284/#64335): with `full_codemode`, `tools.shell` waits 10 minutes by default, takes
/// no `background`, and a shorter timeout still moves the command to the background.
#[cfg(unix)]
#[tokio::test]
async fn code_mode_shell_has_the_long_default_and_no_background() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let mut ctx = context(dir.path(), host.clone());
    ctx.config = Arc::new(ToolConfig {
        shell: Some("/bin/sh".into()),
        ..ToolConfig::default()
    });
    let service = crate::shell::service::ShellService::new(dir.path().join(".data"), None);
    let shell: Arc<dyn Tool> = Arc::new(tools::shell::ShellTool::new(service.clone()));
    let tool = tools::code_mode::variant(&shell).unwrap();
    let options = tool.options();
    assert!(options.codemode && options.pinned);
    let ok = run(
        tool.as_ref(),
        json!({"command": "printf body; exit 7"}),
        ctx.clone(),
    )
    .await
    .unwrap();
    let output = ok.output.unwrap();
    assert_eq!(
        (output["output"].clone(), output["exitCode"].clone()),
        (json!("body"), json!(7))
    );
    let ok = run(
        tool.as_ref(),
        json!({"command": "printf started; sleep 1; printf ' done'", "timeout": 10}),
        ctx.clone(),
    )
    .await
    .unwrap();
    let output = ok.output.unwrap();
    assert!(
        output["output"]
            .as_str()
            .unwrap()
            .contains("did not finish within its timeout of 0.01 seconds"),
        "{output}"
    );
    assert!(
        output["shellID"].as_str().unwrap().starts_with("sh_"),
        "{output}"
    );
    assert_eq!(output["exitCode"], json!(null));
    let ok = run(
        tool.as_ref(),
        json!({"command": "printf zero", "timeout": 0}),
        ctx.clone(),
    )
    .await
    .unwrap();
    assert_eq!(ok.output.unwrap()["output"], json!("zero"));
    assert_eq!(*host.shell_timeouts.lock(), [600_000, 10, 600_000]);
    // A `background` key is not part of the input: the command runs in the foreground.
    let ok = run(
        tool.as_ref(),
        json!({"command": "printf fore", "background": true}),
        ctx.clone(),
    )
    .await
    .unwrap();
    let output = ok.output.unwrap();
    assert_eq!(
        output.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["exitCode", "truncated", "wallTimeSeconds", "output"]
    );
    assert_eq!(output["truncated"], json!(false));
    assert_eq!(output["output"], json!("fore"));
    assert_eq!(host.shell_timeouts.lock().last(), Some(&600_000));
    // Without the flag the direct tool keeps its 2-minute default.
    run(
        shell.as_ref(),
        json!({"command": "printf direct"}),
        ctx.clone(),
    )
    .await
    .unwrap();
    assert_eq!(host.shell_timeouts.lock().last(), Some(&120_000));
}
