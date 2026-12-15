use super::*;
use serde_json::json;

fn global() -> GlobalPaths {
    GlobalPaths {
        home: "/home/dev".into(),
        config: "/home/dev/.config/opencode".into(),
    }
}

#[test]
fn context_usage_classify_estimate_tokens_rounding_and_dense() {
    assert_eq!(estimate_tokens(0, 4.0), 0);
    assert_eq!(estimate_tokens(-5, 4.0), 0);
    assert_eq!(estimate_tokens(100, 4.0), 25);
    assert_eq!(estimate_tokens(100, 3.5), 29);
    assert_eq!(estimate_tokens(10, 4.0), 3, "Math.round(2.5) rounds up");
    assert_eq!(estimate_tokens(6, 4.0), 2, "Math.round(1.5) rounds up");
    assert_eq!(estimate_tokens(1, 4.0), 0);
}

#[test]
fn context_usage_classify_prompt_chars_per_token_sources() {
    for (source, expected) in [
        ("core/codemode", 3.5),
        ("tool/read", 3.5),
        ("tool/", 3.5),
        ("api/foo", 3.5),
        ("core/system", 4.0),
        ("core/instructions", 4.0),
        ("", 4.0),
    ] {
        assert_eq!(prompt_chars_per_token(source), expected, "{source}");
    }
}

#[test]
fn context_usage_classify_global_agents_paths() {
    let paths = global();
    for (path, expected) in [
        ("/home/dev/.config/opencode/AGENTS.md", true),
        ("/home/dev/.config/opencode/sub/AGENTS.md", true),
        ("/home/dev/.agents/AGENTS.md", true),
        // The config dir itself falls under the home dotfile rule (`home/.` prefix).
        ("/home/dev/.config/opencode", true),
        ("/home/dev/other/AGENTS.md", false),
        ("/project/AGENTS.md", false),
        ("/home/dev2/.config/opencode/AGENTS.md", false),
    ] {
        assert_eq!(is_global_agents_path(path, &paths), expected, "{path}");
    }
    let win = GlobalPaths {
        home: r"C:\Users\dev".into(),
        config: r"C:\Users\dev\.config\opencode\".into(),
    };
    assert!(is_global_agents_path(
        r"C:\Users\dev\.config\opencode\AGENTS.md",
        &win
    ));
    assert!(is_global_agents_path(
        "/HOME/DEV/.CONFIG/OPENCODE/agents.md",
        &paths
    ));
    let empty = GlobalPaths::default();
    assert!(!is_global_agents_path("/home/dev/.agents/x.md", &empty));
}

#[test]
fn context_usage_classify_source_bucket_map() {
    for (key, expected) in [
        ("core/codemode", BucketID::CmCatalog),
        ("core/codemode-agents", BucketID::CmCatalog),
        ("core/mcp-guidance", BucketID::Mcp),
        ("core/skill-guidance", BucketID::Skills),
        ("core/instructions", BucketID::AgentsLocal),
        ("core/cwd-instructions", BucketID::AgentsLocal),
        ("core/system", BucketID::Baseline),
        ("anything", BucketID::Baseline),
    ] {
        assert_eq!(bucket_for_source(key), expected, "{key}");
    }
}

#[test]
fn context_usage_classify_tool_call_table() {
    type ClassifyCase<'a> = (
        &'a str,
        Option<Value>,
        Option<Value>,
        BucketID,
        &'a str,
        bool,
    );
    let cases: Vec<ClassifyCase<'_>> = vec![
        (
            "execute",
            Some(json!({"code": "return await tools.custom.ping()"})),
            Some(json!({"toolCalls": [{"tool": "read", "input": {"path": "a.ts"}}]})),
            BucketID::Files,
            "a.ts",
            false,
        ),
        (
            "execute",
            None,
            Some(json!({"toolCalls": [{"tool": "bash", "input": {"command": "ls  -la\n\nnow"}}]})),
            BucketID::Shell,
            "ls -la now",
            false,
        ),
        (
            "execute",
            Some(json!({"code": "return await tools.custom.ping()"})),
            Some(json!({"toolCalls": [{"tool": "custom.ping", "input": {}}]})),
            BucketID::Codemode,
            "execute (custom.ping)",
            true,
        ),
        (
            "execute",
            None,
            Some(
                json!({"toolCalls": [{"tool": "read", "input": {"path": "a"}}, {"tool": "bash", "input": {"command": "ls"}}]}),
            ),
            BucketID::Codemode,
            "execute (read)",
            true,
        ),
        ("execute", None, None, BucketID::Codemode, "execute", true),
        (
            "execute",
            None,
            Some(json!({"toolCalls": []})),
            BucketID::Codemode,
            "execute",
            true,
        ),
        (
            "skill",
            Some(json!({"id": "audit"})),
            None,
            BucketID::Skills,
            "audit",
            false,
        ),
        ("skill", None, None, BucketID::Skills, "skill", false),
        (
            "subagent",
            Some(json!({"description": "  investigate\n\nthe bug  "})),
            None,
            BucketID::Agents,
            "investigate the bug",
            false,
        ),
        (
            "task",
            Some(json!({})),
            None,
            BucketID::Agents,
            "task",
            false,
        ),
        (
            "read",
            Some(json!({"path": "a.ts", "filePath": "b.ts"})),
            None,
            BucketID::Files,
            "a.ts",
            false,
        ),
        (
            "edit",
            Some(json!({"filePath": "b.ts"})),
            None,
            BucketID::Files,
            "b.ts",
            false,
        ),
        (
            "grep",
            Some(json!({"pattern": "needle"})),
            None,
            BucketID::Files,
            "needle",
            false,
        ),
        ("list", None, None, BucketID::Files, "list", false),
        (
            "bash",
            Some(json!({"command": "echo  hi"})),
            None,
            BucketID::Shell,
            "echo hi",
            false,
        ),
        (
            "shell",
            Some(json!({})),
            None,
            BucketID::Shell,
            "shell",
            false,
        ),
        (
            "custom_tool",
            Some(json!({"x": 1})),
            None,
            BucketID::Codemode,
            "custom_tool",
            true,
        ),
    ];
    for (name, input, metadata, cat, label, is_cm) in cases {
        let got = classify_tool_call(name, input.as_ref(), metadata.as_ref());
        assert_eq!(
            got,
            ToolCallClass {
                cat,
                label: label.to_string(),
                is_cm
            },
            "{name} {input:?} {metadata:?}"
        );
    }
    let long = "word ".repeat(30);
    let got = classify_tool_call("subagent", Some(&json!({"description": long})), None);
    assert_eq!(got.label.chars().count(), 48);
}

#[test]
fn context_usage_classify_synthetic_instruction_files_split_blocks() {
    let paths = global();
    let text = "Instructions from: /home/dev/.config/opencode/AGENTS.md\nGlobal rules: be concise.\
                \n\nInstructions from: /project/AGENTS.md\nLocal rules: keep PRs small.";
    let msg = json!({
        "text": text,
        "metadata": {"instruction": {"paths": [
            "/home/dev/.config/opencode/AGENTS.md",
            "/project/AGENTS.md",
        ]}},
    });
    let slices = classify_synthetic(&msg, &paths);
    assert_eq!(slices.len(), 2);
    assert_eq!(slices[0].cat, BucketID::AgentsGlobal);
    assert_eq!(slices[0].label, "/home/dev/.config/opencode/AGENTS.md");
    assert_eq!(slices[1].cat, BucketID::AgentsLocal);
    assert_eq!(slices[1].label, "/project/AGENTS.md");
    assert_eq!(slices[0].chars + slices[1].chars, text.len() as i64);
    assert!(slices.iter().all(|s| s.est >= 1));

    let one = json!({
        "text": "whole text",
        "metadata": {"instruction": {"paths": ["/project/AGENTS.md"]}},
    });
    let slices = classify_synthetic(&one, &paths);
    assert_eq!(slices.len(), 1);
    assert_eq!(slices[0].chars, 10);

    let shared = json!({
        "text": "0123456789",
        "metadata": {"instruction": {"paths": ["/a.md", "/b.md"]}},
    });
    let slices = classify_synthetic(&shared, &paths);
    assert_eq!(slices.iter().map(|s| s.chars).collect::<Vec<_>>(), [5, 5]);
}

#[test]
fn context_usage_classify_synthetic_sources() {
    let paths = global();
    let cases: Vec<(Value, BucketID, &str, i64)> = vec![
        (
            json!({"text": "x".repeat(40), "metadata": {"source": "subagent"}}),
            BucketID::Agents,
            "subagent",
            10,
        ),
        (
            json!({"text": "x".repeat(35), "metadata": {"source": "codemode"}}),
            BucketID::Codemode,
            "codemode",
            10,
        ),
        (
            json!({"text": "x".repeat(35), "metadata": {"source": "shell"}}),
            BucketID::Shell,
            "shell",
            10,
        ),
        (
            json!({"text": "x".repeat(40), "metadata": {"source": "poke"}}),
            BucketID::Notices,
            "poke notice",
            10,
        ),
        (
            json!({"text": "x".repeat(40)}),
            BucketID::Notices,
            "notice",
            10,
        ),
        (
            json!({"text": "x".repeat(40), "description": "Custom label", "metadata": {"source": "poke"}}),
            BucketID::Notices,
            "Custom label",
            10,
        ),
    ];
    for (msg, cat, label, est) in cases {
        let slices = classify_synthetic(&msg, &paths);
        assert_eq!(slices.len(), 1);
        assert_eq!(slices[0].cat, cat, "{msg:?}");
        assert_eq!(slices[0].label, label, "{msg:?}");
        assert_eq!(slices[0].est, est, "{msg:?}");
    }
}

#[test]
fn context_usage_classify_route_system_update() {
    let msg = json!({
        "text": "<system-update>x</system-update>",
        "metadata": {"instructionSources": ["core/mcp-guidance"]},
    });
    let spans = route_system_update(&msg);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].cat, BucketID::Mcp);
    assert_eq!(spans[0].source, "core/mcp-guidance");

    let msg = json!({
        "text": "<system-update>Catalog refreshed.</system-update>",
        "metadata": {"instructionSources": ["core/codemode", "core/skill-guidance"]},
    });
    let spans = route_system_update(&msg);
    assert_eq!(spans[0].cat, BucketID::CmCatalog, "the first source wins");

    let msg = json!({"text": "hello"});
    let spans = route_system_update(&msg);
    assert_eq!(spans[0].cat, BucketID::Notices);
    assert_eq!(spans[0].source, "");
    assert_eq!(spans[0].est, estimate_tokens(5, 4.0).max(1));

    let msg = json!({"text": "", "metadata": {"instructionSources": ["core/mcp-guidance"]}});
    assert!(route_system_update(&msg).is_empty());

    let msg = json!({
        "text": "hello world",
        "metadata": {"instructionSources": ["", "core/skill-guidance"]},
    });
    let spans = route_system_update(&msg);
    assert_eq!(spans[0].cat, BucketID::Skills);
    assert_eq!(spans[0].source, "core/skill-guidance");
}
