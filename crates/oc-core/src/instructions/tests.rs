//! Unit tests for `instructions`.

use super::*;
use crate::agent::{Agent, Instructions as AgentInstructions};

fn test_agent(id: &str, name: &str, instructions: Option<AgentInstructions>) -> Agent {
    let mut a = Agent::default_for(id);
    a.name = name.into();
    a.instructions = instructions;
    a
}

#[test]
fn agent_instructions_match_upstream_lifecycle() {
    let build = test_agent(
        "build",
        "Build",
        Some(AgentInstructions::Text("Be precise.".into())),
    );
    let plan = test_agent(
        "plan",
        "Plan",
        Some(AgentInstructions::Selection {
            selected: "PLAN ON".into(),
            unselected: "PLAN OFF".into(),
        }),
    );
    let source = agent_source(&build);
    let Read::Value(build_value) = &source.read else {
        panic!("expected selected agent")
    };
    assert_eq!(
        (source.initial)(build_value).unwrap(),
        "You are the Build agent. Follow these instructions while you are the Build agent:\n\nBe precise."
    );

    let plan_source = agent_source(&plan);
    let Read::Value(plan_value) = &plan_source.read else {
        panic!("expected selected agent")
    };
    assert_eq!(
        (source.changed)(build_value, plan_value).unwrap(),
        "You are no longer the Build agent. Stop following the instructions you were given as the Build agent. Keep following anything the user asked for.\n\nPLAN ON"
    );
    assert_eq!((plan_source.removed)(plan_value).unwrap(), "PLAN OFF");

    let changed_build = test_agent(
        "build",
        "Build",
        Some(AgentInstructions::Text("Be exact.".into())),
    );
    let changed_source = agent_source(&changed_build);
    let Read::Value(changed_value) = &changed_source.read else {
        panic!("expected changed agent")
    };
    assert_eq!(
        (changed_source.changed)(build_value, changed_value).unwrap(),
        "Your instructions as the Build agent changed. These replace the previous ones:\n\nBe exact."
    );
    assert_eq!((changed_source.changed)(changed_value, changed_value), None);
    assert!(matches!(
        agent_source(&test_agent("plain", "Plain", None)).read,
        Read::Removed
    ));
}
#[test]
fn canonical_sorted() {
    let v = serde_json::json!({"b": 1, "a": [true, null, "x"], "B": 2.5});
    assert_eq!(canonical(&v), r#"{"B":2.5,"a":[true,null,"x"],"b":1}"#);
}
/// 2.2.7 `renderUpdate`: an AGENTS.md update that renders nothing (same files and contents) is no update.
#[test]
fn an_instruction_update_that_renders_nothing_is_none() {
    let files = vec![File {
        path: "/p/AGENTS.md".into(),
        content: "Be nice.".into(),
    }];
    let source = discovery_source(Some(files.clone()));
    let value = serde_json::to_value(&files).unwrap();
    assert_eq!((source.changed)(&value, &value), None);
    let changed = serde_json::to_value(vec![File {
        path: "/p/AGENTS.md".into(),
        content: "Be kind.".into(),
    }])
    .unwrap();
    assert!((source.changed)(&value, &changed).is_some());
}

// skill/instructions.test.ts "renders only the changed skill when a description changes"
#[test]
fn renders_only_the_changed_skill_when_a_description_changes() {
    let skill = |description: &str| SkillSummary {
        id: "effect".into(),
        name: "Effect".into(),
        description: description.into(),
    };
    let value = |d: &str| serde_json::to_value(vec![skill(d)]).unwrap();
    let source = skill_source(vec![skill("Build applications with Effect")]);
    assert_eq!(
        (source.changed)(&value("Build applications with Effect"), &value("Build applications with Effect v4")).unwrap(),
        [
            "The following skills have changed. Each entry replaces the previously listed skill with the same ID:",
            "  <skill>",
            "    <id>effect</id>",
            "    <name>Effect</name>",
            "    <description>Build applications with Effect v4</description>",
            "  </skill>",
        ]
        .join("\n")
    );
}
// 2.4.1 machine/instructions.ts with the `machines` flag off (opencode-rs has no machines): nothing is added to a new
// session's prompt, and machines an upstream server listed are rendered as stored and then removed once.
#[test]
fn machine_instructions_add_nothing_and_remove_what_upstream_listed() {
    use serde_json::json;
    let sources = vec![machine_source()];
    assert!(matches!(sources[0].read, Read::Removed));
    let fresh = diff(&sources, None).unwrap();
    assert!(fresh.delta.is_empty() && fresh.blobs.is_empty());
    let unrelated: Map<String, Value> = [("core/date".to_string(), json!("h"))]
        .into_iter()
        .collect();
    assert!(diff(&sources, Some(&unrelated)).unwrap().delta.is_empty());

    let names = json!(["gpu", "laptop"]);
    assert_eq!(
        render_initial(
            &sources,
            &[("core/machines".to_string(), names.clone())]
                .into_iter()
                .collect()
        ),
        "Other machines are available: gpu, laptop.\nName one in a path, as in gpu:/work/file, for the read, write, edit and patch tools, and as the shell tool's workdir to run a command there. A machine path is absolute or starts with ~/ for that machine's home. grep and glob cannot search another machine; run a search command there with the shell tool instead. A machine may be offline; the tool says so when it is."
    );
    let previous: Map<String, Value> = [("core/machines".to_string(), json!("hash"))]
        .into_iter()
        .collect();
    assert_eq!(
        diff(&sources, Some(&previous))
            .unwrap()
            .delta
            .get("core/machines"),
        Some(&json!(REMOVED))
    );
    let stored: Map<String, Value> = [("core/machines".to_string(), names.clone())]
        .into_iter()
        .collect();
    assert_eq!(
        render_update(&sources, &stored, &[("core/machines".to_string(), None)]),
        "Other machines are no longer available. Do not use any previously listed machine."
    );
    let source = &sources[0];
    assert_eq!(
        (source.changed)(&names, &json!(["gpu", "worker"])).unwrap(),
        "New machines are available in addition to those previously listed:\nworker\nThe following machines are no longer available and must not be used: laptop."
    );
    assert!((source.changed)(&names, &json!(["laptop", "gpu"])).unwrap().starts_with(
        "The available machines have changed. This list supersedes the previous available machines list.\nOther machines are available: laptop, gpu."
    ));
    assert_eq!((source.removed)(&json!({ "not": "names" })), None);
}

// mcp-instructions.test.ts "lists Code Mode servers as direct tools when the agent cannot use execute".
#[test]
fn mcp_servers_are_direct_when_execute_is_denied() {
    let tool = |server: &str, name: &str| oc_mcp::types::Tool {
        server: server.into(),
        name: name.into(),
        description: None,
        input_schema: None,
        output_schema: None,
        codemode: None,
        raw: Map::new(),
    };
    let tools = vec![tool("alpha", "lookup")];
    let instructions = vec![("alpha".to_string(), "Alpha instructions".to_string())];
    let deny = |action: &str| oc_schema::PermissionRule {
        action: action.into(),
        resource: "*".into(),
        effect: oc_schema::Effect::Deny,
    };
    let allowed = mcp_summaries(instructions.clone(), &tools, &[]);
    assert!(allowed[0].codemode);
    let direct = mcp_summaries(instructions.clone(), &tools, &[deny("execute")]);
    assert_eq!(direct.len(), 1);
    assert!(!direct[0].codemode);
    let source = mcp_source(direct);
    let Read::Value(value) = &source.read else {
        panic!("expected instructions")
    };
    assert_eq!(
        (source.initial)(value).unwrap(),
        [
            "<mcp_instructions>",
            "  <server name=\"alpha\">",
            "    Alpha instructions",
            "  </server>",
            "</mcp_instructions>"
        ]
        .join("\n")
    );
    let hidden = tools[0].prefixed_name();
    assert!(mcp_summaries(instructions, &tools, &[deny("execute"), deny(&hidden)]).is_empty());
}
#[test]
fn cwd_environment_matches_upstream_local_and_machine_shapes() {
    let value = |source: Source| match source.read {
        Read::Value(Value::String(text)) => text,
        _ => panic!("expected environment value"),
    };
    let local = CwdDescription {
        path: "/elsewhere".into(),
        machine: None,
    };
    let local = value(environment_source_with_cwd(
        "/repo/app",
        "/repo",
        true,
        "/tmp/oc",
        Some(&local),
    ));
    assert_eq!(
        local,
        [
            "<env>",
            "  Working directory: /elsewhere",
            &format!("  Platform: {}", js_platform()),
            "  Prefer /tmp/oc over generic system temporary directories such as /tmp; it is pre-created and approved for external access.",
            "</env>",
        ]
        .join("\n")
    );
    assert!(!local.contains("Workspace root folder"));

    let remote = CwdDescription {
        path: "gpu:/work/app".into(),
        machine: Some("gpu".into()),
    };
    let remote = value(environment_source_with_cwd(
        "/repo/app",
        "/repo",
        true,
        "/tmp/oc",
        Some(&remote),
    ));
    assert_eq!(
        remote,
        [
            "<env>",
            "  Working directory: gpu:/work/app",
            "  Machine: gpu",
            "  Commands and relative paths run on gpu, not on this server.",
            "</env>",
        ]
        .join("\n")
    );
}

#[test]
fn cwd_instructions_load_agents_prefer_it_and_skip_discovery_covered_ancestor() {
    let root = std::env::temp_dir().join(format!(
        "opencode-rs-cwd-instructions-{}",
        uuid::Uuid::new_v4()
    ));
    let project = root.join("repo");
    let location = project.join("packages/app");
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(&location).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("AGENTS.md"), "Agents rules").unwrap();
    std::fs::write(elsewhere.join("CLAUDE.md"), "Claude rules").unwrap();
    let cwd = CwdDescription {
        path: elsewhere.display().to_string(),
        machine: None,
    };
    let source = cwd_instructions_source(Some(&cwd), &location, &project, true, true, false);
    let Read::Value(value) = &source.read else {
        panic!("expected cwd instructions")
    };
    assert_eq!(
        (source.initial)(value).unwrap(),
        format!(
            "Instructions from: {}\nAgents rules",
            elsewhere.join("AGENTS.md").display()
        )
    );

    std::fs::remove_file(elsewhere.join("AGENTS.md")).unwrap();
    let fallback = cwd_instructions_source(Some(&cwd), &location, &project, true, true, false);
    let Read::Value(value) = &fallback.read else {
        panic!("expected CLAUDE fallback")
    };
    assert_eq!(
        (fallback.initial)(value).unwrap(),
        format!(
            "Instructions from: {}\nClaude rules",
            elsewhere.join("CLAUDE.md").display()
        )
    );

    let ancestor = CwdDescription {
        path: project.display().to_string(),
        machine: None,
    };
    assert!(matches!(
        cwd_instructions_source(Some(&ancestor), &location, &project, true, true, false).read,
        Read::Removed
    ));
    assert!(matches!(
        cwd_instructions_source(None, &location, &project, true, true, false).read,
        Read::Removed
    ));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn date_format() {
    use chrono::TimeZone;
    let d = chrono::Local
        .with_ymd_and_hms(2026, 10, 5, 12, 0, 0)
        .unwrap();
    assert_eq!(js_date_string(d), "Mon Oct 05 2026");
}
