//! Where a server runs: file URLs, spawn directories and URL query rules.

use std::path::{Path, PathBuf};

use url::Url;

/// `file://` URL for a directory (`pathToFileURL(directory).href`).
pub fn file_url(directory: &Path) -> String {
    Url::from_file_path(directory)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| format!("file://{}", directory.display()))
}

/// The opencode host's home (`Global.Path.home`): `OPENCODE_TEST_HOME`, else `os.homedir()`.
fn host_home() -> PathBuf {
    std::env::var_os("OPENCODE_TEST_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(oc_util::global::os_home)
}

/// `McpStdio.resolveCwd` (`FileAccess.resolvePath`): a local server's configured `cwd` against the workspace
/// directory, expanding `~` to the opencode host's home (environments do not expose their own home).
pub fn resolve_cwd(directory: &Path, cwd: Option<&str>) -> PathBuf {
    match cwd {
        None | Some("") => directory.to_path_buf(),
        Some(cwd) => resolve_with_home(directory, cwd, &host_home()),
    }
}

pub(super) fn resolve_with_home(directory: &Path, cwd: &str, home: &Path) -> PathBuf {
    if cwd == "~" {
        return resolve(directory, &home.to_string_lossy());
    }
    let rest = cwd.strip_prefix("~/").or_else(|| {
        if cfg!(windows) {
            cwd.strip_prefix("~\\")
        } else {
            None
        }
    });
    match rest {
        Some(rest) => resolve(directory, &home.join(rest).to_string_lossy()),
        None => resolve(directory, cwd),
    }
}

fn resolve(directory: &Path, cwd: &str) -> PathBuf {
    let path = Path::new(cwd);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        directory.join(path)
    };
    // Normalize `.` and `..` like `path.resolve`.
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Hosts that reject any unknown query parameter and have no Code Mode of their own, so adding
/// `?codemode=false` only costs a failed request before the retry at the configured URL
/// (`rejectsUnknownQuery`).
pub fn rejects_unknown_query(url: &Url) -> bool {
    let host = match url.host() {
        Some(url::Host::Domain(domain)) => domain.to_string(),
        Some(url::Host::Ipv4(ip)) => ip.to_string(),
        Some(url::Host::Ipv6(ip)) => format!("[{ip}]"),
        None => String::new(),
    };
    // Google Workspace MCP (gmailmcp, drivemcp, calendarmcp, ...) returns 404.
    if host.ends_with(".googleapis.com") {
        return true;
    }
    // Zoho MCP gateways (zohomcp.com, zohomcp.eu, ...) return 400.
    static ZOHO: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(^|\.)zohomcp\.[a-z.]+$").expect("constant regex")
    });
    if ZOHO.is_match(&host) {
        return true;
    }
    // Dropbox MCP returns 429, which the configured-URL retry does not cover (v2.4.6 mcp/target.ts:92, #68582).
    if host == "mcp.dropbox.com" {
        return true;
    }
    // Loopback servers run on this machine (Figma Desktop's Dev Mode MCP returns 404), so they are not
    // hosted Code Mode servers.
    static LOOPBACK: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^127(\.\d+){3}$").expect("constant regex"));
    host == "localhost" || host == "[::1]" || LOOPBACK.is_match(&host)
}
