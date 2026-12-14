//! Tests for background job completion notices and subagent reports.

use super::*;
use serde_json::json;

fn recovery() -> JobRecovery {
    JobRecovery::Subagent {
        parent_session_id: "ses_deliver_parent".into(),
        child_session_id: "ses_deliver_child".into(),
        agent: "explore".into(),
        description: "Deliver report".into(),
        outstanding: None,
    }
}

/// subagent-completion.test.ts "leaves the report body unchanged when no background work runs" and "formats
/// shell, image, and subagent items with descendant session context" (2.3.0).
#[test]
fn format_body_lists_running_work() {
    assert_eq!(format_body("Report body", "ses_child", &[]), "Report body");
    let items = [
        json!({"kind": "shell", "sessionID": "ses_child", "shellID": "shell_1", "command": "bun test\n  --watch"}),
        json!({"kind": "shell", "sessionID": "ses_grandchild", "shellID": "shell_2", "command": "  echo   hi  "}),
        json!({"kind": "image", "sessionID": "ses_child", "path": "/tmp/chart.png", "model": "openai/gpt-image-1"}),
        json!({"kind": "image", "sessionID": "ses_other", "path": "/tmp/other.png", "model": "acme/image"}),
        json!({"kind": "subagent", "sessionID": "ses_child", "childSessionID": "ses_grandchild", "agent": "explore", "description": "Audit\n routes"}),
        json!({"kind": "codemode", "sessionID": "ses_child", "jobID": "cm_1"}),
        json!({"kind": "codemode", "sessionID": "ses_grandchild", "jobID": "cm_2"}),
    ];
    assert_eq!(
        format_body("Report body", "ses_child", &items),
        [
            "Report body",
            "",
            "Background work still running:",
            "- shell (shell_1): bun test --watch",
            "- shell (shell_2, in ses_grandchild): echo hi",
            "- image (openai/gpt-image-1): /tmp/chart.png",
            "- image (acme/image, in ses_other): /tmp/other.png",
            "- subagent (explore, sessionID: ses_grandchild): Audit routes",
            "- Code Mode script (cm_1)",
            "- Code Mode script (cm_2, in ses_grandchild)",
        ]
        .join("\n")
    );
}

/// "labels a completed report with pending background work as running, only in the model text" and "preserves a
/// pre-formatted cancelled body so restart replay keeps running-work context".
#[test]
fn notice_state_and_body() {
    let r = recovery();
    let text = |status, output: Option<&str>, error: Option<&str>| {
        subagent_notice(
            status,
            output.map(str::to_string),
            error.map(str::to_string),
            None,
            &r,
        )
        .map(|n| n.text)
    };
    // 2.3.1 (#64026): the state and the still-running list come from the outstanding-work snapshot.
    let JobRecovery::Subagent {
        parent_session_id,
        child_session_id,
        agent,
        description,
        ..
    } = r.clone()
    else {
        unreachable!()
    };
    let snapshot = JobRecovery::Subagent {
        outstanding: Some(vec![
            json!({"kind": "shell", "sessionID": child_session_id, "shellID": "shell_1", "command": "bun test"}),
        ]),
        parent_session_id,
        child_session_id,
        agent,
        description,
    };
    let running = subagent_notice(
        JobStatus::Completed,
        Some("All green".into()),
        None,
        Some("msg_n".into()),
        &snapshot,
    )
    .unwrap();
    assert_eq!(
        running.text,
        "<background-result kind=\"subagent\" sessionID=\"ses_deliver_child\" state=\"running\" description=\"Deliver report\">\nAll green\n\nBackground work still running:\n- shell (shell_1): bun test\n</background-result>"
    );
    assert_eq!(running.metadata["state"], "completed");
    assert_eq!(
        (running.id.as_deref(), running.session_id.as_str()),
        (Some("msg_n"), "ses_deliver_parent")
    );
    assert_eq!(
        text(JobStatus::Error, None, Some("boom")).unwrap(),
        "<background-result kind=\"subagent\" sessionID=\"ses_deliver_child\" state=\"error\" description=\"Deliver report\">\nboom\n</background-result>"
    );
    assert_eq!(
        text(JobStatus::Cancelled, None, None).unwrap(),
        "<background-result kind=\"subagent\" sessionID=\"ses_deliver_child\" state=\"cancelled\" description=\"Deliver report\">\nSubagent cancelled\n</background-result>"
    );
    // A running job has nothing to report.
    assert!(text(JobStatus::Running, None, None).is_none());
    assert_eq!(
        text(JobStatus::Completed, Some("All done"), None).unwrap(),
        "<background-result kind=\"subagent\" sessionID=\"ses_deliver_child\" state=\"completed\" description=\"Deliver report\">\nAll done\n</background-result>"
    );
    // An older row without the snapshot replays its recorded status and keeps its full body.
    let old = "All green\n\nBackground work still running:\n- shell (shell_1): bun test";
    assert_eq!(
        text(JobStatus::Completed, Some(old), None).unwrap(),
        format!(
            "<background-result kind=\"subagent\" sessionID=\"ses_deliver_child\" state=\"completed\" description=\"Deliver report\">\n{old}\n</background-result>"
        )
    );
    let output =
        "Subagent cancelled\n\nBackground work still running:\n- shell (shell_1): bun test";
    assert_eq!(
        text(JobStatus::Cancelled, Some(output), None).unwrap(),
        format!(
            "<background-result kind=\"subagent\" sessionID=\"ses_deliver_child\" state=\"cancelled\" description=\"Deliver report\">\n{output}\n</background-result>"
        )
    );
    assert_eq!(
        text(JobStatus::Cancelled, None, Some("Cancel failed")).unwrap(),
        "<background-result kind=\"subagent\" sessionID=\"ses_deliver_child\" state=\"cancelled\" description=\"Deliver report\">\nCancel failed\n</background-result>"
    );
}
