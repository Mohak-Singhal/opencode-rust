//! `opencode-rs machine update` against a stub v2 server: target selection, request bodies, upstream output strings, error
//! pass-through, and `--wait` reconnection behaviour.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Output};
#[cfg(unix)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[path = "machine_update/more.rs"]
mod more;

type Requests = Arc<Mutex<Vec<(String, String)>>>;

fn reply(status: u16, body: &str) -> (u16, String) {
    (status, body.to_string())
}

/// A stub server answering every request through `handler(path, body)`. Returns its URL and the recorded requests.
fn stub(
    mut handler: impl FnMut(&str, &str) -> (u16, String) + Send + 'static,
) -> (String, Requests) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut conn) = stream else { break };
            let seen = seen.clone();
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                match conn.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        request.extend_from_slice(&buffer[..n]);
                        if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&request[..end]).into_owned();
                            let length = head
                                .lines()
                                .find_map(|line| {
                                    let (name, value) = line.split_once(':')?;
                                    name.eq_ignore_ascii_case("content-length")
                                        .then(|| value.trim().parse::<usize>().ok())
                                        .flatten()
                                })
                                .unwrap_or(0);
                            let start = end + 4;
                            while request.len() < start + length {
                                match conn.read(&mut buffer) {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => request.extend_from_slice(&buffer[..n]),
                                }
                            }
                            let body = String::from_utf8_lossy(&request[start..]).into_owned();
                            let path = head
                                .lines()
                                .next()
                                .and_then(|line| line.split_whitespace().nth(1))
                                .unwrap_or("/")
                                .to_string();
                            seen.lock().unwrap().push((path.clone(), body.clone()));
                            let (status, body) = handler(&path, &body);
                            let reason = match status {
                                200 => "OK",
                                400 => "Bad Request",
                                404 => "Not Found",
                                409 => "Conflict",
                                503 => "Service Unavailable",
                                _ => "Error",
                            };
                            let response = format!(
                                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = conn.write_all(response.as_bytes());
                            break;
                        }
                    }
                }
            }
        }
    });
    (format!("http://{address}"), requests)
}

fn opencode_rs(server: &str, args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_opencode-rs"))
        .arg("machine")
        .args(args)
        .args(["--server", server])
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("XDG_DATA_HOME", home.path().join("data"))
        .env("XDG_STATE_HOME", home.path().join("state"))
        .env("XDG_CACHE_HOME", home.path().join("cache"))
        .env_remove("OPENCODE_PASSWORD")
        .env_remove("OPENCODE_SERVER_PASSWORD")
        .env_remove("OPENCODE_FLAGS")
        .stdin(std::process::Stdio::null())
        .current_dir(home.path())
        .output()
        .expect("run opencode-rs")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

fn health(path: &str) -> bool {
    path == "/api/info"
}

fn update_body(requests: &Requests) -> serde_json::Value {
    let requests = requests.lock().unwrap();
    let (_, body) = requests
        .iter()
        .find(|(path, _)| path.ends_with("/update"))
        .expect("no update request");
    serde_json::from_str(body).unwrap()
}

#[test]
fn help_lists_the_name_and_all_four_flags() {
    let output = opencode_rs("http://127.0.0.1:9", &["update", "--help"]);
    let stdout = text(&output.stdout);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(stdout.contains("Update a machine's worker"), "{stdout}");
    assert!(stdout.contains("[<name>]"), "{stdout}");
    for flag in ["--all", "--to", "--force", "--wait"] {
        assert!(stdout.contains(flag), "{flag} missing from {stdout}");
    }
}

#[test]
fn name_and_all_are_mutually_exclusive_and_one_is_required() {
    let (server, _) = stub(|path, _| {
        if health(path) {
            reply(
                200,
                concat!(r#"{"version":""#, env!("CARGO_PKG_VERSION"), r#""}"#),
            )
        } else {
            reply(500, "{}")
        }
    });
    let both = opencode_rs(&server, &["update", "gpu", "--all"]);
    assert_eq!(both.status.code(), Some(1));
    assert_eq!(
        text(&both.stderr),
        "Pass a machine name or --all, not both.\n"
    );
    let neither = opencode_rs(&server, &["update"]);
    assert_eq!(neither.status.code(), Some(1));
    assert_eq!(
        text(&neither.stderr),
        "Pass a machine name, or --all to update every online machine.\n"
    );
}

#[test]
fn a_named_update_sends_drain_and_prints_the_answer() {
    let (server, requests) = stub(|path, _| {
        if health(path) {
            reply(
                200,
                concat!(r#"{"version":""#, env!("CARGO_PKG_VERSION"), r#""}"#),
            )
        } else {
            reply(
                200,
                r#"{"data":{"machine":"gpu","version":"0.2.0","state":"downloading","runningProcesses":null,"activeForwards":null}}"#,
            )
        }
    });
    let output = opencode_rs(&server, &["update", "gpu"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "gpu is downloading worker 0.2.0.\n");
    assert_eq!(update_body(&requests), serde_json::json!({"mode": "drain"}));
}

#[test]
fn to_and_force_are_sent_together() {
    let (server, requests) = stub(|path, _| {
        if health(path) {
            reply(
                200,
                concat!(r#"{"version":""#, env!("CARGO_PKG_VERSION"), r#""}"#),
            )
        } else {
            reply(
                200,
                r#"{"data":{"machine":"gpu","version":"0.3.0","state":"up-to-date","runningProcesses":null,"activeForwards":null}}"#,
            )
        }
    });
    let output = opencode_rs(&server, &["update", "gpu", "--to", "0.3.0", "--force"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "gpu already runs worker 0.3.0.\n");
    assert_eq!(
        update_body(&requests),
        serde_json::json!({"version": "0.3.0", "mode": "force"})
    );
}

#[test]
fn all_skips_every_non_online_machine_and_updates_the_online_ones() {
    let (server, requests) = stub(|path, _| {
        if health(path) {
            reply(
                200,
                concat!(r#"{"version":""#, env!("CARGO_PKG_VERSION"), r#""}"#),
            )
        } else if path == "/api/experimental/machine" {
            reply(
                200,
                r#"{"data":[
                    {"id":"gpu","status":{"type":"online","os":"linux","arch":"x64"}},
                    {"id":"laptop","status":{"type":"offline"}},
                    {"id":"worker","status":{"type":"unpaired"}},
                    {"id":"old","status":{"type":"incompatible","reason":{"type":"protocol-mismatch","worker":1,"server":2}}}
                ]}"#,
            )
        } else {
            reply(
                200,
                r#"{"data":{"machine":"gpu","version":"0.2.0","state":"draining","runningProcesses":1,"activeForwards":2}}"#,
            )
        }
    });
    let output = opencode_rs(&server, &["update", "--all"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(stdout.contains("Skipping laptop: offline.\n"), "{stdout}");
    assert!(stdout.contains("Skipping worker: unpaired.\n"), "{stdout}");
    assert!(
        stdout.contains(
            "Skipping old: incompatible, worker speaks protocol 1, this server needs 2; update opencode-worker on that machine.\n"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "gpu has worker 0.2.0 ready and restarts once 1 running command and 2 port forwards finish.\n"
        ),
        "{stdout}"
    );
    assert_eq!(update_body(&requests), serde_json::json!({"mode": "drain"}));
}

#[test]
fn all_with_no_online_machine_succeeds_without_an_update() {
    let (server, requests) = stub(|path, _| {
        if health(path) {
            reply(
                200,
                concat!(r#"{"version":""#, env!("CARGO_PKG_VERSION"), r#""}"#),
            )
        } else {
            reply(
                200,
                r#"{"data":[{"id":"laptop","status":{"type":"offline"}}]}"#,
            )
        }
    });
    let output = opencode_rs(&server, &["update", "--all"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout),
        "Skipping laptop: offline.\nNo online machines to update.\n"
    );
    assert!(
        !requests
            .lock()
            .unwrap()
            .iter()
            .any(|(path, _)| path.ends_with("/update")),
        "unexpected update request"
    );
}

#[test]
fn server_refusals_keep_their_own_message_and_exit_one() {
    let (server, _) = stub(|path, _| {
        if health(path) {
            reply(
                200,
                concat!(r#"{"version":""#, env!("CARGO_PKG_VERSION"), r#""}"#),
            )
        } else {
            reply(
                409,
                r#"{"_tag":"ConflictError","message":"gpu's worker did not update: boom"}"#,
            )
        }
    });
    let output = opencode_rs(&server, &["update", "gpu"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(text(&output.stderr), "gpu's worker did not update: boom\n");
}

#[test]
fn an_invalid_version_keeps_the_server_message() {
    let (server, _) = stub(|path, _| {
        if health(path) {
            reply(
                200,
                concat!(r#"{"version":""#, env!("CARGO_PKG_VERSION"), r#""}"#),
            )
        } else {
            reply(
                400,
                r#"{"_tag":"InvalidRequestError","kind":"invalid_version","message":"0.x is not a worker version."}"#,
            )
        }
    });
    let output = opencode_rs(&server, &["update", "gpu", "--to", "0.x"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(text(&output.stderr), "0.x is not a worker version.\n");
}

#[test]
fn an_unknown_machine_uses_the_machine_not_found_format() {
    let (server, _) = stub(|path, _| {
        if health(path) {
            reply(
                200,
                concat!(r#"{"version":""#, env!("CARGO_PKG_VERSION"), r#""}"#),
            )
        } else {
            reply(
                404,
                r#"{"_tag":"MachineNotFoundError","machine":"gpu","message":"missing"}"#,
            )
        }
    });
    let output = opencode_rs(&server, &["update", "gpu"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(text(&output.stderr), "No machine named \"gpu\".\n");
}

#[test]
fn a_malformed_update_response_is_an_error_not_a_success() {
    let (server, _) = stub(|path, _| {
        if health(path) {
            reply(
                200,
                concat!(r#"{"version":""#, env!("CARGO_PKG_VERSION"), r#""}"#),
            )
        } else {
            reply(200, r#"{"data":"#)
        }
    });
    let output = opencode_rs(&server, &["update", "gpu"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        !output.stderr.is_empty(),
        "a malformed response must report an error"
    );
}

#[test]
fn an_unreachable_server_exits_one() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let output = opencode_rs(&format!("http://{address}"), &["update", "gpu"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output.stderr).contains("Could not reach server"),
        "{}",
        text(&output.stderr)
    );
}

#[test]
fn wait_reports_the_machine_online_on_the_new_version() {
    let (server, _) = stub(|path, _| {
        if health(path) {
            reply(
                200,
                concat!(r#"{"version":""#, env!("CARGO_PKG_VERSION"), r#""}"#),
            )
        } else if path == "/api/experimental/machine" {
            reply(
                200,
                r#"{"data":[{"id":"gpu","status":{"type":"online","version":"0.2.0"}}]}"#,
            )
        } else {
            reply(
                200,
                r#"{"data":{"machine":"gpu","version":"0.2.0","state":"restarting","runningProcesses":null,"activeForwards":null}}"#,
            )
        }
    });
    let output = opencode_rs(&server, &["update", "gpu", "--wait"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout),
        "gpu is restarting on worker 0.2.0.\ngpu is online on worker 0.2.0.\n"
    );
}
