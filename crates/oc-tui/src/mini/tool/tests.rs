//! Tests for per-tool display rules.

use super::*;
use serde_json::json;

/// Read envelopes of both releases render: 2.3.0's `text-page`, utf8 `file` and `list-page`, 2.3.1's `text` and
/// `directory`.
#[test]
fn read_display_text_reads_old_and_new_shapes() {
    for (envelope, shown) in [
        (
            r#"{"type":"text-page","content":"a\nb","mime":"text/plain","offset":1,"truncated":false}"#,
            "a\nb",
        ),
        (
            r#"{"type":"file","uri":"file:///x","content":"whole","encoding":"utf8","mime":"text/plain"}"#,
            "whole",
        ),
        (
            r#"{"type":"list-page","entries":[{"path":"src/","type":"directory"},{"path":"a.ts","type":"file"}],"truncated":false}"#,
            "src/\na.ts",
        ),
        (
            r#"{"type":"text","content":"a\nb","offset":1,"lineCount":2}"#,
            "a\nb",
        ),
        (
            r#"{"type":"directory","entries":["src/","a.ts"],"next":3}"#,
            "src/\na.ts",
        ),
    ] {
        assert_eq!(
            read_display_text(envelope).as_deref(),
            Some(shown),
            "{envelope}"
        );
    }
    assert_eq!(
        read_display_text(
            r#"{"type":"media","uri":"file:///p.png","mime":"image/png","name":"p.png"}"#
        ),
        None
    );
    assert_eq!(read_display_text("Read file a, lines 1-1\n1: x"), None);
}

/// `canonicalToolPart(name, state, id)` from the upstream fixture.
pub fn part(name: &str, state: Value, id: Option<&str>) -> ToolPart {
    let status = state
        .get("status")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let time = match status.as_str() {
        "streaming" => json!({"created": 1}),
        "completed" | "error" => json!({"created": 1, "ran": 1, "completed": 2}),
        _ => json!({"created": 1, "ran": 1}),
    };
    ToolPart::from_value(
        &json!({"type": "tool", "id": id.map(|s| s.to_string()).unwrap_or(format!("{name}-1")), "name": name, "state": state, "time": time}),
    )
}

#[test]
fn uses_v2_shell_output_without_model_status() {
    assert_eq!(
        tool_output_text(
            "shell",
            &[
                json!({"type": "text", "text": "mini-output\n"}),
                json!({"type": "text", "text": "Command exited with code 0."})
            ]
        ),
        "mini-output\n"
    );
    assert_eq!(
        tool_output_text(
            "shell",
            &[
                json!({"type": "text", "text": ""}),
                json!({"type": "text", "text": "Command exited with code 0."})
            ]
        ),
        ""
    );
}

#[test]
fn normalizes_persisted_aliases() {
    let t = normalize_tool(&ToolPart::from_value(&json!({
        "type": "tool", "id": "call-patch", "name": "apply_patch",
        "state": {"status": "completed", "input": {"patchText": "*** Begin Patch\n*** End Patch"},
            "metadata": {"files": [{"type": "update", "filePath": "/tmp/project/src/a.ts", "relativePath": "src/a.ts", "patch": "@@ -1 +1 @@\n-old\n+new"}]},
            "content": [{"type": "text", "text": "patched"}]},
        "time": {"created": 1, "ran": 1, "completed": 2}
    })));
    assert_eq!(t.name, "patch");
    let f = &t.metadata["files"][0];
    assert_eq!(f["status"], "modified");
    assert_eq!(f["file"], "src/a.ts");
    assert_eq!(f["patch"], "@@ -1 +1 @@\n-old\n+new");
    assert_eq!(t.content, vec![json!({"type": "text", "text": "patched"})]);
    let t = normalize_tool(&ToolPart::from_value(&json!({
        "type": "tool", "id": "call-subagent", "name": "task",
        "state": {"status": "running", "input": {"subagent_type": "explore", "description": "Inspect"}, "metadata": {}},
        "time": {"created": 1, "ran": 1}
    })));
    assert_eq!(t.name, "subagent");
    assert_eq!(t.input["agent"], "explore");
}

#[test]
fn skill_name_from_metadata() {
    let skill = |metadata: Value| {
        part(
            "skill",
            json!({"status": "completed", "input": {"id": "tigerstyle"}, "metadata": metadata, "content": [{"type": "text", "text": ""}]}),
            Some("call-skill"),
        )
    };
    assert_eq!(
        tool_inline_info(&skill(json!({"name": "effect"})), None).title,
        "Skill \"effect\""
    );
    assert_eq!(
        tool_inline_info(&skill(json!({})), None).title,
        "Skill \"tigerstyle\""
    );
    let ctx = ToolFrame {
        directory: Some("/work/project".into()),
        name: "skill".into(),
        input: json!({"id": "tigerstyle"}).as_object().unwrap().clone(),
        meta: json!({"name": "effect"}).as_object().unwrap().clone(),
        status: "completed".into(),
        ..Default::default()
    };
    assert_eq!(tool_scroll(ToolPhase::Start, &ctx), "→ Skill \"effect\"");
}

#[test]
fn compact_search_metadata() {
    let glob = part(
        "glob",
        json!({"status": "completed", "input": {"pattern": "*.ts"}, "metadata": {"count": 3}, "content": [{"type": "text", "text": ""}]}),
        None,
    );
    assert_eq!(
        tool_inline_info(&glob, None).description.as_deref(),
        Some("3 matches")
    );
    let grep = part(
        "grep",
        json!({"status": "completed", "input": {"pattern": "needle"}, "metadata": {"matches": 1}, "content": [{"type": "text", "text": ""}]}),
        None,
    );
    assert_eq!(
        tool_inline_info(&grep, None).description.as_deref(),
        Some("1 match")
    );
}

#[test]
fn segment_safe_paths() {
    assert_eq!(
        tool_path(Some("..cache/result.txt"), false, Some("/work/project")),
        "..cache/result.txt"
    );
    assert_eq!(
        tool_path(Some("../shared/result.txt"), false, Some("/work/project")),
        "/work/shared/result.txt"
    );
}
