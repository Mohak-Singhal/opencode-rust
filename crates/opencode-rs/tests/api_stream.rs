//! `opencode api` streaming and broken-pipe behaviour (matrix: "`opencode api` streams
//! response chunks and handles a broken pipe"), proven against the built `opencode-rs` binary and a
//! stub HTTP server: chunked bodies stream to stdout verbatim, a closed stdout ends the
//! command with exit 0 (no panic, no signal death), and a non-2xx answer exits 1 after
//! streaming its body.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const STREAM_BODY: &str = "chunk-one|chunk-two|chunk-three|";
const BIG_EACH: usize = 16 * 1024;
const BIG_CHUNKS: usize = 64; // 1 MiB total

fn stub_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut conn) = stream else { break };
            std::thread::spawn(move || {
                let _ = conn.set_read_timeout(Some(Duration::from_secs(10)));
                // Read the request head (all requests here are bodyless GETs).
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                loop {
                    match conn.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            head.extend_from_slice(&buf[..n]);
                            if head.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let request = String::from_utf8_lossy(&head);
                let path = request
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let mut respond = |status: &str, body: &[u8], ct: &str| -> std::io::Result<()> {
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    conn.write_all(head.as_bytes())?;
                    conn.write_all(body)
                };
                match path.as_str() {
                    "/api/info" => {
                        // The client's health call requires a JSON content type.
                        let _ = respond(
                            "200 OK",
                            br#"{"version":"2.4.6","id":"stub"}"#,
                            "application/json",
                        );
                    }
                    "/api/stream" => {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            STREAM_BODY.len()
                        );
                        if conn.write_all(head.as_bytes()).is_err() {
                            return;
                        }
                        for chunk in ["chunk-one|", "chunk-two|", "chunk-three|"] {
                            if conn.write_all(chunk.as_bytes()).is_err() {
                                return;
                            }
                            let _ = conn.flush();
                            std::thread::sleep(Duration::from_millis(80));
                        }
                    }
                    "/api/big" => {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            BIG_EACH * BIG_CHUNKS
                        );
                        if conn.write_all(head.as_bytes()).is_err() {
                            return;
                        }
                        let chunk = vec![b'x'; BIG_EACH];
                        for _ in 0..BIG_CHUNKS {
                            if conn.write_all(&chunk).is_err() {
                                return; // client went away mid-stream: stop quietly
                            }
                            let _ = conn.flush();
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                    "/api/fail" => {
                        let _ = respond("500 Internal Server Error", b"boom", "text/plain");
                    }
                    _ => {
                        let _ = respond("404 Not Found", b"nope", "text/plain");
                    }
                }
            });
        }
    });
    format!("http://{addr}")
}

fn spawn_api(server: &str, path: &str, home: &std::path::Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_opencode-rs"))
        .args(["api", "GET", path, "--server", server])
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env_remove("OPENCODE_PASSWORD")
        .env_remove("OPENCODE_SERVER_PASSWORD")
        .env_remove("OPENCODE_FLAGS")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(home)
        .spawn()
        .expect("spawn opencode-rs")
}

fn wait_child(mut child: Child) -> (std::process::ExitStatus, Vec<u8>, Vec<u8>) {
    // Guard against a wedged child hanging the suite forever.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match child.try_wait().unwrap() {
            Some(_) => break,
            None => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "opencode-rs did not exit within 30s"
                );
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut stdout)
        .unwrap();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_end(&mut stderr)
        .unwrap();
    (child.wait().unwrap(), stdout, stderr)
}

#[test]
fn api_streams_the_full_body_to_stdout_and_exits_zero() {
    let server = stub_server();
    let home = tempfile::tempdir().unwrap();
    let child = spawn_api(&server, "/api/stream", home.path());
    let (status, stdout, _stderr) = wait_child(child);
    assert!(status.success(), "exit: {status}");
    assert_eq!(
        String::from_utf8_lossy(&stdout),
        STREAM_BODY,
        "chunks must reach stdout verbatim, in order"
    );
}

#[test]
fn api_closing_stdout_early_exits_zero_without_a_panic() {
    let server = stub_server();
    let home = tempfile::tempdir().unwrap();
    let mut child = spawn_api(&server, "/api/big", home.path());
    let mut stdout = child.stdout.take().unwrap();
    // Read a little, then close our end: the child's next write hits a broken pipe.
    let mut first = [0u8; 64];
    stdout.read_exact(&mut first).unwrap();
    assert!(first.iter().all(|b| *b == b'x'));
    drop(stdout);

    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "opencode-rs kept running after its stdout closed"
                );
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    };
    assert_eq!(
        status.code(),
        Some(0),
        "broken pipe must be exit 0, not a panic (101) or signal death: {status}"
    );
}

#[test]
fn api_non_success_streams_the_body_then_exits_one() {
    let server = stub_server();
    let home = tempfile::tempdir().unwrap();
    let child = spawn_api(&server, "/api/fail", home.path());
    let (status, stdout, stderr) = wait_child(child);
    assert_eq!(status.code(), Some(1), "exit: {status}");
    assert_eq!(String::from_utf8_lossy(&stdout), "boom");
    assert!(
        String::from_utf8_lossy(&stderr).contains("HTTP 500"),
        "stderr should name the status: {}",
        String::from_utf8_lossy(&stderr)
    );
}
