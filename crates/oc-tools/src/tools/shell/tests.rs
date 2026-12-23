//! Unit tests for the `shell` tool.

use super::description::os_name;
use super::*;
use crate::shell::result::Output;
use oc_schema::ToolContent;

#[test]
fn descriptions() {
    assert!(!description(None).contains("Commands run on"));
    // 2.3.1 (#63699, #63718).
    assert_eq!(
        description(None),
        "Execute a shell command and return its output. Quote file paths containing spaces or special characters. Prefer dedicated tools over shell commands when possible. When output is large, the full result is saved to a file and a truncated preview is returned. Rely on automatic truncation unless filtering the output is more useful. Commands still running after their timeout move to the background. Background commands return immediately, and you will be notified when they complete. The current session ID is available in the OPENCODE_SESSION_ID environment variable."
    );
    assert!(
        description(Some("bash"))
            .contains(&format!("Commands run on {} using bash. Quote", os_name()))
    );
}

fn info(pid: Option<u32>) -> oc_schema::message::ShellInfo {
    oc_schema::message::ShellInfo {
        id: "sh_1".into(),
        status: oc_schema::message::ShellStatus::Running,
        command: "sleep 1".into(),
        cwd: "/d".into(),
        shell: "/bin/bash".into(),
        file: "/d/sh_1.out".into(),
        pid,
        exit: None,
        signal: None,
        metadata: Default::default(),
        time: oc_schema::message::ShellTime {
            started: 1_000,
            completed: None,
        },
    }
}

/// tool-shell.test.ts (2.3.0): a backgrounded command reports its PID, output file and elapsed time.
#[test]
fn background_content() {
    let result = tool_result(background_result(&info(Some(4242)), 3_500, None), None);
    assert_eq!(
            result.content,
            vec![
                ToolContent::Text { text: "Command moved to the background (shell ID: sh_1).\nPID: 4242\nOutput is streaming to: /d/sh_1.out".into() },
                ToolContent::Text { text: BACKGROUND_INSTRUCTION.into() },
            ]
        );
    assert_eq!(
        serde_json::to_string(&result.metadata).unwrap(),
        r#"{"status":"running","truncated":false,"shellID":"sh_1","pid":4242}"#
    );
    assert_eq!(
        serde_json::to_string(&result.output).unwrap(),
        r#"{"shellID":"sh_1","exitCode":null,"truncated":false,"fullOutputPath":"/d/sh_1.out","pid":4242,"wallTimeSeconds":2.5,"output":"Command moved to the background (shell ID: sh_1).\nPID: 4242\nOutput is streaming to: /d/sh_1.out"}"#
    );
    let without = tool_result(background_result(&info(None), 500, None), None);
    assert_eq!(
            without.content[0],
            ToolContent::Text { text: "Command moved to the background (shell ID: sh_1).\nOutput is streaming to: /d/sh_1.out".into() }
        );
    assert_eq!(without.output.unwrap()["wallTimeSeconds"], json!(0));
    // tool-shell.test.ts (2.3.1, #63699): a foreground timeout says how long the command had.
    let timed_out = tool_result(background_result(&info(Some(7)), 1_010, Some(10)), None);
    assert_eq!(
            timed_out.content[0],
            ToolContent::Text {
                text: "Command moved to the background (shell ID: sh_1).\nPID: 7\nOutput is streaming to: /d/sh_1.out\n\nThe command did not finish within its timeout of 0.01 seconds and was moved to the background. Do not start another copy while it is running.".into()
            }
        );
    assert!(background_text(&info(None), Some(120_000)).ends_with("timeout of 120 seconds and was moved to the background. Do not start another copy while it is running."));
}

#[test]
fn completed_content() {
    let output = ShellOutput {
        base: Output {
            output: "x".into(),
            exit: Some(1),
            ..Default::default()
        },
        wall_time_seconds: 2.0,
        ..Default::default()
    };
    let result = tool_result(output, Some(120_000));
    assert_eq!(
        result.content,
        vec![
            ToolContent::Text { text: "x".into() },
            ToolContent::Text {
                text: "Exit code: 1".into()
            }
        ]
    );
    assert_eq!(
        serde_json::to_string(&result.metadata).unwrap(),
        r#"{"status":"completed","truncated":false,"exit":1}"#
    );
    assert_eq!(
        serde_json::to_string(&result.output).unwrap(),
        r#"{"exitCode":1,"truncated":false,"wallTimeSeconds":2,"output":"x"}"#
    );
}

#[test]
fn code_mode_structured_output_can_exceed_model_preview() {
    let mut output = ShellOutput {
        base: Output {
            output: "model preview".into(),
            truncated: true,
            ..Default::default()
        },
        structured_base: Some(Output {
            output: "complete structured result".into(),
            truncated: false,
            ..Default::default()
        }),
        ..Default::default()
    };
    let result = tool_result(output.clone(), None);
    assert_eq!(
        result.content,
        vec![ToolContent::Text {
            text: "model preview".into()
        }]
    );
    assert_eq!(
        result.output.as_ref().unwrap()["output"],
        json!("complete structured result")
    );
    assert_eq!(result.output.as_ref().unwrap()["truncated"], json!(false));

    output.structured_base = None;
    assert_eq!(
        tool_result(output, None).output.unwrap()["output"],
        json!("model preview")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn code_mode_shell_reads_up_to_one_mib_for_structured_output() {
    use crate::host::ShellInvocation;
    use crate::shell::service::ShellService;
    use oc_schema::Metadata;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    let dir = tempfile::tempdir().unwrap();
    let service = ShellService::new(dir.path().to_path_buf(), None);
    let invocation = ShellInvocation {
        command: "python3 -c 'import sys; sys.stdout.write(\"x\" * 70000)'".into(),
        cwd: dir.path().to_string_lossy().into_owned(),
        timeout: 0,
        shell: "/bin/sh".into(),
        env: std::env::vars().collect::<HashMap<_, _>>(),
    };
    let started = service
        .spawn(&invocation, Metadata::new(), "project")
        .await
        .unwrap();
    let ShellJob { run, settled } = job(
        service.clone(),
        started,
        2_000,
        50 * 1024,
        true,
        Some(Arc::new(AtomicU64::new(0))),
    );
    let model_text = run.await.unwrap();
    let output = settled.borrow().clone().unwrap();

    assert!(output.base.truncated);
    assert!(model_text.len() < 70_000);
    assert_eq!(
        output.structured_base.as_ref().unwrap().output.len(),
        70_000
    );
    assert!(!output.structured_base.as_ref().unwrap().truncated);
    let tool = tool_result(output, None);
    let ToolContent::Text { text } = &tool.content[0] else {
        panic!("expected shell text content")
    };
    assert!(text.len() < 70_000);
    assert_eq!(
        tool.output.as_ref().unwrap()["output"]
            .as_str()
            .unwrap()
            .len(),
        70_000
    );
    assert_eq!(tool.output.as_ref().unwrap()["truncated"], json!(false));
    assert_eq!(tool.metadata.as_ref().unwrap()["truncated"], json!(true));

    let started = service
        .spawn(&invocation, Metadata::new(), "project")
        .await
        .unwrap();
    let ShellJob { run, settled } = job(service, started, 2_000, 50 * 1024, false, None);
    run.await.unwrap();
    let output = settled.borrow().clone().unwrap();
    assert!(output.base.truncated);
    assert!(output.structured_base.is_none());
}

/// A signalled command has no exit code; a cut output names its file.
#[test]
fn signalled_and_truncated_output() {
    let output = ShellOutput {
        base: Output {
            output: "y".into(),
            truncated: true,
            signal: Some("SIGTERM".into()),
            ..Default::default()
        },
        wall_time_seconds: 0.25,
        output_path: Some("/d/sh_1.out".into()),
        ..Default::default()
    };
    assert_eq!(
        serde_json::to_string(&tool_result(output, None).output).unwrap(),
        r#"{"exitCode":null,"signal":"SIGTERM","truncated":true,"fullOutputPath":"/d/sh_1.out","wallTimeSeconds":0.25,"output":"y"}"#
    );
}

/// 2.4.1 (#65365): the structured result says why a command has no exit code; a finished one says nothing.
#[test]
fn killed_output() {
    let output = ShellOutput {
        base: Output {
            output: "partial".into(),
            killed: Some(crate::shell::daemon::LOST.into()),
            ..Default::default()
        },
        wall_time_seconds: 1.0,
        ..Default::default()
    };
    assert_eq!(
        serde_json::to_string(&tool_result(output, None).output).unwrap(),
        r#"{"exitCode":null,"killed":"Command was killed: the process daemon stopped","truncated":false,"wallTimeSeconds":1,"output":"partial"}"#
    );
    let finished = ShellOutput {
        base: Output {
            output: "local".into(),
            exit: Some(0),
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(
        tool_result(finished, None)
            .output
            .unwrap()
            .get("killed")
            .is_none()
    );
}
