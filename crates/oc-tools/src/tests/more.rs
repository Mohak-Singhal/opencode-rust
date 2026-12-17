use super::*;

#[tokio::test]
async fn edit_tool_flow() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let ctx = context(dir.path(), host.clone());
    std::fs::write(dir.path().join("a.txt"), "\u{FEFF}one\r\ntwo\r\none\r\n").unwrap();
    let tool = tools::edit::EditTool::new(Arc::new(Formatter::new()));
    let err = run(
        &tool,
        json!({"path": "a.txt", "oldString": "one", "newString": "uno"}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.model_message(),
        "Found 2 matches for oldString, but expected exactly one. Add more surrounding context to make oldString unique, or set replaceAll to true to replace every occurrence."
    );
    // assert happened before the count error, without preview
    assert_eq!(host.requests.lock()[0].action, "edit");
    assert!(host.requests.lock()[0].metadata.is_none());
    let ok = run(
        &tool,
        json!({"path": "a.txt", "oldString": "two\n", "newString": "dos\n"}),
        ctx.clone(),
    )
    .await
    .unwrap();
    assert_eq!(text(&ok), "Edited a.txt (1 replacement)");
    // tool-edit.test.ts (2.3.0, #63635): the summary is the structured output; the diffs are metadata.
    assert_eq!(ok.output, Some(json!("Edited a.txt (1 replacement)")));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "\u{FEFF}one\r\ndos\r\none\r\n"
    );
    let files = &ok.metadata.as_ref().unwrap()["files"][0];
    assert_eq!(files["file"], json!("a.txt"));
    assert_eq!(files["additions"], json!(1));
    let all = run(
        &tool,
        json!({"path": "a.txt", "oldString": "one", "newString": "1", "replaceAll": true}),
        ctx.clone(),
    )
    .await
    .unwrap();
    assert_eq!(text(&all), "Edited a.txt (2 replacements)");
    assert_eq!(all.output, Some(json!("Edited a.txt (2 replacements)")));
    let err = run(
        &tool,
        json!({"path": "a.txt", "oldString": "x", "newString": "x"}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.message,
        "No changes to apply: oldString and newString are identical."
    );
    let err = run(
        &tool,
        json!({"path": "missing.txt", "oldString": "x", "newString": "y"}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.message, "File not found: missing.txt");
    let err = run(
        &tool,
        json!({"path": "a.txt", "oldString": "zzz", "newString": "y"}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.message,
        "Could not find oldString in a.txt. It must match exactly, including whitespace and indentation."
    );
    let err = run(
        &tool,
        json!({"path": "a.txt", "oldString": ""}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.message,
        "Invalid arguments for tool \"edit\":\n- newString: Missing key\n\nArguments provided:\n{\n  \"path\": \"a.txt\",\n  \"oldString\": \"\"\n}\n\nUpdate the arguments and call the tool again."
    );
}

// tool-edit.test.ts "uses non-overlapping trailing-whitespace matches and preserves CRLF"
#[tokio::test]
async fn edit_trailing_whitespace_matches_preserve_crlf() {
    let (dir, _host, ctx, tool) = edit_ctx();
    std::fs::write(dir.path().join("overlap.txt"), "a  \na  \na  \n").unwrap();
    std::fs::write(dir.path().join("windows.txt"), "a  \r\nb\t\r\n").unwrap();
    let ok = run(
        &tool,
        json!({"path": "overlap.txt", "oldString": "a\na", "newString": "x", "replaceAll": true}),
        ctx.clone(),
    )
    .await
    .unwrap();
    assert_eq!(ok.output, Some(json!("Edited overlap.txt (1 replacement)")));
    run(
        &tool,
        json!({"path": "windows.txt", "oldString": "a\nb", "newString": "x"}),
        ctx.clone(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("overlap.txt")).unwrap(),
        "x\na  \n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("windows.txt")).unwrap(),
        "x\r\n"
    );
}

// "matches across mixed line endings and keeps each region's endings"
#[tokio::test]
async fn edit_mixed_line_endings_keep_region_endings() {
    let (dir, _host, ctx, tool) = edit_ctx();
    std::fs::write(
        dir.path().join("mostly-lf.txt"),
        "head\r\nAAA OLD BBB\ntail\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("mostly-crlf.txt"),
        "one\r\ntwo\r\nthree\nfour\r\n",
    )
    .unwrap();
    for input in [
        json!({"path": "mostly-lf.txt", "oldString": "AAA OLD BBB", "newString": "AAA NEW\nLINE2"}),
        json!({"path": "mostly-lf.txt", "oldString": "LINE2\ntail", "newString": "LINE2\nTAIL"}),
        json!({"path": "mostly-crlf.txt", "oldString": "o\nthree\nfo", "newString": "O\nTHREE\nFO"}),
        json!({"path": "mostly-crlf.txt", "oldString": "one", "newString": "ONE\nUNO"}),
    ] {
        run(&tool, input, ctx.clone()).await.unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("mostly-lf.txt")).unwrap(),
        "head\r\nAAA NEW\nLINE2\nTAIL\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("mostly-crlf.txt")).unwrap(),
        "ONE\r\nUNO\r\ntwO\r\nTHREE\nFOur\r\n"
    );
}

// "keeps the endings of unchanged and in-place lines inside a multi-line match"
#[tokio::test]
async fn edit_keeps_endings_inside_multiline_match() {
    let (dir, _host, ctx, tool) = edit_ctx();
    let target = dir.path().join("store.cs");
    std::fs::write(
        &target,
        "All(item.Sku);\r\n\r\nFind(sku);\r\n\r\nvoid Add()\n{\n  _items[item.Sku] = item;\n}\r\n",
    )
    .unwrap();
    run(
        &tool,
        json!({
            "path": "store.cs",
            "oldString": "All(item.Sku);\n\nFind(sku);\n\nvoid Add()\n{\n  _items[item.Sku] = item;\n}",
            "newString": "All(item.Code);\n\nFind(code);\n\nvoid Add()\n{\n  _items[item.Code] = item;\n}\n\nbool Remove(string code)\n{\n}",
        }),
        ctx.clone(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "All(item.Code);\r\n\r\nFind(code);\r\n\r\nvoid Add()\n{\n  _items[item.Code] = item;\n}\r\n\r\nbool Remove(string code)\r\n{\r\n}\r\n"
    );
}

// "applies edits that differ only in \r to the exact bytes"
#[tokio::test]
async fn edit_endings_only_applies_exact_bytes() {
    let (dir, _host, ctx, tool) = edit_ctx();
    std::fs::write(dir.path().join("strip.sh"), "a\r\nb\r\n").unwrap();
    std::fs::write(dir.path().join("whole.sh"), "x\r\ny\r\n").unwrap();
    std::fs::write(dir.path().join("add.bat"), "p\nq\n").unwrap();
    let ok = run(
        &tool,
        json!({"path": "strip.sh", "oldString": "\r", "newString": "", "replaceAll": true}),
        ctx.clone(),
    )
    .await
    .unwrap();
    assert_eq!(ok.output, Some(json!("Edited strip.sh (2 replacements)")));
    run(
        &tool,
        json!({"path": "whole.sh", "oldString": "x\r\ny\r\n", "newString": "x\ny\n"}),
        ctx.clone(),
    )
    .await
    .unwrap();
    run(
        &tool,
        json!({"path": "add.bat", "oldString": "p\nq", "newString": "p\r\nq"}),
        ctx.clone(),
    )
    .await
    .unwrap();
    // The exact bytes are gone now, so the same edit finds nothing.
    let err = run(
        &tool,
        json!({"path": "add.bat", "oldString": "p\nq", "newString": "p\r\nq"}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.message,
        "Could not find oldString in add.bat. It must match exactly, including whitespace and indentation."
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("strip.sh")).unwrap(),
        "a\nb\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("whole.sh")).unwrap(),
        "x\ny\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("add.bat")).unwrap(),
        "p\r\nq\n"
    );
}

// "fails instead of reporting success when the edit leaves the file unchanged"
#[tokio::test]
async fn edit_unchanged_result_fails() {
    let (dir, _host, ctx, tool) = edit_ctx();
    let target = dir.path().join("quote.txt");
    std::fs::write(&target, "it\u{2019}s here\n").unwrap();
    let before = std::fs::metadata(&target).unwrap().modified().unwrap();
    // The typography tier matches the curly quote, and the replacement writes the same bytes back.
    let err = run(
        &tool,
        json!({"path": "quote.txt", "oldString": "it's here", "newString": "it\u{2019}s here"}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.message,
        "No changes to apply: the edit leaves quote.txt unchanged. Line endings follow the file; to change them, write \\r explicitly in oldString or newString."
    );
    assert_eq!(err.to_session_error().kind, "tool.execution");
    assert_eq!(
        std::fs::metadata(&target).unwrap().modified().unwrap(),
        before
    );
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "it\u{2019}s here\n"
    );
}

// tool-subagent.test.ts failures table (model resolution)
#[tokio::test]
async fn subagent_model_failures() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let model = |id: &str, variants: &[&str]| crate::host::ModelSummary {
        provider_id: "test".into(),
        id: id.into(),
        name: id.into(),
        family: None,
        released: 0.0,
        variants: variants.iter().map(|v| v.to_string()).collect(),
        cost: json!([]),
        status: "active".into(),
        input: vec![],
    };
    *host.models.lock() = vec![
        ("chat", model("override", &["fast"])),
        ("chat", model("plain", &[])),
        ("image", model("painter", &[])),
        ("video", model("filmmaker", &[])),
        ("decision", model("classifier", &[])),
    ];
    let ctx = context(dir.path(), host.clone());
    let tool = tools::subagent::SubagentTool;
    let failures = [
        (
            "test/missing",
            "Model \"test/missing\" is not available. Use the models tool to see what is available.",
        ),
        (
            "test/override#slow",
            "Variant \"slow\" is not available for \"test/override\". Available: fast.",
        ),
        (
            "test/plain#high",
            "Model \"test/plain\" has no variants. Omit the variant.",
        ),
        (
            "test/painter",
            "Model \"test/painter\" is an image model; subagents need a chat model. Use the models tool to find one.",
        ),
        (
            "test/filmmaker",
            "Model \"test/filmmaker\" is a video model; subagents need a chat model. Use the models tool to find one.",
        ),
        (
            "test/classifier",
            "Model \"test/classifier\" is a decision model; subagents need a chat model. Use the models tool to find one.",
        ),
    ];
    for (input, message) in failures {
        assert_eq!(
            tool.resolve_model(&ctx, input).await.unwrap_err().message,
            message
        );
    }
    assert_eq!(
        tool.resolve_model(&ctx, "test/override#fast")
            .await
            .unwrap()
            .variant
            .as_deref(),
        Some("fast")
    );
    let background = tools::subagent::background_text("ses_child");
    assert!(background.ends_with(
        "\nTo send it follow-ups or change its instructions while it runs, call subagent again with this sessionID."
    ));
}

// tool-skill.test.ts (2.3.0, #63623): the skill tool returns `{directory, content}`; the name is metadata.
#[tokio::test]
async fn skill_tool_returns_directory_and_content() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let ctx = context(dir.path(), host.clone());
    let skill = crate::host::SkillInfo {
        id: "effect".into(),
        name: "Effect".into(),
        description: None,
        path: "skill://effect/SKILL.md".into(),
        content: "Body".into(),
        files: vec![("references/a.md".into(), "A".into())],
    };
    host.skills.lock().push(skill.clone());
    let ok = run(&tools::skill::SkillTool, json!({"id": "effect"}), ctx)
        .await
        .unwrap();
    let content = tools::skill::to_model_output(&skill, &["skill://effect/references/a.md".into()]);
    assert_eq!(
        ok.output,
        Some(json!({"directory": "skill://effect", "content": content}))
    );
    assert_eq!(text(&ok), content);
    assert_eq!(
        ok.metadata,
        Some(crate::tool::meta(vec![
            ("name", json!("Effect")),
            ("directory", json!("skill://effect"))
        ]))
    );
}

#[tokio::test]
async fn permission_outcomes() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let ctx = context(dir.path(), host.clone());
    let tool = tools::write::WriteTool::new(Arc::new(Formatter::new()));
    *host.deny.lock() = Some(PermissionError::Corrected {
        feedback: "use a different name".into(),
    });
    let err = run(
        &tool,
        json!({"path": "x.txt", "content": "hi"}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.message, "Unable to write x.txt");
    assert_eq!(err.to_session_error().kind, "permission.rejected");
    assert_eq!(err.model_message(), "use a different name");
    *host.deny.lock() = Some(PermissionError::Declined);
    let err = run(
        &tool,
        json!({"path": "x.txt", "content": "hi"}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.kind, ToolErrorKind::Declined);
    *host.deny.lock() = None;
    let ok = run(
        &tool,
        json!({"path": "sub/x.txt", "content": "hi"}),
        ctx.clone(),
    )
    .await
    .unwrap();
    assert_eq!(text(&ok), "Created file successfully: sub/x.txt");
    // tool-write.test.ts (2.3.0, #63616): the confirmation is the structured output.
    assert_eq!(
        ok.output,
        Some(json!("Created file successfully: sub/x.txt"))
    );
    let ok = run(
        &tool,
        json!({"path": "sub/x.txt", "content": "ho"}),
        ctx.clone(),
    )
    .await
    .unwrap();
    assert_eq!(text(&ok), "Wrote file successfully: sub/x.txt");
    assert_eq!(ok.output, Some(json!("Wrote file successfully: sub/x.txt")));
    assert!(ok.metadata.is_none());
    let request = host.requests.lock().last().cloned().unwrap();
    assert_eq!(
        request.metadata.unwrap()["files"][0]["status"],
        json!("modified")
    );
}

#[tokio::test]
async fn external_directory_request() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("f.txt"), "data\n").unwrap();
    let host = Arc::new(MockHost::default());
    let ctx = context(&project, host.clone());
    let path = outside.join("f.txt").to_string_lossy().into_owned();
    let ok = run(&tools::read::ReadTool, json!({"path": path}), ctx)
        .await
        .unwrap();
    assert_eq!(text(&ok), format!("Read file {path}, lines 1-1\n1: data"));
    let requests = host.requests.lock();
    assert_eq!(requests[0].action, "external_directory");
    // Permission resources always use `/`.
    assert_eq!(
        requests[0].resources,
        vec![format!(
            "{}/*",
            outside.to_string_lossy().replace('\\', "/")
        )]
    );
    assert_eq!(requests[1].action, "read");
    assert_eq!(requests[1].resources, vec![path.replace('\\', "/")]);
    assert_eq!(ok.metadata.as_ref().unwrap()["truncated"], json!(false));
    // tool-read.test.ts (2.3.1, #64361): whole-file text is the `text` shape.
    assert_eq!(
        ok.output,
        Some(json!({"type": "text", "content": "data\n", "offset": 1, "lineCount": 1}))
    );
}

// tool-read.test.ts "rejects a zero limit before reading" (2.3.1, #63808).
#[tokio::test]
async fn read_rejects_a_zero_limit_before_reading() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("README.md"), "hello").unwrap();
    let host = Arc::new(MockHost::default());
    let ctx = context(dir.path(), host.clone());
    let error = run(
        &tools::read::ReadTool,
        json!({"path": "README.md", "limit": 0}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.model_message(), "Limit must be a positive integer");
    assert!(host.requests.lock().is_empty());
    // A bounded page reports itself truncated in the metadata.
    std::fs::write(dir.path().join("lines.txt"), "one\ntwo\nthree\n").unwrap();
    let ok = run(
        &tools::read::ReadTool,
        json!({"path": "lines.txt", "limit": 1}),
        ctx,
    )
    .await
    .unwrap();
    assert_eq!(
        ok.output,
        Some(json!({"type": "text", "content": "one", "offset": 1, "lineCount": 1, "next": 2}))
    );
    assert_eq!(ok.metadata.unwrap()["truncated"], json!(true));
}
