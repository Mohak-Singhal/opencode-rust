//! `opencode-rs machine update` against a stub v2 server: target selection, request bodies, upstream output strings, error
//! pass-through, and `--wait` reconnection behaviour.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

fn opencode-rs(server: &str, args: &[&str]) -> Output {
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
    String::from_utf8_lossy(bytes).into_owned()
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
    let output = opencode-rs("http://127.0.0.1:9", &["update", "--help"]);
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
            reply(200, r#"{"version":"2.4.6"}"#)
        } else {
            reply(500, "{}")
        }
    });
    let both = opencode-rs(&server, &["update", "gpu", "--all"]);
    assert_eq!(both.status.code(), Some(1));
    assert_eq!(
        text(&both.stderr),
        "Pass a machine name or --all, not both.\n"
    );
    let neither = opencode-rs(&server, &["update"]);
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
            reply(200, r#"{"version":"2.4.6"}"#)
        } else {
            reply(
                200,
                r#"{"data":{"machine":"gpu","version":"0.2.0","state":"downloading","runningProcesses":null,"activeForwards":null}}"#,
            )
        }
    });
    let output = opencode-rs(&server, &["update", "gpu"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "gpu is downloading worker 0.2.0.\n");
    assert_eq!(update_body(&requests), serde_json::json!({"mode": "drain"}));
}

#[test]
fn to_and_force_are_sent_together() {
    let (server, requests) = stub(|path, _| {
        if health(path) {
            reply(200, r#"{"version":"2.4.6"}"#)
        } else {
            reply(
                200,
                r#"{"data":{"machine":"gpu","version":"0.3.0","state":"up-to-date","runningProcesses":null,"activeForwards":null}}"#,
            )
        }
    });
    let output = opencode-rs(&server, &["update", "gpu", "--to", "0.3.0", "--force"]);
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
            reply(200, r#"{"version":"2.4.6"}"#)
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
    let output = opencode-rs(&server, &["update", "--all"]);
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
            reply(200, r#"{"version":"2.4.6"}"#)
        } else {
            reply(
                200,
                r#"{"data":[{"id":"laptop","status":{"type":"offline"}}]}"#,
            )
        }
    });
    let output = opencode-rs(&server, &["update", "--all"]);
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
            reply(200, r#"{"version":"2.4.6"}"#)
        } else {
            reply(
                409,
                r#"{"_tag":"ConflictError","message":"gpu's worker did not update: boom"}"#,
            )
        }
    });
    let output = opencode-rs(&server, &["update", "gpu"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(text(&output.stderr), "gpu's worker did not update: boom\n");
}

#[test]
fn an_invalid_version_keeps_the_server_message() {
    let (server, _) = stub(|path, _| {
        if health(path) {
            reply(200, r#"{"version":"2.4.6"}"#)
        } else {
            reply(
                400,
                r#"{"_tag":"InvalidRequestError","kind":"invalid_version","message":"0.x is not a worker version."}"#,
            )
        }
    });
    let output = opencode-rs(&server, &["update", "gpu", "--to", "0.x"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(text(&output.stderr), "0.x is not a worker version.\n");
}

#[test]
fn an_unknown_machine_uses_the_machine_not_found_format() {
    let (server, _) = stub(|path, _| {
        if health(path) {
            reply(200, r#"{"version":"2.4.6"}"#)
        } else {
            reply(
                404,
                r#"{"_tag":"MachineNotFoundError","machine":"gpu","message":"missing"}"#,
            )
        }
    });
    let output = opencode-rs(&server, &["update", "gpu"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(text(&output.stderr), "No machine named \"gpu\".\n");
}

#[test]
fn a_malformed_update_response_is_an_error_not_a_success() {
    let (server, _) = stub(|path, _| {
        if health(path) {
            reply(200, r#"{"version":"2.4.6"}"#)
        } else {
            reply(200, r#"{"data":"#)
        }
    });
    let output = opencode-rs(&server, &["update", "gpu"]);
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
    let output = opencode-rs(&format!("http://{address}"), &["update", "gpu"]);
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
            reply(200, r#"{"version":"2.4.6"}"#)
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
    let output = opencode-rs(&server, &["update", "gpu", "--wait"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout),
        "gpu is restarting on worker 0.2.0.\ngpu is online on worker 0.2.0.\n"
    );
}

#[test]
fn wait_fails_when_the_machine_comes_back_incompatible() {
    let (server, _) = stub(|path, _| {
        if health(path) {
            reply(200, r#"{"version":"2.4.6"}"#)
        } else if path == "/api/experimental/machine" {
            reply(
                200,
                r#"{"data":[{"id":"gpu","status":{"type":"incompatible","reason":{"type":"protocol-mismatch","worker":1,"server":2}}}]}"#,
            )
        } else {
            reply(
                200,
                r#"{"data":{"machine":"gpu","version":"0.2.0","state":"restarting","runningProcesses":null,"activeForwards":null}}"#,
            )
        }
    });
    let output = opencode-rs(&server, &["update", "gpu", "--wait"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output.stderr).contains(
            "gpu came back incompatible: worker speaks protocol 1, this server needs 2; update opencode-worker on that machine."
        ),
        "{}",
        text(&output.stderr)
    );
}

/// The `opencode-rs` process [`opencode-rs`] runs, exposed so a test can keep the child alive and cancel it.
#[cfg(unix)]
fn opencode_rs_command(home: &std::path::Path, server: &str, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_opencode-rs"));
    command
        .arg("machine")
        .args(args)
        .args(["--server", server])
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env_remove("OPENCODE_PASSWORD")
        .env_remove("OPENCODE_SERVER_PASSWORD")
        .env_remove("OPENCODE_FLAGS")
        .stdin(std::process::Stdio::null());
    command
}

/// Reads one HTTP request, returning `(method, path, body)`.
fn read_request(conn: &mut TcpStream) -> (String, String, String) {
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
                    let mut parts = head.lines().next().unwrap_or_default().split_whitespace();
                    let method = parts.next().unwrap_or("GET").to_string();
                    let path = parts.next().unwrap_or("/").to_string();
                    return (method, path, body);
                }
            }
        }
    }
    ("GET".into(), "/".into(), String::new())
}

/// A multi-threaded stub for `machine update`: `/api/info` and the machine list answer from `ids`, and each
/// `POST …/update` is held in flight for `delay` (so tests can see how many run at once) before answering with
/// `downloading`. The machine named by `refuse` answers 409 instead. Returns the URL, the peak number of
/// simultaneous updates, and every machine asked to update, in request order.
fn update_stub(
    ids: Vec<String>,
    delay: Duration,
    refuse: Option<String>,
) -> (String, Arc<AtomicUsize>, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let peak = Arc::new(AtomicUsize::new(0));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let running = Arc::new(AtomicUsize::new(0));
    let (peak_for_threads, asked_for_threads, running_for_threads) =
        (peak.clone(), asked.clone(), running.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut conn) = stream else { break };
            let ids = ids.clone();
            let (peak, asked) = (peak_for_threads.clone(), asked_for_threads.clone());
            let running = running_for_threads.clone();
            let refuse = refuse.clone();
            std::thread::spawn(move || {
                let (method, path, _body) = read_request(&mut conn);
                let (status, body) = if path == "/api/info" {
                    (200, r#"{"version":"2.4.6"}"#.to_string())
                } else if path == "/api/experimental/machine" {
                    let data: Vec<serde_json::Value> = ids
                        .iter()
                        .map(|id| serde_json::json!({ "id": id, "status": { "type": "online" } }))
                        .collect();
                    (200, serde_json::json!({ "data": data }).to_string())
                } else if method == "POST" && path.ends_with("/update") {
                    let id = path
                        .trim_start_matches("/api/experimental/machine/")
                        .trim_end_matches("/update")
                        .to_string();
                    let live = running.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(live, Ordering::SeqCst);
                    asked.lock().unwrap().push(id.clone());
                    std::thread::sleep(delay);
                    running.fetch_sub(1, Ordering::SeqCst);
                    if refuse.as_deref() == Some(id.as_str()) {
                        (
                            409,
                            serde_json::json!({
                                "_tag": "ConflictError",
                                "message": format!("{id}'s worker did not update: boom"),
                            })
                            .to_string(),
                        )
                    } else {
                        (
                            200,
                            serde_json::json!({ "data": {
                                "machine": id,
                                "version": "0.2.0",
                                "state": "downloading",
                                "runningProcesses": null,
                                "activeForwards": null,
                            }})
                            .to_string(),
                        )
                    }
                } else {
                    (404, "{}".to_string())
                };
                let reason = match status {
                    200 => "OK",
                    409 => "Conflict",
                    _ => "Error",
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = conn.write_all(response.as_bytes());
            });
        }
    });
    (url, peak, asked)
}

/// Like [`update_stub`], but every `POST …/update` is held in flight until the caller opens the gate, so a test
/// can observe exactly how many updates are running at once and that the rest have not started. Returns the
/// URL, the peak number of simultaneous updates, every machine asked to update in request order, and the gate
/// (store `true` to release every held update).
#[cfg(unix)]
type GatedUpdateStub = (
    String,
    Arc<AtomicUsize>,
    Arc<Mutex<Vec<String>>>,
    Arc<AtomicBool>,
);

#[cfg(unix)]
fn gated_update_stub(ids: Vec<String>) -> GatedUpdateStub {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let peak = Arc::new(AtomicUsize::new(0));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let running = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(AtomicBool::new(false));
    let (peak_t, asked_t, running_t, gate_t) =
        (peak.clone(), asked.clone(), running.clone(), gate.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut conn) = stream else { break };
            let ids = ids.clone();
            let (peak, asked) = (peak_t.clone(), asked_t.clone());
            let running = running_t.clone();
            let gate = gate_t.clone();
            std::thread::spawn(move || {
                let (method, path, _body) = read_request(&mut conn);
                let (status, body) = if path == "/api/info" {
                    (200, r#"{"version":"2.4.6"}"#.to_string())
                } else if path == "/api/experimental/machine" {
                    let data: Vec<serde_json::Value> = ids
                        .iter()
                        .map(|id| serde_json::json!({ "id": id, "status": { "type": "online" } }))
                        .collect();
                    (200, serde_json::json!({ "data": data }).to_string())
                } else if method == "POST" && path.ends_with("/update") {
                    let id = path
                        .trim_start_matches("/api/experimental/machine/")
                        .trim_end_matches("/update")
                        .to_string();
                    let live = running.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(live, Ordering::SeqCst);
                    asked.lock().unwrap().push(id.clone());
                    // Hold this update in flight until the test opens the gate (bounded, so a failed test
                    // cannot leave the stub holding requests forever).
                    let deadline = std::time::Instant::now() + Duration::from_secs(15);
                    while !gate.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    running.fetch_sub(1, Ordering::SeqCst);
                    (
                        200,
                        serde_json::json!({ "data": {
                            "machine": id,
                            "version": "0.2.0",
                            "state": "downloading",
                            "runningProcesses": null,
                            "activeForwards": null,
                        }})
                        .to_string(),
                    )
                } else {
                    (404, "{}".to_string())
                };
                let reason = match status {
                    200 => "OK",
                    _ => "Error",
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = conn.write_all(response.as_bytes());
            });
        }
    });
    (url, peak, asked, gate)
}

fn machine_ids(count: usize) -> Vec<String> {
    (1..=count).map(|n| format!("m{n:02}")).collect()
}

#[test]
fn updates_run_at_most_four_at_a_time_and_all_of_them_run() {
    let ids = machine_ids(10);
    let (server, peak, asked) = update_stub(ids.clone(), Duration::from_millis(250), None);
    let output = opencode-rs(&server, &["update", "--all"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let observed = peak.load(Ordering::SeqCst);
    assert!(
        observed <= 4,
        "at most four updates may run at once, saw {observed}"
    );
    assert!(
        observed >= 2,
        "the stub saw no overlapping updates ({observed}); the cap must queue, not serialize"
    );
    let mut seen = asked.lock().unwrap().clone();
    seen.sort();
    assert_eq!(
        seen, ids,
        "every online machine must be asked to update exactly once"
    );
}

#[cfg(unix)]
#[test]
fn only_four_updates_are_in_flight_and_the_rest_wait_for_a_slot() {
    let ids = machine_ids(8);
    let (server, peak, asked, gate) = gated_update_stub(ids.clone());
    let home = tempfile::tempdir().unwrap();
    let child = opencode_rs_command(home.path(), &server, &["update", "--all"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Wait until the first four updates are in flight, then hold for a beat: a fifth must not start while
    // every slot is busy. Observations are recorded and the gate opened before any assertion, so a failure
    // releases the stub instead of leaving the child stuck.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while asked.lock().unwrap().len() < 4 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let held_at_four = asked.lock().unwrap().len();
    std::thread::sleep(Duration::from_millis(500));
    let held_after_wait = asked.lock().unwrap().len();
    gate.store(true, Ordering::SeqCst);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(held_at_four, 4, "four updates should be in flight");
    assert_eq!(
        held_after_wait, 4,
        "a fifth update must wait for a free slot, not start early"
    );
    assert_eq!(
        peak.load(Ordering::SeqCst),
        4,
        "no more than four updates may run at once"
    );
    let mut seen = asked.lock().unwrap().clone();
    seen.sort();
    assert_eq!(
        seen, ids,
        "every queued machine must eventually be asked exactly once"
    );
    assert_eq!(
        text(&output.stdout)
            .matches("is downloading worker 0.2.0.")
            .count(),
        8,
        "{}",
        text(&output.stdout)
    );
}

#[test]
fn a_refused_update_does_not_stop_the_independent_ones() {
    let (server, _peak, asked) = update_stub(
        vec!["cpu".into(), "gpu".into(), "tpu".into()],
        Duration::from_millis(20),
        Some("cpu".into()),
    );
    let output = opencode-rs(&server, &["update", "--all"]);
    assert_eq!(output.status.code(), Some(1));
    let stdout = text(&output.stdout);
    assert!(
        stdout.contains("gpu is downloading worker 0.2.0.\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("tpu is downloading worker 0.2.0.\n"),
        "{stdout}"
    );
    assert!(
        text(&output.stderr).contains("cpu's worker did not update: boom"),
        "{}",
        text(&output.stderr)
    );
    let mut seen = asked.lock().unwrap().clone();
    seen.sort();
    assert_eq!(
        seen,
        vec!["cpu".to_string(), "gpu".to_string(), "tpu".to_string()]
    );
}

#[cfg(unix)]
#[test]
fn cancelling_an_update_run_stops_it_promptly() {
    // Eight machines, four at a time, three seconds each: running to the end takes at least six seconds.
    let (_server, _peak, asked) = update_stub(machine_ids(8), Duration::from_secs(3), None);
    let home = tempfile::tempdir().unwrap();
    let mut child = opencode_rs_command(home.path(), &_server, &["update", "--all"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while asked.lock().unwrap().is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the CLI never asked to update a machine"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let cancelled = std::time::Instant::now();
    // SAFETY: the child is the process this test started.
    unsafe {
        libc::kill(child.id() as i32, libc::SIGINT);
    }
    let status = child.wait().unwrap();
    assert!(
        cancelled.elapsed() < Duration::from_secs(3),
        "a cancelled run must stop promptly, not finish the queue"
    );
    assert!(
        !status.success(),
        "a cancelled run must not report success: {status:?}"
    );
    assert_eq!(
        status.code(),
        Some(130),
        "SIGINT must exit 130 like upstream's interrupted main fiber: {status:?}"
    );
    let seen = asked.lock().unwrap().len();
    assert!(
        seen <= 4,
        "queued updates must not start after cancellation, saw {seen} started"
    );
}
