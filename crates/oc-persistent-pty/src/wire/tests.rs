//! Unit tests for the protocol-9 wire types: decoding processes, responses and stream events, and JSON encoding.

use super::*;
use serde_json::json;

fn terminal_json() -> serde_json::Value {
    json!({
        "id": 3, "mode": "pty", "pid": 42, "command": ["/bin/bash", "-i"], "cwd": "/tmp", "group_id": "ses_1",
        "lifecycle": {"status": "exited", "exit_code": null}, "output_head": 0, "output_tail": 12,
        "started_at": 1700000000000u64, "exited_at": 1700000001000u64,
        "pty": {"title": "Terminal", "user_title": null, "foreground_process": null, "cols": 80, "rows": 24}
    })
}

fn pipe_json() -> serde_json::Value {
    json!({
        "id": 4, "mode": "pipe", "pid": 43, "command": ["/bin/sh", "-c", "echo hi"], "cwd": "/tmp", "group_id": "proj",
        "lifecycle": {"status": "exited", "exit_code": null, "signal": "SIGTERM"}, "output_head": 0,
        "output_tail": 3, "started_at": 1700000000000u64, "exited_at": null,
        "pipe": {"output_path": "/tmp/sh_1.out", "output_lines": 1, "metadata": {"id": "sh_1"}}
    })
}

#[test]
fn decodes_processes_and_lifecycles() {
    let t: ProcessInfo = serde_json::from_value(terminal_json()).unwrap();
    assert_eq!(
        t.lifecycle,
        Lifecycle::Exited {
            exit_code: None,
            signal: None
        }
    );
    assert_eq!(t.command, vec!["/bin/bash", "-i"]);
    assert_eq!(
        (t.mode, t.pty.as_ref().unwrap().cols, t.pipe.is_none()),
        (Mode::Pty, 80, true)
    );
    let p: ProcessInfo = serde_json::from_value(pipe_json()).unwrap();
    assert_eq!(
        p.lifecycle,
        Lifecycle::Exited {
            exit_code: None,
            signal: Some("SIGTERM".into())
        }
    );
    assert_eq!(
        (p.mode, p.exited_at, p.pipe.as_ref().unwrap().output_lines),
        (Mode::Pipe, None, 1)
    );
    assert_eq!(p.pipe.as_ref().unwrap().metadata["id"], "sh_1");
    let running: Lifecycle = serde_json::from_value(json!({"status": "running"})).unwrap();
    assert_eq!(running, Lifecycle::Running);
    let failed: Lifecycle =
        serde_json::from_value(json!({"status": "failed", "message": "boom"})).unwrap();
    assert_eq!(
        failed,
        Lifecycle::Failed {
            message: "boom".into()
        }
    );
    // Protocol 9 requires the process fields.
    assert!(serde_json::from_value::<ProcessInfo>(json!({"id": 1, "pid": null})).is_err());
}

#[test]
fn decodes_responses() {
    let pong = WireResponse::decode(
        br#"{"type":"pong","instance_id":"i","pid":7,"protocol":9,"features":[]}"#,
    )
    .unwrap();
    assert_eq!(
        pong,
        WireResponse::Pong {
            instance_id: "i".into(),
            pid: 7,
            protocol: 9,
            features: vec![]
        }
    );
    // `features` is required since protocol 9.
    assert!(
        WireResponse::decode(br#"{"type":"pong","instance_id":"i","pid":7,"protocol":9}"#).is_err()
    );
    assert_eq!(
        WireResponse::decode(br#"{"type":"ok"}"#).unwrap(),
        WireResponse::Ok
    );
    assert_eq!(
        WireResponse::decode(br#"{"type":"owned"}"#).unwrap(),
        WireResponse::Owned
    );
    let handoff =
        WireResponse::decode(br#"{"type":"handoff","ticket":"t","expires_at":1700000000000}"#)
            .unwrap();
    assert_eq!(handoff.type_name(), "handoff");
    let attached = json!({
        "type": "attached", "process": terminal_json(), "role": "observer", "generation": 2,
        "requested_offset": 0, "available_offset": 0, "end_offset": 12, "truncated": false,
        "replay_base64": "aGVsbG8="
    });
    let attached = WireResponse::decode(attached.to_string().as_bytes()).unwrap();
    assert!(matches!(
        attached,
        WireResponse::Attached {
            role: Role::Observer,
            generation: 2,
            ..
        }
    ));
    let processes = json!({"type": "processes", "processes": [terminal_json(), pipe_json()]});
    let processes = WireResponse::decode(processes.to_string().as_bytes()).unwrap();
    assert!(matches!(&processes, WireResponse::Processes { processes } if processes.len() == 2));
    let process = WireResponse::decode(
        json!({"type": "process", "process": pipe_json()})
            .to_string()
            .as_bytes(),
    );
    assert_eq!(process.unwrap().type_name(), "process");
    let exited = WireResponse::decode(
            br#"{"type":"exited","exit_code":null,"signal":"SIGKILL","final_offset":9,"output_lines":2,"exited_at":5}"#,
        )
        .unwrap();
    assert_eq!(
        exited,
        WireResponse::Exited {
            exit_code: None,
            signal: Some("SIGKILL".into()),
            final_offset: 9,
            output_lines: Some(2),
            output_error: None,
            exited_at: 5,
        }
    );
    let error =
        WireResponse::decode(br#"{"type":"error","message":"authentication failed"}"#).unwrap();
    assert_eq!(
        error,
        WireResponse::Error {
            message: "authentication failed".into()
        }
    );
    assert!(WireResponse::decode(br#"{"type":"terminals","terminals":[]}"#).is_err());
    assert!(WireResponse::decode(br#"{"type":"nope"}"#).is_err());
    assert!(WireResponse::decode(b"not json").is_err());
}

#[test]
fn maps_stream_events() {
    let r = WireResponse::decode(
        br#"{"type":"resized","cols":100,"rows":30,"generation":4,"checkpoint_base64":"AAE="}"#,
    )
    .unwrap();
    assert_eq!(
        stream_event(r).unwrap(),
        Some(StreamEvent::Resized {
            cols: 100,
            rows: 30,
            generation: 4,
            checkpoint: vec![0, 1]
        })
    );
    let r =
        WireResponse::decode(br#"{"type":"exited","exit_code":3,"final_offset":99,"exited_at":1}"#)
            .unwrap();
    assert_eq!(
        stream_event(r).unwrap(),
        Some(StreamEvent::Exited {
            exit_code: Some(3),
            final_offset: 99
        })
    );
    assert_eq!(stream_event(WireResponse::Ok).unwrap(), None);
}

#[test]
fn ws_json_matches_json_stringify() {
    let e = StreamEvent::Exited {
        exit_code: None,
        final_offset: 5,
    };
    assert_eq!(
        e.to_ws_json().unwrap().to_string(),
        r#"{"type":"exited","finalOffset":5}"#
    );
    let e = StreamEvent::Exited {
        exit_code: Some(0),
        final_offset: 5,
    };
    assert_eq!(
        e.to_ws_json().unwrap().to_string(),
        r#"{"type":"exited","exitCode":0,"finalOffset":5}"#
    );
    let e = StreamEvent::ControllerChanged {
        attachment_id: None,
        generation: 1,
    };
    assert_eq!(
        e.to_ws_json().unwrap().to_string(),
        r#"{"type":"controller_changed","generation":1}"#
    );
    let e = StreamEvent::ControllerChanged {
        attachment_id: Some("a".into()),
        generation: 1,
    };
    assert_eq!(
        e.to_ws_json().unwrap().to_string(),
        r#"{"type":"controller_changed","attachmentID":"a","generation":1}"#
    );
    let e = StreamEvent::ForegroundProcessChanged { process: None };
    assert_eq!(
        e.to_ws_json().unwrap().to_string(),
        r#"{"type":"foreground_process_changed","process":null}"#
    );
    let e = StreamEvent::TitleChanged { title: "t".into() };
    assert_eq!(
        e.to_ws_json().unwrap().to_string(),
        r#"{"type":"title_changed","title":"t"}"#
    );
    let e = StreamEvent::Resized {
        cols: 1,
        rows: 2,
        generation: 3,
        checkpoint: vec![255],
    };
    assert_eq!(
        e.to_ws_json().unwrap().to_string(),
        r#"{"type":"resized","cols":1,"rows":2,"generation":3,"checkpoint":"/w=="}"#
    );
    assert!(
        StreamEvent::Output {
            start: 0,
            end: 0,
            data: vec![]
        }
        .to_ws_json()
        .is_none()
    );
}

#[test]
fn lenient_base64() {
    assert_eq!(decode_base64("aGVsbG8="), b"hello");
    assert_eq!(decode_base64("aGVsbG8"), b"hello");
    assert_eq!(decode_base64(""), b"");
    assert_eq!(decode_base64("aGVs\nbG8="), b"hello");
}
