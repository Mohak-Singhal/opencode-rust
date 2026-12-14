//! `debug paths`, `debug heap-dump`, `debug config` and `debug agents`, plus the node `path` joins the
//! heap dump path needs.

use oc_util::Global;
use serde_json::Value;

use super::{cwd, pretty};
use crate::cli::parse::Input;
use crate::client::{Client, Req};
use crate::connection::Args;
use crate::service::ServiceConfig;
use crate::term::{EOL, write_stderr, write_stdout};
use crate::{connection, service};

pub(super) fn debug_paths(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let db = global.database(oc_util::version::CHANNEL);
    let rows: Vec<(&str, String)> = vec![
        ("home", global.home.display().to_string()),
        ("data", global.data.display().to_string()),
        ("cache", global.cache.display().to_string()),
        ("config", global.config.display().to_string()),
        ("state", global.state.display().to_string()),
        ("tmp", global.tmp.display().to_string()),
        ("bin", global.bin.display().to_string()),
        ("log", global.log.display().to_string()),
        ("repos", global.repos.display().to_string()),
        ("db", db.display().to_string()),
    ];
    if let Some(name) = input.str("name") {
        let v = rows
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        write_stdout(&format!("{v}{EOL}"));
        return Ok(0);
    }
    let mut out = String::new();
    for (k, v) in rows {
        out.push_str(&format!("{k:<10} {v}{EOL}"));
    }
    write_stdout(&out);
    Ok(0)
}

/// `debug heap-dump` (`handlers/debug/heap-dump.ts`): ask an already-running server for a heap snapshot and print
/// its server-local path. It never starts, replaces or restarts the background service.
pub(super) async fn debug_heap_dump(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let endpoint = match crate::cli::settings().server {
        Some(server) => {
            let args = Args {
                server: Some(server),
                standalone: false,
                mismatch: None,
                autostart: None,
                on_start: None,
            };
            connection::resolve(global, args).await?.endpoint
        }
        None => {
            let options = ServiceConfig::new(global).options(false);
            service::discover(&options.file, None).await.ok_or_else(|| {
                anyhow::anyhow!("No background server is running. Pass --server <url> to capture a server started another way.")
            })?
        }
    };
    let client = Client::new(&endpoint);
    // The server writes the file, so a relative directory resolves against this shell. An absolute one passes
    // through untouched, which keeps a POSIX path for a remote server intact on Windows.
    let directory = input.str("directory").map(|value| {
        if is_absolute(&value) {
            value
        } else {
            resolve_path(&value)
        }
    });
    let mut req = Req::new();
    if let Some(d) = &directory {
        req = req.query("directory", Value::String(d.clone()));
    }
    let snapshot = client
        .call("debug.heapDump", req)
        .await
        .map_err(|e| match e {
            crate::client::ClientError::Client {
                reason: "UnexpectedStatus",
                status: Some(404),
                ..
            } => {
                anyhow::anyhow!(
                    "The server at {} does not support heap dumps. Update and restart it first.",
                    endpoint.url
                )
            }
            other => anyhow::Error::new(other),
        })?;
    let path = snapshot
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    // Servers released before `directory` existed ignore it and write into their log directory. Join the same way
    // the server does, with the path style of the server's machine.
    if let Some(d) = &directory
        && heap_join(&path, d) != path
    {
        write_stderr(&format!(
            "The server ignored --directory. Update and restart it to choose where snapshots go.{EOL}"
        ));
    }
    write_stdout(&format!("{path}{EOL}"));
    Ok(0)
}

/// `path.isAbsolute` for this platform.
fn is_absolute(value: &str) -> bool {
    std::path::Path::new(value).has_root()
}

/// `path.resolve(value)` against the process cwd.
fn resolve_path(value: &str) -> String {
    if cfg!(windows) {
        return std::path::absolute(value)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| value.to_string());
    }
    posix_normalize(&format!("{}/{value}", cwd()))
}

/// `path.posix.normalize` of an absolute path, without a trailing separator (as `path.resolve` returns it).
pub(super) fn posix_normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

/// `style.join(directory, style.basename(snapshot))` with `style` = win32 for a drive or UNC snapshot path, else posix.
pub(super) fn heap_join(snapshot: &str, directory: &str) -> String {
    let win = {
        let b = snapshot.as_bytes();
        (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || snapshot.starts_with("\\\\")
    };
    if win {
        let base = snapshot
            .trim_end_matches(['\\', '/'])
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or("");
        return win32_join(directory, base);
    }
    let base = snapshot
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    posix_join(directory, base)
}

/// `path.posix.join(a, b)`: join with `/` and normalize, keeping a trailing separator.
pub(super) fn posix_join(a: &str, b: &str) -> String {
    let joined = [a, b]
        .iter()
        .filter(|s| !s.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("/");
    if joined.is_empty() {
        return ".".into();
    }
    let absolute = joined.starts_with('/');
    let trailing = joined.ends_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|p| *p != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            p => parts.push(p),
        }
    }
    let mut out = parts.join("/");
    if absolute {
        out.insert(0, '/');
    }
    if out.is_empty() {
        out.push('.');
    }
    if trailing && !out.ends_with('/') {
        out.push('/');
    }
    out
}

/// A close approximation of `path.win32.join(a, b)`: join with `\\`, forward slashes become backslashes and
/// repeated separators collapse (a leading UNC `\\\\` is kept).
fn win32_join(a: &str, b: &str) -> String {
    let joined = [a, b]
        .iter()
        .filter(|s| !s.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("\\")
        .replace('/', "\\");
    let unc = joined.starts_with("\\\\");
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('\\') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    let body = parts.join("\\");
    if unc {
        format!("\\\\{body}")
    } else if joined.starts_with('\\') {
        format!("\\{body}")
    } else {
        body
    }
}

pub(super) async fn debug_config(global: &Global) -> anyhow::Result<i32> {
    let server = connection::resolve(global, Args::default()).await?;
    let entries = server
        .client()
        .call("config.get", Req::new().location(&cwd()))
        .await?;
    write_stdout(&format!(
        "{}{EOL}",
        pretty(&oc_config::redact::redact_config(&entries))
    ));
    Ok(0)
}

/// `waitForPlugins` (`services/plugin-startup.ts`): catalog reads return whatever is loaded, and a cold location
/// lists no plugins until its first activation. One-shot commands read once and exit, so they give that activation
/// a moment: `plugin.list` every 25 ms until it lists any, for up to 5 seconds; errors are ignored.
pub async fn wait_for_plugins(client: &crate::client::Client, directory: &str) {
    let start = std::time::Instant::now();
    loop {
        match client
            .call("plugin.list", Req::new().location(directory))
            .await
        {
            Ok(v)
                if v.get("data")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty()) =>
            {
                return;
            }
            Err(_) => return,
            _ => {}
        }
        let next = std::time::Duration::from_millis(25);
        if start.elapsed() + next > std::time::Duration::from_secs(5) {
            return;
        }
        tokio::time::sleep(next).await;
    }
}

pub(super) async fn debug_agents(global: &Global) -> anyhow::Result<i32> {
    let server = connection::resolve(global, Args::default()).await?;
    wait_for_plugins(&server.client(), &cwd()).await;
    let response = server
        .client()
        .call("agent.list", Req::new().location(&cwd()))
        .await?;
    let mut agents = response
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    agents.sort_by(|a, b| {
        crate::term::locale_cmp(
            a.get("id").and_then(Value::as_str).unwrap_or(""),
            b.get("id").and_then(Value::as_str).unwrap_or(""),
        )
    });
    write_stdout(&format!("{}{EOL}", pretty(&Value::Array(agents))));
    Ok(0)
}
