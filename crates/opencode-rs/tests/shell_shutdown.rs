//! Server teardown must stop background shell commands: a real `opencode-rs serve` process runs a nested command through
//! `POST /api/shell`, then shuts down (SIGTERM or stdio EOF), and both the command and its child must be gone.
//!
//! Unix only: the assertions signal the server with `libc::kill` and check descendant PIDs with signal 0. The
//! Windows teardown path (Job Object / `taskkill /T /F`) has no equivalent runtime test yet, so the whole target
//! is compiled out on Windows rather than failing to build there.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine;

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
        .map(|(_, body)| dechunk(&text, body.to_string()))
        .unwrap_or_default();
    (status, body)
}

fn read_pid(path: &std::path::Path) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "command never wrote its pid");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn pid_alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks whether the process exists.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    // A killed descendant may briefly remain as a zombie reparented to
    // init. It is no longer running, even though signal 0 still sees it.
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status"))
        && status
            .lines()
            .any(|line| line.starts_with("State:") && line.contains('Z'))
    {
        return false;
    }
    true
}

fn wait_exit(child: &mut Child) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "server did not exit after shutdown"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn start_command(base: &str, password: &str, directory: &std::path::Path, command: &str) {
    let body = serde_json::json!({
        "command": command,
        "cwd": directory.display().to_string(),
    })
    .to_string();
    let (status, body) = request(
        base,
        "POST",
        "/api/shell",
        Some(&body),
        &directory.display().to_string(),
        password,
    );
    assert_eq!(status, 200, "shell create failed: {body}");
}

fn server_home(root: &std::path::Path) -> Vec<(&'static str, String)> {
    vec![
        ("HOME", root.display().to_string()),
        ("XDG_CONFIG_HOME", root.join("config").display().to_string()),
        ("XDG_DATA_HOME", root.join("data").display().to_string()),
        ("XDG_STATE_HOME", root.join("state").display().to_string()),
        ("XDG_CACHE_HOME", root.join("cache").display().to_string()),
        ("OPENCODE_TEST_HOME", root.display().to_string()),
    ]
}

fn spawn_service(root: &std::path::Path, directory: &std::path::Path) -> (Child, String, String) {
    let port = free_port();
    let base = format!("http://127.0.0.1:{port}");
    let log_path = root.join("service.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_opencode-rs"));
    command
        .args([
            "serve",
            "--service",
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
    let service = root.join("config/opencode/service.json");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut ready: Option<String> = None;
    while ready.is_none() && Instant::now() < deadline {
        let password = std::fs::read_to_string(&service)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|json| json.get("password")?.as_str().map(str::to_string));
        if let Some(password) = password {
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
        // Never leak the server the test started when it did not come up.
        None => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("service never became ready");
        }
    }
}

fn spawn_default(root: &std::path::Path, directory: &std::path::Path) -> (Child, String, String) {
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
        // Never leak the server the test started when it did not come up.
        None => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("server never became ready");
        }
    }
}

#[test]
fn sigterm_stops_a_nested_shell_command() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("project");
    std::fs::create_dir_all(&directory).unwrap();
    let (mut child, base, password) = spawn_default(root.path(), &directory);
    let pid_file = root.path().join("pid");
    let child_file = root.path().join("child-pid");
    start_command(
        &base,
        &password,
        &directory,
        &format!(
            "sleep 30 & echo $! > {}; echo $$ > {}; wait",
            child_file.display(),
            pid_file.display()
        ),
    );
    let pid = read_pid(&pid_file);
    let nested = read_pid(&child_file);
    assert!(pid_alive(pid) && pid_alive(nested));

    // SAFETY: the child is the server process this test started.
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    let _ = wait_exit(&mut child);
    assert!(!pid_alive(pid), "shell command survived server shutdown");
    assert!(
        !pid_alive(nested),
        "nested shell command survived server shutdown"
    );
}

#[test]
fn managed_service_sigterm_stops_a_shell_command() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("project");
    std::fs::create_dir_all(&directory).unwrap();
    let (mut child, base, password) = spawn_service(root.path(), &directory);
    let pid_file = root.path().join("pid");
    start_command(
        &base,
        &password,
        &directory,
        &format!("echo $$ > {}; exec sleep 30", pid_file.display()),
    );
    let pid = read_pid(&pid_file);
    assert!(pid_alive(pid));
    // SAFETY: the child is the managed service this test started.
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    let _ = wait_exit(&mut child);
    assert!(!pid_alive(pid), "shell command survived service shutdown");
}

#[test]
fn stdio_eof_stops_a_shell_command() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("project");
    std::fs::create_dir_all(&directory).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_opencode-rs"));
    command
        .args(["serve", "--stdio"])
        .current_dir(&directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("OPENCODE_PASSWORD", "p6b-stdio-password");
    for (key, value) in server_home(root.path()) {
        command.env(key, value);
    }
    let mut child = command.spawn().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while stdout.read(&mut byte).unwrap() == 1 {
        if byte[0] == b'\n' {
            break;
        }
        line.push(byte[0]);
    }
    let first: serde_json::Value = serde_json::from_slice(&line).unwrap();
    let base = first["url"].as_str().unwrap().to_string();

    let pid_file = root.path().join("pid");
    let pid_text = pid_file.display().to_string();
    let body = serde_json::json!({
        "command": format!("echo $$ > {pid_text}; exec sleep 30"),
        "cwd": directory.display().to_string(),
    })
    .to_string();
    let (status, response) = request(
        &base,
        "POST",
        "/api/shell",
        Some(&body),
        &directory.display().to_string(),
        "p6b-stdio-password",
    );
    assert_eq!(status, 200, "shell create failed: {response}");
    let pid = read_pid(&pid_file);
    assert!(pid_alive(pid));

    drop(child.stdin.take());
    let _ = wait_exit(&mut child);
    assert!(!pid_alive(pid), "shell command survived stdio shutdown");
}
