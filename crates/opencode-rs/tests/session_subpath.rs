//! Session `subpath` through the real macOS API: create (root / trailing slash / symlink / nested / sibling),
//! move (including into a different project), and export/import round trips. `/var` is a symlink to
//! `/private/var` on macOS, so a session created with an explicit `/var/...` location must still store the
//! physical `/private/var/...` path and a *relative* subpath — never `..` traversal or an absolute path.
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

/// One HTTP/1.1 request; returns `(status, body)` with chunked bodies decoded.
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

fn server_home(root: &Path) -> Vec<(&'static str, String)> {
    vec![
        ("HOME", root.display().to_string()),
        ("XDG_CONFIG_HOME", root.join("config").display().to_string()),
        ("XDG_DATA_HOME", root.join("data").display().to_string()),
        ("XDG_STATE_HOME", root.join("state").display().to_string()),
        ("XDG_CACHE_HOME", root.join("cache").display().to_string()),
        ("OPENCODE_TEST_HOME", root.display().to_string()),
    ]
}

/// Starts a plain `opencode-rs serve` in `directory` with an isolated home, returning it once `/api/info` answers.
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
    for (key, value) in server_home(root) {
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

/// A directory `project::resolve_and_persist` treats as its own project root.
fn project_dir(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(path)
        .status()
        .expect("git init");
    assert!(status.success(), "git init failed in {}", path.display());
}

fn create_session(base: &str, password: &str, directory: &Path) -> Value {
    let (status, body) = call(
        base,
        "POST",
        "/api/session",
        Some("{}"),
        &directory.display().to_string(),
        password,
    );
    assert_eq!(status, 200, "session create failed: {body}");
    body["data"].clone()
}

/// The `subpath` a body carries: `None` when the field is absent or null (never `""`).
fn subpath(body: &Value) -> Option<&str> {
    body.get("subpath").and_then(Value::as_str)
}

/// Every subpath the API returns must be relative: no `..` traversal and never absolute.
fn assert_relative(label: &str, subpath: Option<&str>) {
    if let Some(path) = subpath {
        assert!(
            !path.starts_with('/'),
            "{label}: subpath leaked an absolute path: {path:?}"
        );
        assert!(
            !path.split('/').any(|part| part == ".."),
            "{label}: subpath traversed with `..`: {path:?}"
        );
    }
}

#[test]
fn session_subpaths_are_physical_and_relative() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let proj = root.join("proj");
    let sub = proj.join("sub");
    let link = root.join("proj-link");
    let proj2 = root.join("proj2");
    let other = root.join("other");
    project_dir(&proj);
    std::fs::create_dir_all(&sub).unwrap();
    std::os::unix::fs::symlink(&proj, &link).unwrap();
    project_dir(&proj2);
    project_dir(&other);
    std::fs::create_dir_all(other.join("deep")).unwrap();

    let (mut child, base, password) = spawn_server(root, root);

    // 1. Root: the physical path, and no subpath at all (not an empty string).
    let at_root = create_session(&base, &password, &proj);
    assert_eq!(at_root["location"]["directory"], realpath(&proj));
    assert_eq!(subpath(&at_root), None, "root session carries a subpath");

    // 2. A trailing slash must resolve to the same root.
    let trailing = root.join("proj/");
    let at_trailing = create_session(&base, &password, &trailing);
    assert_eq!(at_trailing["location"]["directory"], realpath(&proj));
    assert_eq!(subpath(&at_trailing), None);

    // 3. A symlinked root resolves to the target, still with no subpath.
    let at_link = create_session(&base, &password, &link);
    assert_eq!(at_link["location"]["directory"], realpath(&proj));
    assert_eq!(subpath(&at_link), None);

    // 4. Nested: the relative path inside the project.
    let at_sub = create_session(&base, &password, &sub);
    assert_eq!(at_sub["location"]["directory"], realpath(&sub));
    assert_eq!(subpath(&at_sub), Some("sub"));
    assert_relative("nested", subpath(&at_sub));

    // 5. A sibling project (shared prefix `proj`) is not a descendant of `proj`.
    let at_sibling = create_session(&base, &password, &proj2);
    assert_eq!(at_sibling["location"]["directory"], realpath(&proj2));
    assert_eq!(subpath(&at_sibling), None, "proj2 is its own project root");

    // 6. Nested inside the sibling project stays relative to *that* project.
    std::fs::create_dir_all(proj2.join("sub")).unwrap();
    let at_sibling_sub = create_session(&base, &password, &proj2.join("sub"));
    assert_eq!(subpath(&at_sibling_sub), Some("sub"));
    assert_relative("sibling nested", subpath(&at_sibling_sub));

    // 7. Move inside the same project: an idle session applies the move before the response returns.
    let moved = call(
        &base,
        "POST",
        &format!("/api/session/{}/move", at_root["id"].as_str().unwrap()),
        Some(&serde_json::json!({ "directory": realpath(&sub) }).to_string()),
        &realpath(&proj),
        &password,
    );
    assert_eq!(moved.0, 204, "move failed: {}", moved.1);
    let after = call(
        &base,
        "GET",
        &format!("/api/session/{}", at_root["id"].as_str().unwrap()),
        None,
        &realpath(&proj),
        &password,
    );
    assert_eq!(after.0, 200, "get after move failed: {}", after.1);
    assert_eq!(after.1["data"]["location"]["directory"], realpath(&sub));
    assert_eq!(subpath(&after.1["data"]), Some("sub"));
    assert_relative("move same project", subpath(&after.1["data"]));
    let inbox = call(
        &base,
        "GET",
        &format!("/api/session/{}/inbox", at_root["id"].as_str().unwrap()),
        None,
        &realpath(&proj),
        &password,
    );
    assert_eq!(inbox.0, 200, "inbox failed: {}", inbox.1);
    assert!(
        !inbox.1["data"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["type"] == "move")),
        "an idle move must not leave a move item in the inbox: {}",
        inbox.1
    );

    // 8. Move into a different project: its own relative path, never a `..` traversal.
    let crossed = call(
        &base,
        "POST",
        &format!("/api/session/{}/move", at_sibling["id"].as_str().unwrap()),
        Some(&serde_json::json!({ "directory": realpath(&other.join("deep")) }).to_string()),
        &realpath(&proj2),
        &password,
    );
    assert_eq!(crossed.0, 204, "cross-project move failed: {}", crossed.1);
    let after = call(
        &base,
        "GET",
        &format!("/api/session/{}", at_sibling["id"].as_str().unwrap()),
        None,
        &realpath(&proj2),
        &password,
    );
    assert_eq!(
        after.0, 200,
        "get after cross-project move failed: {}",
        after.1
    );
    assert_eq!(
        after.1["data"]["location"]["directory"],
        realpath(&other.join("deep"))
    );
    assert_eq!(subpath(&after.1["data"]), Some("deep"));
    assert_relative("cross-project move", subpath(&after.1["data"]));
    let inbox = call(
        &base,
        "GET",
        &format!("/api/session/{}/inbox", at_sibling["id"].as_str().unwrap()),
        None,
        &realpath(&proj2),
        &password,
    );
    assert_eq!(inbox.0, 200, "inbox failed: {}", inbox.1);
    assert!(
        !inbox.1["data"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["type"] == "move")),
        "an idle cross-project move must not leave a move item in the inbox: {}",
        inbox.1
    );

    // 9. Export/import round trip of the nested session keeps the relative subpath.
    let id = at_sub["id"].as_str().unwrap();
    let exported = call(
        &base,
        "GET",
        &format!("/api/experimental/session/{id}/export"),
        None,
        &realpath(&sub),
        &password,
    );
    assert_eq!(exported.0, 200, "export failed: {}", exported.1);
    let deleted = call(
        &base,
        "DELETE",
        &format!("/api/session/{id}"),
        None,
        &realpath(&sub),
        &password,
    );
    assert_eq!(deleted.0, 204, "delete failed: {}", deleted.1);
    let imported = call(
        &base,
        "POST",
        "/api/experimental/session/import",
        Some(&exported.1["data"].to_string()),
        &realpath(&sub),
        &password,
    );
    assert_eq!(imported.0, 200, "import failed: {}", imported.1);
    let imported = imported.1["data"].clone();
    assert_eq!(imported["location"]["directory"], realpath(&sub));
    assert_eq!(subpath(&imported), Some("sub"));
    assert_relative("import", subpath(&imported));

    // 10. Importing the root session (exported at case 2) keeps the subpath omitted.
    let root_id = at_trailing["id"].as_str().unwrap();
    let exported_root = call(
        &base,
        "GET",
        &format!("/api/experimental/session/{root_id}/export"),
        None,
        &realpath(&proj),
        &password,
    );
    assert_eq!(
        exported_root.0, 200,
        "root export failed: {}",
        exported_root.1
    );
    let deleted = call(
        &base,
        "DELETE",
        &format!("/api/session/{root_id}"),
        None,
        &realpath(&proj),
        &password,
    );
    assert_eq!(deleted.0, 204, "root delete failed: {}", deleted.1);
    let imported_root = call(
        &base,
        "POST",
        "/api/experimental/session/import",
        Some(&exported_root.1["data"].to_string()),
        &realpath(&proj),
        &password,
    );
    assert_eq!(
        imported_root.0, 200,
        "root import failed: {}",
        imported_root.1
    );
    assert_eq!(subpath(&imported_root.1["data"]), None);
    assert_eq!(
        imported_root.1["data"]["location"]["directory"],
        realpath(&proj)
    );

    let _ = child.kill();
    let _ = child.wait();
}
