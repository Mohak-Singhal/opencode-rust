use super::*;
use crate::api::types::PermissionRequest;
use crate::mini::types::ToolPart;
use serde_json::json;

fn req(
    action: &str,
    resources: &[&str],
    metadata: Value,
    tool: Option<ToolPart>,
) -> MiniPermission {
    MiniPermission {
        request: PermissionRequest {
            id: "perm-1".into(),
            session_id: "session-1".into(),
            action: action.into(),
            resources: resources.iter().map(|s| s.to_string()).collect(),
            metadata: Some(metadata),
            save: Some(vec![]),
            ..Default::default()
        },
        tool,
    }
}

fn body() -> PermissionBodyState {
    create_permission_body_state("perm-1", "session-1")
}

fn running(name: &str, input: Value, metadata: Value, id: &str) -> ToolPart {
    ToolPart::from_value(
        &json!({"type": "tool", "id": id, "name": name, "state": {"status": "running", "input": input, "metadata": metadata}, "time": {"created": 1, "ran": 1}}),
    )
}

#[test]
fn allow_once_replies() {
    let out = permission_run(&body(), "perm-1", PermOption::Once);
    assert_eq!(
        out.reply,
        Some(PermissionReply {
            session_id: "session-1".into(),
            request_id: "perm-1".into(),
            decision: "once",
            message: None
        })
    );
}

#[test]
fn allow_always_confirms() {
    let next = permission_run(&body(), "perm-1", PermOption::Always);
    assert_eq!(
        (next.state.stage, next.state.selected),
        (Stage::Always, PermOption::Confirm)
    );
    assert!(next.reply.is_none());
    assert_eq!(
        permission_run(&next.state, "perm-1", PermOption::Confirm)
            .reply
            .map(|r| r.decision),
        Some("always")
    );
    let back = permission_run(&next.state, "perm-1", PermOption::Cancel).state;
    assert_eq!(
        (back.stage, back.selected),
        (Stage::Permission, PermOption::Always)
    );
}

#[test]
fn reject_flow() {
    let next = permission_run(&body(), "perm-1", PermOption::Reject);
    assert_eq!(next.state.stage, Stage::Reject);
    let out = permission_reject(
        &PermissionBodyState {
            message: "  use rg  ".into(),
            ..next.state.clone()
        },
        "perm-1",
    );
    assert_eq!(
        out,
        Some(PermissionReply {
            session_id: "session-1".into(),
            request_id: "perm-1".into(),
            decision: "reject",
            message: Some("use rg".into())
        })
    );
    let c = permission_cancel(&next.state);
    assert_eq!(
        (c.stage, c.selected),
        (Stage::Permission, PermOption::Reject)
    );
    let e = permission_escape(&body());
    assert_eq!((e.stage, e.selected), (Stage::Reject, PermOption::Reject));
    let e = permission_escape(&PermissionBodyState {
        stage: Stage::Always,
        selected: PermOption::Confirm,
        ..next.state
    });
    assert_eq!(
        (e.stage, e.selected),
        (Stage::Permission, PermOption::Always)
    );
}

#[test]
fn display_info() {
    let shell = req(
        "shell",
        &[],
        json!({}),
        Some(running(
            "shell",
            json!({"command": "git status --short"}),
            json!({}),
            "call-shell",
        )),
    );
    let info = permission_info(&shell, None, false);
    assert_eq!(
        (info.title.as_str(), info.lines.clone()),
        ("Shell command", vec!["$ git status --short".to_string()])
    );
    let ext = permission_info(
        &req(
            "external_directory",
            &["/tmp/work/**/*.ts", "/tmp/work/**/*.tsx"],
            json!({}),
            None,
        ),
        None,
        false,
    );
    assert_eq!(ext.title, "Access external directory /tmp/work");
    assert_eq!(
        ext.lines,
        vec!["- /tmp/work/**/*.ts", "- /tmp/work/**/*.tsx"]
    );
    assert_eq!(
        permission_info(&req("doom_loop", &[], json!({}), None), None, false).title,
        "Continue after repeated failures"
    );
    let custom = permission_info(&req("custom_tool", &[], json!({}), None), None, false);
    assert_eq!(
        (custom.title.as_str(), custom.lines.clone()),
        (
            "Call tool custom_tool",
            vec!["Tool: custom_tool".to_string()]
        )
    );
}

#[test]
fn request_metadata_wins() {
    let r = req(
        "websearch",
        &[],
        json!({"provider": "parallel"}),
        Some(running(
            "websearch",
            json!({"query": "current releases"}),
            json!({"provider": "exa", "retained": true}),
            "call-search",
        )),
    );
    let info = permission_info(&r, None, false);
    assert_eq!(info.title, "Web Search via Parallel \"current releases\"");
    assert_eq!(info.lines, vec!["Query: current releases"]);
}

#[test]
fn edit_patch_text() {
    let patch = "*** Begin Patch\n*** Update File: src/index.ts\n@@\n-old\n+const arrow = \"→\"\n*** End Patch";
    let r = req(
        "edit",
        &["src/index.ts"],
        json!({}),
        Some(running(
            "edit",
            json!({"patchText": patch}),
            json!({}),
            "call-edit",
        )),
    );
    let info = permission_info(&r, Some(&super::super::util::cwd()), false);
    assert_eq!(
        (
            info.title.as_str(),
            info.diff.clone(),
            info.patch.as_deref()
        ),
        ("Edit src/index.ts", None, Some(patch))
    );
    let info = permission_info(&r, Some(&super::super::util::cwd()), true);
    assert_eq!(
        (
            info.title.as_str(),
            info.lines.clone(),
            info.diff,
            info.patch
        ),
        ("Edit src/index.ts", vec![patch.to_string()], None, None)
    );
}

#[test]
fn always_copy() {
    assert_eq!(
        permission_always_lines("bash", &["*".into()]),
        vec!["This will always allow bash for this project."]
    );
    assert_eq!(
        permission_always_lines("read", &["src/**/*.ts".into(), "src/**/*.tsx".into()]),
        vec![
            "This will always allow the following patterns for this project.",
            "- src/**/*.ts",
            "- src/**/*.tsx"
        ]
    );
}
