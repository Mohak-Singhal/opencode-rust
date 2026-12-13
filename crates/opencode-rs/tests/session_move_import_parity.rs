//! Phase 6C Track D regression tests for confirmed session move/import parity defects
//! found by probing the built server against upstream opencode 2.4.6
//! (`benchmarks/ram/phase6c/track-d-session-move-import/probe3_results.json`):
//!
//! 1. An idle session move must be applied before the move response returns
//!    (upstream applies `Moved` directly for idle sessions; only an active
//!    execution takes the inbox handoff). opencode-rs currently enqueues the move and
//!    applies it asynchronously, so an immediate GET still shows the old
//!    location/subpath and the inbox still carries the move item.
//! 2. Importing a transcript whose message IDs repeat inside the payload, or
//!    are already taken by a live session, must fail with
//!    `409 ConflictError("Session messages already exist: <sessionID>")` and
//!    create no session row. opencode-rs currently surfaces a `500 UnknownError`.
//!
//! These tests are expected to FAIL until the production fixes land; they are
//! regression tests, not descriptions of current behaviour.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::Value;

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn auth(password: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("opencode:{password}"))
    )
}

fn dechunk(head: &str, body: String) -> String {
    if !head.to_lowercase().contains("transfer-encoding: chunked") {
        return body;
    }
    let mut out = String::new();
    let mut rest = body.as_str();
    while let Some(nl) = rest.find("\r\n") {
        let Ok(size) = usize::from_str_radix(rest[..nl].trim(), 16) else {
            break;
        };
        if size == 0 {
            break;
        }
        let start = nl + 2;
        let end = (start + size).min(rest.len());
        out.push_str(&rest[start..end]);
        rest = rest[end.min(rest.len())..]
            .strip_prefix("\r\n")
            .unwrap_or("");
    }
    out
}

fn request(
    base: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
    directory: &str,
    password: &str,
) -> (u16, String) {
    let address = base.trim_start_matches("http://");
    let (host, port) = address.rsplit_once(':').unwrap();
    let mut stream = TcpStream::connect((host, port.parse::<u16>().unwrap())).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(20))).ok();
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: {}\r\nx-opencode-directory: {directory}\r\nAccept: application/json\r\nConnection: close\r\n",
        auth(password)
    );
    if let Some(body) = body {
        request.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    request.push_str("\r\n");
    if let Some(body) = body {
        request.push_str(body);
    }
    stream.write_all(request.as_bytes()).unwrap();
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
        }
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(head, body)| dechunk(head, body.to_string()))
        .unwrap_or_default();
    (status, body)
}

fn call(
    base: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
    directory: &str,
    password: &str,
) -> (u16, Value) {
    let (status, text) = request(base, method, path, body, directory, password);
    let value = serde_json::from_str(&text).unwrap_or(Value::Null);
    (status, value)
}

fn spawn_server(root: &Path, directory: &Path) -> (Child, String, String) {
    let port = free_port();
    let base = format!("http://127.0.0.1:{port}");
    let log_path = root.join("server.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_opencode-rs"));
    command
        .args([
            "serve",
            "--hostname",
            "127.0.0.1",
            "--port",
            &port.to_string(),
        ])
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone().unwrap()))
        .stderr(Stdio::from(log));
    for (key, value) in [
        ("HOME", root.join("home").display().to_string()),
        (
            "XDG_CONFIG_HOME",
            root.join("home/config").display().to_string(),
        ),
        (
            "XDG_DATA_HOME",
            root.join("home/data").display().to_string(),
        ),
        (
            "XDG_STATE_HOME",
            root.join("home/state").display().to_string(),
        ),
        (
            "XDG_CACHE_HOME",
            root.join("home/cache").display().to_string(),
        ),
        (
            "OPENCODE_TEST_HOME",
            root.join("home").display().to_string(),
        ),
    ] {
        command.env(key, value);
    }
    command
        .env_remove("OPENCODE_PASSWORD")
        .env_remove("OPENCODE_SERVER_PASSWORD");
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut ready: Option<String> = None;
    while ready.is_none() && Instant::now() < deadline {
        let text = std::fs::read_to_string(&log_path).unwrap_or_default();
        if let Some(password) = text
            .split("server password ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .map(str::to_string)
        {
            for _ in 0..100 {
                if request(&base, "GET", "/api/info", None, "", &password).0 == 200 {
                    ready = Some(password);
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        if ready.is_none() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    match ready {
        Some(password) => (child, base, password),
        None => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("server never became ready");
        }
    }
}

fn realpath(path: &Path) -> String {
    path.canonicalize().unwrap().display().to_string()
}

fn project_dir(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(path)
        .status()
        .expect("git init");
    assert!(status.success(), "git init failed in {}", path.display());
}

fn subpath(body: &Value) -> Option<&str> {
    body.get("subpath").and_then(Value::as_str)
}

struct Server {
    child: Child,
    base: String,
    password: String,
    proj: String,
}

impl Server {
    fn create(&self, directory: &str) -> Value {
        let (status, body) = call(
            &self.base,
            "POST",
            "/api/session",
            Some("{}"),
            directory,
            &self.password,
        );
        assert_eq!(status, 200, "session create failed: {body}");
        body["data"].clone()
    }

    fn get(&self, id: &str) -> (u16, Value) {
        call(
            &self.base,
            "GET",
            &format!("/api/session/{id}"),
            None,
            &self.proj,
            &self.password,
        )
    }

    /// Export `id`, polling until a prompted user message has been projected.
    fn export_with_message(&self, id: &str) -> Value {
        let (status, body) = call(
            &self.base,
            "POST",
            &format!("/api/session/{id}/prompt"),
            Some(&serde_json::json!({"text": "hello track-d"}).to_string()),
            &self.proj,
            &self.password,
        );
        assert_eq!(status, 200, "prompt failed: {body}");
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let (status, body) = call(
                &self.base,
                "GET",
                &format!("/api/experimental/session/{id}/export"),
                None,
                &self.proj,
                &self.password,
            );
            assert_eq!(status, 200, "export failed: {body}");
            let data = body["data"].clone();
            if data["messages"].as_array().is_some_and(|m| !m.is_empty()) {
                let _ = call(
                    &self.base,
                    "POST",
                    &format!("/api/session/{id}/interrupt"),
                    Some("{}"),
                    &self.proj,
                    &self.password,
                );
                return data;
            }
            assert!(
                Instant::now() < deadline,
                "prompted message never projected into the export"
            );
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn setup() -> (Server, std::path::PathBuf, std::path::PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().to_path_buf();
    // Leak the tempdir handle so cleanup happens at process exit instead of
    // before the server (which holds state under it) stops.
    std::mem::forget(root);
    let proj = root_path.join("proj");
    let other = root_path.join("other");
    project_dir(&proj);
    project_dir(&other);
    std::fs::create_dir_all(root_path.join("home")).unwrap();
    std::fs::create_dir_all(proj.join("sub")).unwrap();
    let (child, base, password) = spawn_server(&root_path, &proj);
    let server = Server {
        child,
        base,
        password,
        proj: realpath(&proj),
    };
    (server, proj, other)
}

/// Defect 1: an idle move applies synchronously (no inbox handoff), matching
/// upstream `SessionMove.move` — "An idle Session applies the move directly".
#[test]
fn idle_move_applies_before_the_response_returns() {
    let (server, proj, other) = setup();
    let sub = proj.join("sub");

    // Same-project move into a nested directory.
    let session = server.create(&server.proj.clone());
    let id = session["id"].as_str().unwrap();
    let (status, body) = call(
        &server.base,
        "POST",
        &format!("/api/session/{id}/move"),
        Some(&serde_json::json!({"directory": realpath(&sub)}).to_string()),
        &server.proj,
        &server.password,
    );
    assert_eq!(status, 204, "move failed: {body}");
    let (status, body) = server.get(id);
    assert_eq!(status, 200, "get after move failed: {body}");
    assert_eq!(
        body["data"]["location"]["directory"],
        realpath(&sub),
        "idle move was not applied before the response returned"
    );
    assert_eq!(subpath(&body["data"]), Some("sub"));
    let (status, inbox) = call(
        &server.base,
        "GET",
        &format!("/api/session/{id}/inbox"),
        None,
        &server.proj,
        &server.password,
    );
    assert_eq!(status, 200, "inbox failed: {inbox}");
    let pending_move = inbox["data"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["type"] == "move"));
    assert!(
        !pending_move,
        "idle move must not leave a move item in the inbox: {inbox}"
    );

    // Cross-project move to another project root: subpath omitted, immediately.
    let session = server.create(&server.proj.clone());
    let id = session["id"].as_str().unwrap();
    let (status, body) = call(
        &server.base,
        "POST",
        &format!("/api/session/{id}/move"),
        Some(&serde_json::json!({"directory": realpath(&other)}).to_string()),
        &server.proj,
        &server.password,
    );
    assert_eq!(status, 204, "cross-project move failed: {body}");
    let (status, body) = server.get(id);
    assert_eq!(status, 200, "get after cross-project move failed: {body}");
    assert_eq!(body["data"]["location"]["directory"], realpath(&other));
    assert_eq!(
        subpath(&body["data"]),
        None,
        "a project-root session must omit subpath immediately after the move"
    );
}

/// Defect 2a: message IDs repeated inside one import payload conflict (409),
/// and no destination session row is created.
#[test]
fn import_with_duplicate_message_ids_conflicts() {
    let (server, _proj, _other) = setup();
    let session = server.create(&server.proj.clone());
    let id = session["id"].as_str().unwrap().to_string();
    let exported = server.export_with_message(&id);
    let (status, _) = call(
        &server.base,
        "DELETE",
        &format!("/api/session/{id}"),
        None,
        &server.proj,
        &server.password,
    );
    assert_eq!(status, 204);
    assert_eq!(server.get(&id).0, 404, "deleted session must be gone");

    let mut payload = exported;
    let first = payload["messages"][0].clone();
    payload["messages"].as_array_mut().unwrap().push(first);
    let (status, body) = call(
        &server.base,
        "POST",
        "/api/experimental/session/import",
        Some(&payload.to_string()),
        &server.proj,
        &server.password,
    );
    assert_eq!(
        status, 409,
        "duplicate message IDs must conflict, got {status}: {body}"
    );
    assert_eq!(body["_tag"], "ConflictError");
    assert_eq!(
        body["message"],
        format!("Session messages already exist: {id}")
    );
    assert_eq!(server.get(&id).0, 404, "no session row may be created");
}

/// Defect 2b: a message ID already taken by a live session conflicts (409)
/// when imported under a fresh session ID; no session row is created.
#[test]
fn import_with_taken_message_id_conflicts() {
    let (server, _proj, _other) = setup();
    let owner = server.create(&server.proj.clone());
    let owner_id = owner["id"].as_str().unwrap().to_string();
    let exported = server.export_with_message(&owner_id);

    let donor = server.create(&server.proj.clone());
    let donor_id = donor["id"].as_str().unwrap().to_string();
    let (status, _) = call(
        &server.base,
        "DELETE",
        &format!("/api/session/{donor_id}"),
        None,
        &server.proj,
        &server.password,
    );
    assert_eq!(status, 204);

    let mut payload = exported;
    payload["info"]["id"] = Value::String(donor_id.clone());
    let (status, body) = call(
        &server.base,
        "POST",
        "/api/experimental/session/import",
        Some(&payload.to_string()),
        &server.proj,
        &server.password,
    );
    assert_eq!(
        status, 409,
        "taken message IDs must conflict, got {status}: {body}"
    );
    assert_eq!(body["_tag"], "ConflictError");
    assert_eq!(
        body["message"],
        format!("Session messages already exist: {donor_id}")
    );
    assert_eq!(
        server.get(&donor_id).0,
        404,
        "no session row may be created"
    );
    // The owner session is untouched.
    assert_eq!(server.get(&owner_id).0, 200);
}
