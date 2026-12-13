//! Process-kill restart recovery: a server killed (SIGKILL) mid-subagent, then
//! restarted on the same home/database, resumes the child and delivers its
//! report to the parent exactly once. This is the OS-process counterpart of
//! `oc-core`'s in-process fresh-Engine test
//! (`a_child_blocked_on_a_live_provider_is_resumed_by_a_fresh_engine`): here the
//! stub provider is a real HTTP server, the parent/child sessions run in a
//! spawned `opencode-rs serve --service` process (the mode that owns restart
//! continuity, as upstream), and the restart crosses a real process boundary
//! (SQLite WAL recovery + the boot sweep).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const PASSWORD: &str = "pw-restart-test";

fn service_password(home: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(home.join("config/opencode/service.json")).ok()?;
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()?
        .get("password")?
        .as_str()
        .map(str::to_string)
}

fn base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = u32::from_be_bytes([0, b[0], b[1], b[2]]);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn auth_header(password: &str) -> String {
    format!(
        "Basic {}",
        base64(format!("opencode:{password}").as_bytes())
    )
}

/// Minimal HTTP/1.1 client for the loopback test server (chunked-aware).
fn http_request(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&str>,
    directory: &str,
    password: &str,
) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect test server");
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: {}\r\nx-opencode-directory: {directory}\r\nAccept: application/json\r\nConnection: close\r\n",
        auth_header(password)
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
    let status: u16 = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|x| x.1)
        .unwrap_or("")
        .to_string();
    (status, dechunk(&text, body))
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
        rest = &rest[end.min(rest.len())..];
        rest = rest.strip_prefix("\r\n").unwrap_or(rest);
    }
    out
}

/// Scripted OpenAI-compatible stub, routed exactly like the `oc-core` recovery
/// test: title requests answered inline, the first child request blocks until
/// released (the kill window), later child attempts complete.
fn stub_provider(release_child: Arc<AtomicBool>, child_hits: Arc<AtomicUsize>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut conn) = stream else { continue };
            let release_child = release_child.clone();
            let child_hits = child_hits.clone();
            std::thread::spawn(move || {
                let _ = conn.set_read_timeout(Some(Duration::from_secs(180)));
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                let mut body_at = None;
                let mut need = 0usize;
                loop {
                    match conn.read(&mut tmp) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            if body_at.is_none()
                                && let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                                need = head
                                    .lines()
                                    .find_map(|l| {
                                        l.strip_prefix("content-length:")
                                            .and_then(|v| v.trim().parse().ok())
                                    })
                                    .unwrap_or(0);
                                body_at = Some(p + 4);
                                if head.contains("expect: 100-continue") {
                                    let _ = conn.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
                                }
                            }
                            if let Some(at) = body_at
                                && buf.len() >= at + need
                            {
                                break;
                            }
                        }
                    }
                }
                let at = body_at.unwrap_or(buf.len());
                let req_body = String::from_utf8_lossy(&buf[at..]).into_owned();
                let has_tool_role = req_body.contains("\"role\":\"tool\"")
                    || req_body.contains("\"role\": \"tool\"");
                let chunk = |delta: serde_json::Value, finish: Option<&str>| -> String {
                    format!(
                        "data: {}\n\n",
                        serde_json::json!({"id":"chatcmpl-stub","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":delta,"finish_reason":finish}]})
                    )
                };
                let sse = |parts: Vec<String>| -> String {
                    let mut out = String::new();
                    for p in parts {
                        out.push_str(&p);
                    }
                    out.push_str("data: [DONE]\n\n");
                    out
                };
                let parsed: serde_json::Value =
                    serde_json::from_str(&req_body).unwrap_or(serde_json::Value::Null);
                let user_texts: Vec<String> = parsed
                    .get("messages")
                    .and_then(|m| m.as_array())
                    .map(|ms| {
                        ms.iter()
                            .filter(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
                            .filter_map(|m| match m.get("content") {
                                Some(serde_json::Value::String(s)) => Some(s.clone()),
                                Some(serde_json::Value::Array(parts)) => Some(
                                    parts
                                        .iter()
                                        .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                                        .collect::<Vec<_>>()
                                        .join("\n"),
                                ),
                                _ => None,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let is_child = user_texts.iter().any(|t| t.ends_with("\ndo it")) && !has_tool_role;
                let payload: String = if req_body.contains("name conversations") {
                    sse(vec![
                        chunk(
                            serde_json::json!({"role":"assistant","content":"Title"}),
                            None,
                        ),
                        chunk(serde_json::json!({}), Some("stop")),
                    ])
                } else if is_child {
                    let hit = child_hits.fetch_add(1, Ordering::SeqCst) + 1;
                    if hit == 1 {
                        let deadline = Instant::now() + Duration::from_secs(120);
                        while !release_child.load(Ordering::SeqCst) && Instant::now() < deadline {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                    sse(vec![
                        chunk(
                            serde_json::json!({"role":"assistant","content":"child done"}),
                            None,
                        ),
                        chunk(serde_json::json!({}), Some("stop")),
                    ])
                } else if has_tool_role {
                    sse(vec![
                        chunk(
                            serde_json::json!({"role":"assistant","content":"parent done"}),
                            None,
                        ),
                        chunk(serde_json::json!({}), Some("stop")),
                    ])
                } else {
                    sse(vec![
                        chunk(
                            serde_json::json!({"role":"assistant","tool_calls":[{"index":0,"id":"call_stub_0","type":"function","function":{"name":"subagent","arguments":serde_json::json!({"agent":"explore","description":"probe task","prompt":"do it"}).to_string()}}]}),
                            None,
                        ),
                        chunk(serde_json::json!({}), Some("tool_calls")),
                    ])
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\n\r\n{payload}"
                );
                let _ = conn.write_all(resp.as_bytes());
                let _ = conn.flush();
            });
        }
    });
    origin
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn spawn_server(home: &std::path::Path, work: &std::path::Path, port: u16) -> Child {
    let bun_dir = [home.join("unused")]
        .into_iter()
        .chain(
            std::env::var("PATH")
                .unwrap_or_default()
                .split(':')
                .map(std::path::PathBuf::from),
        )
        .find(|d| d.join("bun").is_file())
        .unwrap_or_else(|| std::path::PathBuf::from("/opt/homebrew/bin"));
    let path = format!("{}:/usr/local/bin:/usr/bin:/bin", bun_dir.display());
    Command::new(env!("CARGO_BIN_EXE_opencode-rs"))
        .args([
            "serve",
            "--service",
            "--hostname",
            "127.0.0.1",
            "--port",
            &port.to_string(),
        ])
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("OPENCODE_PASSWORD", PASSWORD)
        .env("OPENCODE_DISABLE_MODELS_FETCH", "1")
        .env("PATH", path)
        .env_remove("OPENCODE_SERVER_PASSWORD")
        .env_remove("OPENCODE_FLAGS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .current_dir(work)
        .spawn()
        .expect("spawn opencode-rs serve")
}

/// Service mode persists its own generated password (`service.json`), ignoring
/// the env password; discover it there and return it for later calls.
fn wait_ready(port: u16, directory: &str, home: &std::path::Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(password) = service_password(home)
            && let Ok((200, _)) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                http_request(port, "GET", "/api/info", None, directory, &password)
            }))
        {
            return password;
        }
        assert!(Instant::now() < deadline, "server never became ready");
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[test]
fn kill_mid_subagent_restarts_and_reports_exactly_once() {
    let release_child = Arc::new(AtomicBool::new(false));
    let child_hits = Arc::new(AtomicUsize::new(0));
    let origin = stub_provider(release_child.clone(), child_hits.clone());

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    for sub in ["config", "data", "state", "cache"] {
        std::fs::create_dir_all(home.join(sub)).unwrap();
    }
    std::fs::write(
        work.join("opencode.json"),
        serde_json::json!({
            "provider": {"probe": {"npm": "@ai-sdk/openai-compatible", "options": {"baseURL": format!("{origin}/v1"), "apiKey": "sk-test"}, "models": {"m": {"id": "m", "name": "Probe Model"}}}},
            "model": "probe/m"
        })
        .to_string(),
    )
    .unwrap();
    let work_dir = work.to_string_lossy().into_owned();
    let port = free_port();

    // --- Server A: parent launches the subagent, the child blocks mid-stream.
    let mut server = spawn_server(&home, &work, port);
    let password = wait_ready(port, &work_dir, &home);
    let (status, body) = http_request(
        port,
        "POST",
        "/api/session",
        Some(r#"{"model":{"providerID":"probe","id":"m"}}"#),
        &work_dir,
        &password,
    );
    assert_eq!(status, 200, "session create: {body}");
    let created: serde_json::Value = serde_json::from_str(&body).unwrap();
    let session_id = created
        .get("data")
        .and_then(|d| d.get("id"))
        .and_then(|i| i.as_str())
        .expect("session id")
        .to_string();

    let prompt_port = port;
    let prompt_dir = work_dir.clone();
    let prompt_id = session_id.clone();
    let prompt_password = password.clone();
    let prompt_thread = std::thread::spawn(move || {
        // The prompt call stays open while the child runs; the kill ends it.
        let _ = http_request(
            prompt_port,
            "POST",
            &format!("/api/session/{prompt_id}/prompt"),
            Some(r#"{"text":"start task"}"#),
            &prompt_dir,
            &prompt_password,
        );
    });

    let deadline = Instant::now() + Duration::from_secs(60);
    while child_hits.load(Ordering::SeqCst) < 1 {
        assert!(
            Instant::now() < deadline,
            "child never reached the provider"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // --- SIGKILL mid-child, then restart on the same home/database.
    server.kill().expect("kill server A");
    let _ = server.wait();
    release_child.store(true, Ordering::SeqCst);

    let mut server = spawn_server(&home, &work, port);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let password = wait_ready(port, &work_dir, &home);
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            let (status, body) = http_request(
                port,
                "GET",
                &format!("/api/session/{session_id}/message"),
                None,
                &work_dir,
                &password,
            );
            assert_eq!(status, 200, "list messages: {body}");
            let child_count = body.matches("child done").count();
            let parent_done = body.contains("parent done");
            if child_count >= 1 && parent_done {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "parent never completed after restart (child reports: {child_count}, parent done: {parent_done})"
            );
            std::thread::sleep(Duration::from_millis(500));
        }
        // Settle: the report must land exactly once, never duplicated.
        std::thread::sleep(Duration::from_secs(3));
        let (_, body) = http_request(
            port,
            "GET",
            &format!("/api/session/{session_id}/message"),
            None,
            &work_dir,
            &password,
        );
        assert_eq!(
            body.matches("child done").count(),
            1,
            "subagent report must appear exactly once: {body}"
        );
        assert!(body.contains("parent done"), "parent completed: {body}");
    }));
    let _ = server.kill();
    let _ = server.wait();
    let _ = prompt_thread.join();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
