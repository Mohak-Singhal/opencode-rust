//! Local GitHub stand-in for the `release.rs` unit tests (`src/release/tests.rs`).
//!
//! Serves the slice of the GitHub releases API the upgrade path uses —
//! `GET …/releases/latest`, `GET …/releases/tags/<tag>` and asset downloads —
//! over a loopback TCP listener, and records requests so tests can assert on
//! hits and headers. Published releases carry one archive per supported
//! platform plus a `SHA256SUMS` asset, mirroring a real `opencode-rs` release.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Platforms a real release ships archives for.
const PLATFORMS: [&str; 4] = ["linux-x64", "linux-arm64", "darwin-arm64", "windows-x64"];

fn archive_name(tag: &str, platform: &str) -> String {
    let ext = if platform.starts_with("windows") {
        "zip"
    } else {
        "tar.gz"
    };
    format!("opencode-rs-{tag}-{platform}.{ext}")
}

fn binary_entry(tag: &str, platform: &str) -> String {
    let exe = if platform.starts_with("windows") {
        "opencode-rs.exe"
    } else {
        "opencode-rs"
    };
    format!("opencode-rs-{tag}-{platform}/{exe}")
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}

/// One release archive wrapping `binary` as its executable entry:
/// `opencode-rs-<tag>-<platform>/opencode-rs` in a tar.gz (`.zip` store on Windows).
pub fn archive(tag: &str, platform: &str, binary: &[u8]) -> Vec<u8> {
    let entry = binary_entry(tag, platform);
    if platform.starts_with("windows") {
        zip_store(&entry, binary)
    } else {
        tar_gz(&entry, binary)
    }
}

/// A stand-in `opencode-rs` executable: a shell script whose `--version` output is
/// `opencode-rs v<build> (opencode 2.4.6)`, the shape `release::sanity_check`
/// verifies. `extra` inserts one shell line before the echo (e.g. an
/// `exit 1` for a binary that must be refused).
pub fn fake_binary(build: &str, extra: Option<&str>) -> Vec<u8> {
    #[cfg(unix)]
    {
        let extra = extra.map(|line| format!("{line}\n")).unwrap_or_default();
        format!("#!/bin/sh\n{extra}echo \"opencode-rs v{build} (opencode 2.4.6)\"\n").into_bytes()
    }
    #[cfg(not(unix))]
    {
        let _ = extra;
        build.as_bytes().to_vec()
    }
}

fn tar_gz(name: &str, data: &[u8]) -> Vec<u8> {
    fn octal(field: &mut [u8], value: u64) {
        let text = format!("{value:0width$o}\0", width = field.len() - 1);
        field.copy_from_slice(text.as_bytes());
    }
    let (prefix, name) = match name.split_once('/') {
        Some((dir, file)) if name.len() > 100 && file.len() <= 100 => (dir, file),
        _ => ("", name),
    };
    let mut header = vec![0u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    octal(&mut header[100..108], 0o755); // mode
    octal(&mut header[108..116], 0); // uid
    octal(&mut header[116..124], 0); // gid
    octal(&mut header[124..136], data.len() as u64); // size
    octal(&mut header[136..148], 0); // mtime (fixed: reproducible bytes)
    header[156] = b'0'; // typeflag: regular file
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    if !prefix.is_empty() {
        header[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    }
    let checksum: u64 = header
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if (148..156).contains(&i) {
                b' ' as u64
            } else {
                *b as u64
            }
        })
        .sum();
    header[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());

    let mut tar = header;
    tar.extend_from_slice(data);
    tar.resize(tar.len() + (512 - data.len() % 512) % 512, 0);
    tar.extend_from_slice(&[0u8; 1024]); // end-of-archive blocks

    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&tar).unwrap();
    encoder.finish().unwrap()
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xed_b88320 & mask);
        }
    }
    !crc
}

/// A one-entry ZIP with a stored (uncompressed) entry, as produced for
/// Windows release archives.
fn zip_store(name: &str, data: &[u8]) -> Vec<u8> {
    let crc = crc32(data);
    let size = data.len() as u32;
    let mut out = Vec::new();
    out.extend(0x0403_4b50u32.to_le_bytes()); // local file header
    out.extend([20, 0, 0, 0]); // version needed, flags
    out.extend(0u16.to_le_bytes()); // method: stored
    out.extend([0; 4]); // mod time/date (fixed at zero)
    out.extend(crc.to_le_bytes());
    out.extend(size.to_le_bytes()); // compressed size
    out.extend(size.to_le_bytes()); // uncompressed size
    out.extend((name.len() as u16).to_le_bytes());
    out.extend(0u16.to_le_bytes()); // extra field length
    out.extend(name.as_bytes());
    out.extend(data);

    let central = out.len() as u32;
    out.extend(0x0201_4b50u32.to_le_bytes()); // central directory
    out.extend([20, 0, 20, 0, 0, 0]); // versions made by / needed, flags
    out.extend(0u16.to_le_bytes()); // method: stored
    out.extend([0; 4]); // mod time/date
    out.extend(crc.to_le_bytes());
    out.extend(size.to_le_bytes());
    out.extend(size.to_le_bytes());
    out.extend((name.len() as u16).to_le_bytes());
    out.extend([0; 12]); // extra, comment, disk, internal + external attributes
    out.extend(0u32.to_le_bytes()); // local header offset
    out.extend(name.as_bytes());
    let central_size = out.len() as u32 - central;

    out.extend(0x0605_4b50u32.to_le_bytes()); // end of central directory
    out.extend([0; 4]); // disk numbers
    out.extend(1u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(central_size.to_le_bytes());
    out.extend(central.to_le_bytes());
    out.extend(0u16.to_le_bytes()); // comment length
    out
}

/// What publishing a release does beyond the defaults.
#[derive(Clone, Copy, Default)]
pub struct Publish {
    /// This release is the one `…/releases/latest` returns.
    pub latest: bool,
    /// `SHA256SUMS` lists a wrong (all-zero) digest for the archives.
    pub bad_checksum: bool,
    /// `SHA256SUMS` is published with no entry lines at all.
    pub no_checksum_line: bool,
    /// No archive assets are published (only `SHA256SUMS`).
    pub no_archive: bool,
}

/// A canned HTTP response installed with [`MockGitHub::set`].
#[derive(Clone)]
pub struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    pub fn status(status: u16) -> Self {
        Reply {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn json(body: serde_json::Value) -> Self {
        Reply {
            status: 200,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: serde_json::to_vec(&body).unwrap_or_default(),
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }
}

struct Recorded {
    path: String,
    headers: Vec<(String, String)>,
}

struct Stored {
    json: Vec<u8>,
}

#[derive(Default)]
struct State {
    releases: HashMap<String, Stored>,
    downloads: HashMap<String, Vec<u8>>,
    latest: Option<String>,
    overrides: HashMap<String, Reply>,
    requests: Vec<Recorded>,
}

/// A loopback stand-in for `api.github.com/repos/sphinxid/opencode-rs`.
pub struct MockGitHub {
    /// API base: `http://127.0.0.1:<port>/repos/sphinxid/opencode-rs`.
    pub api: String,
    origin: String,
    state: Arc<Mutex<State>>,
}

impl MockGitHub {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let worker = Arc::clone(&state);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut conn) = stream else { continue };
                let state = Arc::clone(&worker);
                std::thread::spawn(move || handle(&mut conn, &state));
            }
        });
        MockGitHub {
            api: format!("{origin}/repos/sphinxid/opencode-rs"),
            origin,
            state,
        }
    }

    pub fn latest_path(&self) -> String {
        "/repos/sphinxid/opencode-rs/releases/latest".to_string()
    }

    /// Publishes release `tag` wrapping `binary` in each platform archive,
    /// plus a `SHA256SUMS` asset. Re-publishing a tag replaces it.
    pub fn publish(&self, tag: &str, binary: &[u8], opts: Publish) {
        let mut assets = Vec::new();
        let mut downloads: HashMap<String, Vec<u8>> = HashMap::new();
        let mut sums = String::new();
        for platform in PLATFORMS {
            if opts.no_archive {
                continue;
            }
            let name = archive_name(tag, platform);
            let bytes = archive(tag, platform, binary);
            let digest = sha256_hex(&bytes);
            let path = format!("/sphinxid/opencode-rs/releases/download/{tag}/{name}");
            downloads.insert(path.clone(), bytes);
            assets.push(serde_json::json!({
                "name": name,
                "browser_download_url": format!("{}{path}", self.origin),
                "digest": format!("sha256:{digest}"),
            }));
            if !opts.no_checksum_line {
                let shown = if opts.bad_checksum {
                    "0".repeat(64)
                } else {
                    digest
                };
                sums.push_str(&format!("{shown}  {name}\n"));
            }
        }
        let sums_path = format!("/sphinxid/opencode-rs/releases/download/{tag}/SHA256SUMS");
        downloads.insert(sums_path.clone(), sums.as_bytes().to_vec());
        assets.push(serde_json::json!({
            "name": "SHA256SUMS",
            "browser_download_url": format!("{}{sums_path}", self.origin),
            "digest": format!("sha256:{}", sha256_hex(sums.as_bytes())),
        }));
        let body = serde_json::json!({
            "tag_name": tag,
            "html_url": format!("https://github.com/sphinxid/opencode-rs/releases/tag/{tag}"),
            "draft": false,
            "prerelease": false,
            "assets": assets,
        });
        let mut state = self.state.lock().unwrap();
        state.downloads.extend(downloads);
        state.releases.insert(
            tag.to_string(),
            Stored {
                json: serde_json::to_vec(&body).unwrap_or_default(),
            },
        );
        if opts.latest {
            state.latest = Some(tag.to_string());
        }
    }

    /// Forces `path` to answer with `reply` until replaced.
    pub fn set(&self, path: &str, reply: Reply) {
        self.state
            .lock()
            .unwrap()
            .overrides
            .insert(path.to_string(), reply);
    }

    /// How many requests `path` has received.
    pub fn hits(&self, path: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|r| r.path == path)
            .count()
    }

    /// Headers (lower-cased names) of the most recent request to `path`.
    pub fn headers(&self, path: &str) -> Vec<(String, String)> {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .rev()
            .find(|r| r.path == path)
            .map(|r| r.headers.clone())
            .unwrap_or_default()
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

fn handle(conn: &mut TcpStream, state: &Arc<Mutex<State>>) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let head_end = loop {
        match conn.read(&mut tmp) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break p;
                }
                if buf.len() > 64 * 1024 {
                    return;
                }
            }
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let _method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or("/");
    let path = target.split('?').next().unwrap_or(target).to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_lowercase(), value.trim().to_string()))
        })
        .collect();

    let (status, reply_headers, body) = {
        let mut state = state.lock().unwrap();
        state.requests.push(Recorded {
            path: path.clone(),
            headers,
        });
        if let Some(reply) = state.overrides.get(&path) {
            (reply.status, reply.headers.clone(), reply.body.clone())
        } else if path == "/repos/sphinxid/opencode-rs/releases/latest" {
            match state
                .latest
                .as_ref()
                .and_then(|tag| state.releases.get(tag))
            {
                Some(stored) => (200, json_headers(), stored.json.clone()),
                None => (404, json_headers(), not_found_body()),
            }
        } else if let Some(tag) = path.strip_prefix("/repos/sphinxid/opencode-rs/releases/tags/") {
            match state.releases.get(tag) {
                Some(stored) => (200, json_headers(), stored.json.clone()),
                None => (404, json_headers(), not_found_body()),
            }
        } else if let Some(bytes) = state.downloads.get(&path) {
            (
                200,
                vec![(
                    "content-type".to_string(),
                    "application/octet-stream".to_string(),
                )],
                bytes.clone(),
            )
        } else {
            (404, json_headers(), not_found_body())
        }
    };

    let mut response = format!(
        "HTTP/1.1 {} {}\r\ncontent-length: {}\r\nconnection: close\r\n",
        status,
        reason(status),
        body.len()
    )
    .into_bytes();
    for (name, value) in &reply_headers {
        response.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    response.extend_from_slice(b"\r\n");
    response.extend_from_slice(&body);
    let _ = conn.write_all(&response);
}

fn json_headers() -> Vec<(String, String)> {
    vec![("content-type".to_string(), "application/json".to_string())]
}

fn not_found_body() -> Vec<u8> {
    br#"{"message":"Not Found"}"#.to_vec()
}
