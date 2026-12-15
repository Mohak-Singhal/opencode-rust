//! Additional machine-update integration tests (extracted from `machine_update.rs`).

use super::*;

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
