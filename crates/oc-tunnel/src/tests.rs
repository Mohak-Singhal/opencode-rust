//! End-to-end tests against the fake relay (127.0.0.1 only).
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::fake::{FakeRelay, Options};
use crate::{Client, ClientOptions, Event, Routes, Storage};

mod more;
mod more2;
const ROUTE: &str = "0123456789abcdef";

/// A local HTTP/1.1 target that answers `<method> <path> <body length>` and closes.
async fn target() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut data = Vec::new();
                let mut buffer = [0u8; 4096];
                let (head, body_len) = loop {
                    let n = socket.read(&mut buffer).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    data.extend_from_slice(&buffer[..n]);
                    if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&data[..i]).to_string();
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        while data.len() < i + 4 + len {
                            let n = socket.read(&mut buffer).await.unwrap_or(0);
                            if n == 0 {
                                break;
                            }
                            data.extend_from_slice(&buffer[..n]);
                        }
                        break (head, data.len() - i - 4);
                    }
                };
                let line = head.lines().next().unwrap_or("").to_string();
                let size: usize = line
                    .split(' ')
                    .nth(1)
                    .and_then(|p| p.strip_prefix("/big/"))
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                let body = if size > 0 {
                    "z".repeat(size)
                } else {
                    format!("{line} {body_len}")
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    addr.to_string()
}

/// An HTTPS request through the relay's public listener, trusting only the fake CA.
async fn public_request(
    relay: &FakeRelay,
    sni: &str,
    path: &str,
    body: &[u8],
) -> Result<Vec<u8>, String> {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(relay.ca_pem().as_bytes()) {
        roots.add(cert.unwrap()).unwrap();
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let tcp = tokio::net::TcpStream::connect(relay.public)
        .await
        .map_err(|e| e.to_string())?;
    let name = rustls::pki_types::ServerName::try_from(sni.to_string()).unwrap();
    let mut tls = connector
        .connect(name, tcp)
        .await
        .map_err(|e| e.to_string())?;
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {sni}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    tls.write_all(request.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    tls.write_all(body).await.map_err(|e| e.to_string())?;
    // TLS records rustls has accepted but not yet written to the socket (Windows socket buffers are small) go out only
    // on a flush; without one a large request never completes and the response never comes.
    tls.flush().await.map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    match tls.read_to_end(&mut out).await {
        Ok(_) => Ok(out),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && !out.is_empty() => Ok(out),
        Err(e) => Err(e.to_string()),
    }
}

/// Runs one step of a test, failing it by name when it does not finish within a minute.
async fn step<T>(name: &str, f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), f)
        .await
        .unwrap_or_else(|_| panic!("{name} did not finish within 60 s"))
}

type Recorded = Arc<Mutex<Vec<Event>>>;

fn recorder() -> (Recorded, Arc<dyn Fn(Event) + Send + Sync>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    (events, Arc::new(move |e| sink.lock().push(e)))
}

fn routes(target: &str) -> Routes {
    crate::routes::routes([(ROUTE, target)])
}

/// A client that reads no proxy variables (tests never depend on the environment they run in), with short API retry
/// delays.
fn test_client(relay: &FakeRelay, storage: Storage) -> Client {
    client_with(relay, storage, &[])
}

fn client_with(relay: &FakeRelay, storage: Storage, env: &[(&str, &str)]) -> Client {
    let options = ClientOptions {
        proxy: None,
        env: Some(crate::proxy::env_of(env)),
    };
    let mut client = Client::with_options(relay.api.clone(), storage, options).unwrap();
    client.set_retry_scale(0.01);
    client
}

async fn wait_for(events: &Recorded, f: impl Fn(&Event) -> bool) {
    for _ in 0..200 {
        if events.lock().iter().any(&f) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("event not seen: {:?}", events.lock());
}

/// Waits until the relay has seen a client message matching `f`.
async fn wait_log(relay: &FakeRelay, f: impl Fn(&Value) -> bool) {
    for _ in 0..200 {
        if from_client(&relay.log()).iter().any(&f) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("message not seen: {:?}", from_client(&relay.log()));
}

fn from_client(log: &[Value]) -> Vec<Value> {
    log.iter()
        .filter_map(|e| e.get("from_client").cloned())
        .collect()
}

// ---- proxies, retries, route options (0.6.1) -------------------------------------------------------------------
/// Request lines and headers a mock proxy received.
type ProxyLog = Arc<Mutex<Vec<(String, Vec<String>)>>>;

/// A local HTTP proxy that records each request it gets: `CONNECT` tunnels, and absolute-form requests forwarded one
/// at a time. It only connects to 127.0.0.1.
struct MockProxy {
    url: String,
    log: ProxyLog,
}

impl MockProxy {
    async fn start() -> MockProxy {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let log: ProxyLog = Arc::new(Mutex::new(Vec::new()));
        let record = log.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(proxy_connection(socket, record.clone()));
            }
        });
        MockProxy { url, log }
    }

    fn requests(&self) -> Vec<String> {
        self.log
            .lock()
            .iter()
            .map(|(line, _)| line.clone())
            .collect()
    }

    fn headers(&self, prefix: &str) -> Vec<Vec<String>> {
        self.log
            .lock()
            .iter()
            .filter(|(line, _)| line.starts_with(prefix))
            .map(|(_, h)| h.clone())
            .collect()
    }
}

async fn read_request_head(
    socket: &mut tokio::net::TcpStream,
    buffer: &mut Vec<u8>,
) -> Option<String> {
    loop {
        if let Some(i) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..i]).to_string();
            buffer.drain(..i + 4);
            return Some(head);
        }
        let mut chunk = [0u8; 4096];
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..n]);
    }
}

async fn proxy_connection(mut socket: tokio::net::TcpStream, log: ProxyLog) {
    let mut buffer = Vec::new();
    while let Some(head) = read_request_head(&mut socket, &mut buffer).await {
        let mut lines = head.split("\r\n").map(String::from);
        let line = lines.next().unwrap_or_default();
        let headers: Vec<String> = lines.collect();
        log.lock().push((line.clone(), headers.clone()));
        let mut parts = line.split(' ');
        let (method, target) = (
            parts.next().unwrap_or("").to_string(),
            parts.next().unwrap_or("").to_string(),
        );
        if method == "CONNECT" {
            let Some(port) = target.strip_prefix("127.0.0.1:") else {
                return;
            };
            let Ok(mut upstream) =
                tokio::net::TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap_or(0)))
                    .await
            else {
                let _ = socket.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
                return;
            };
            let _ = socket
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await;
            let _ = upstream.write_all(&buffer).await;
            let _ = tokio::io::copy_bidirectional(&mut socket, &mut upstream).await;
            return;
        }
        let Ok(url) = url::Url::parse(&target) else {
            return;
        };
        if url.host_str() != Some("127.0.0.1") {
            return;
        }
        let length = headers
            .iter()
            .find_map(|h| {
                h.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|v| v.trim().parse().unwrap_or(0))
            })
            .unwrap_or(0usize);
        while buffer.len() < length {
            let mut chunk = [0u8; 4096];
            match socket.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            }
        }
        let body: Vec<u8> = buffer.drain(..length).collect();
        let mut forwarded = format!(
            "{method} {} HTTP/1.1\r\n",
            &url[url::Position::BeforePath..]
        );
        for h in &headers {
            let name = h.split(':').next().unwrap_or("").to_ascii_lowercase();
            if !name.starts_with("proxy-") && name != "connection" {
                forwarded.push_str(&format!("{h}\r\n"));
            }
        }
        forwarded.push_str("Connection: close\r\n\r\n");
        let Ok(mut upstream) =
            tokio::net::TcpStream::connect(("127.0.0.1", url.port().unwrap_or(80))).await
        else {
            return;
        };
        let _ = upstream.write_all(forwarded.as_bytes()).await;
        let _ = upstream.write_all(&body).await;
        let mut response = Vec::new();
        let _ = upstream.read_to_end(&mut response).await;
        if socket.write_all(&response).await.is_err() {
            return;
        }
    }
}

fn api_host(relay: &FakeRelay) -> String {
    format!("127.0.0.1:{}", relay.api.port().unwrap())
}
