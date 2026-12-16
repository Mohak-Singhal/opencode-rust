//! Loading the ordered entry list (`core/src/config.ts` `load`, `parseInfo`, `loadFile`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::decode::Decode;
use crate::discovery::{NAMES, Sources};
use crate::normalize::{NormalizeResult, normalize};
use crate::schema::{Entry, Info};

/// Fatal location load errors (a defect upstream; the previous config stays active on reload).
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    /// Read error other than NotFound / PermissionDenied.
    #[error("failed to read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl LoadError {
    /// The named error a failed location load reports.
    pub fn to_named_error(&self) -> Value {
        match self {
            LoadError::Io { path, source } => serde_json::json!({
                "name": "UnknownError",
                "data": { "message": format!("failed to read {}: {}", path.display(), source) },
            }),
        }
    }
}

/// TUI rendering of a `ConfigInvalidError`
/// (`Configuration is invalid at <path>: <message>` + `↳ <issue> <path>` lines).
pub fn format_invalid(
    path: &str,
    message: Option<&str>,
    issues: &[(String, Vec<String>)],
) -> String {
    let mut out = String::from("Configuration is invalid");
    if !path.is_empty() && path != "config" {
        out.push_str(&format!(" at {path}"));
    }
    if let Some(m) = message {
        out.push_str(&format!(": {m}"));
    }
    for (message, path) in issues {
        out.push_str(&format!("\n↳ {} {}", message, path.join(".")));
    }
    out
}

/// A registered wellknown (remote organization) source, as provided by the core.
#[derive(Debug, Clone, PartialEq)]
pub struct WellKnownEntry {
    pub origin: String,
    pub integration_id: String,
}

/// Implemented by the core: wellknown manifest resolution, credentials and caching.
#[async_trait::async_trait]
pub trait WellKnown: Send + Sync {
    /// Registered sources (`wellknown.entries()`).
    async fn entries(&self) -> anyhow::Result<Vec<WellKnownEntry>>;
    /// `{ [manifest.auth.env]: key }` when the latest credential is a `key` credential.
    async fn variables(&self, entry: &WellKnownEntry) -> Option<HashMap<String, String>>;
    /// Resolve (and cache) the configs for a source.
    async fn resolve(
        &self,
        entry: &WellKnownEntry,
        variables: &HashMap<String, String>,
    ) -> anyhow::Result<Vec<Value>>;
    /// Last successfully resolved configs for an origin.
    async fn cached(&self, origin: &str) -> Vec<Value>;
    /// Drops the last resolved configs of an origin while keeping the source registered (`clearCached`).
    async fn clear_cached(&self, origin: &str);
}

fn warn(source: &str, path: &str, kind: &str, action: &str) {
    tracing::warn!(source = %source, path = %path, kind = %kind, action = %action, "configuration normalization diagnostic");
}

fn debug(source: &str, path: &str, kind: &str, action: &str) {
    tracing::debug!(source = %source, path = %path, kind = %kind, action = %action, "configuration normalization diagnostic");
}

/// `parseInfo(text, source)`: JSONC parse → normalize (logging diagnostics) → final decode.
pub fn parse_info(text: &str, source: &str) -> Option<Info> {
    let Ok(input) = oc_util::jsonc::parse(text) else {
        warn(
            source,
            "$",
            "invalid",
            "rejected malformed JSON or JSONC document",
        );
        return None;
    };
    let result = normalize(&input);
    // Every reload repeats routine notes. Rejected configs and dropped malformed or removed settings need a warning
    // (2.4.1).
    let rejected = !matches!(result, NormalizeResult::Normalized { .. });
    for d in result.diagnostics() {
        let log = if rejected || matches!(d.kind.as_str(), "invalid" | "removed") {
            warn
        } else {
            debug
        };
        log(source, &d.log_path(), d.kind.as_str(), d.message);
    }
    let NormalizeResult::Normalized { encoded, .. } = result else {
        return None;
    };
    let info = Info::decode(&encoded);
    if info.is_none() {
        warn(
            source,
            "$",
            "invalid",
            "rejected canonical configuration after final validation",
        );
    }
    info
}

/// Read a file, treating NotFound / PermissionDenied as absent.
pub fn read_safe(path: &Path) -> Result<Option<String>, LoadError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            Ok(None)
        }
        // A directory or other non-file at a candidate path behaves like an unreadable file.
        Err(e) if e.kind() == std::io::ErrorKind::IsADirectory => Ok(None),
        Err(e) => Err(LoadError::Io {
            path: path.to_path_buf(),
            source: e,
        }),
    }
}

/// The config inputs a load read: every readable config file and every path a `{file:}` reference resolved to
/// (2.4.1, #62158).
pub use oc_util::variable::References;

mod loader;

pub use loader::Loader;

/// `loadFile`: read → `{env:}`/`{file:}` substitution → parseInfo → Document.
pub fn load_file(path: &Path) -> Result<Option<Entry>, LoadError> {
    load_file_with(path, &References::default())
}

/// [`load_file`] recording what it read in `references`.
pub fn load_file_with(path: &Path, references: &References) -> Result<Option<Entry>, LoadError> {
    let Some(text) = read_safe(path)? else {
        return Ok(None);
    };
    references
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(path.to_path_buf());
    let source = path.to_string_lossy().to_string();
    let dir = path.parent().unwrap_or(Path::new("/"));
    let substituted = oc_util::variable::substitute(oc_util::variable::Input {
        text: &text,
        dir,
        source: &source,
        env: None,
        references: Some(references),
    });
    Ok(
        parse_info(&substituted, &source).map(|info| Entry::Document {
            path: Some(path.to_path_buf()),
            info: Box::new(info),
            integration: None,
            wellknown: None,
        }),
    )
}

/// `loadDirectory`: `opencode.json`, `opencode.jsonc`, then `Directory`.
pub fn load_directory(directory: &Path) -> Result<Vec<Entry>, LoadError> {
    load_directory_with(directory, &References::default())
}

fn load_directory_with(directory: &Path, references: &References) -> Result<Vec<Entry>, LoadError> {
    let mut out = Vec::new();
    for name in NAMES {
        if let Some(entry) = load_file_with(&directory.join(name), references)? {
            out.push(entry);
        }
    }
    out.push(Entry::Directory {
        path: directory.to_path_buf(),
    });
    Ok(out)
}

/// `Config.loadPreferences`: a macOS MDM managed preferences plist converted with
/// `/usr/bin/plutil -convert json -o - <plist>` (10 s), MDM payload metadata stripped.
///
/// The absolute path keeps a `plutil` from the inherited `PATH` deciding managed policy
/// (2.5.1 #69132).
pub async fn load_preferences(plist: &Path) -> Vec<Entry> {
    load_preferences_with(plist, &References::default()).await
}

async fn load_preferences_with(plist: &Path, references: &References) -> Vec<Entry> {
    let source = plist.to_string_lossy().to_string();
    let run = tokio::process::Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(plist)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = match tokio::time::timeout(std::time::Duration::from_secs(10), run).await {
        Ok(Ok(output)) if output.status.success() => output.stdout,
        _ => {
            tracing::warn!(source = %source, "failed to convert managed preferences");
            return vec![];
        }
    };
    references
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(plist.to_path_buf());
    let text = crate::discovery::strip_preference_metadata(&String::from_utf8_lossy(&output));
    let dir = plist.parent().unwrap_or(Path::new("/"));
    let text = oc_util::variable::substitute(oc_util::variable::Input {
        text: &text,
        dir,
        source: &source,
        env: None,
        references: Some(references),
    });
    parse_info(&text, &source)
        .map(|info| Entry::Document {
            path: Some(plist.to_path_buf()),
            info: Box::new(info),
            integration: None,
            wellknown: None,
        })
        .into_iter()
        .collect()
}

/// Inline content (`OPENCODE_CONFIG_CONTENT`) document; `{file:}` base dir = location directory.
pub fn load_content(content: &str, directory: &Path) -> Result<Option<Entry>, LoadError> {
    load_content_with(content, directory, &References::default())
}

fn load_content_with(
    content: &str,
    directory: &Path,
    references: &References,
) -> Result<Option<Entry>, LoadError> {
    let source = "OPENCODE_CONFIG_CONTENT";
    let text = oc_util::variable::substitute(oc_util::variable::Input {
        text: content,
        dir: directory,
        source,
        env: None,
        references: Some(references),
    });
    Ok(parse_info(&text, source).map(|info| Entry::Document {
        path: None,
        info: Box::new(info),
        integration: None,
        wellknown: None,
    }))
}

pub fn changed(previous: (&Sources, &[Entry]), next: (&Sources, &[Entry])) -> bool {
    previous.1 != next.1 || previous.0.claude != next.0.claude || previous.0.agents != next.0.agents
}

/// `PATCH /api/experimental/config` (`Config.update`): set or remove `shell` in the last existing
/// of `<dir>/opencode.json`, `<dir>/opencode.jsonc` (else `opencode.jsonc`), preserving comments.
/// `directory` is the initial global dir (or `Global.config`). Returns the written path.
pub fn update_shell(directory: &Path, shell: Option<&str>) -> std::io::Result<PathBuf> {
    let file = NAMES
        .iter()
        .map(|n| directory.join(n))
        .rfind(|p| p.is_file())
        .unwrap_or_else(|| directory.join("opencode.jsonc"));
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            "{}\n".to_string()
        }
        Err(e) => return Err(e),
    };
    let value = shell.map(|s| Value::String(s.to_string()));
    let edits = crate::jsonc_edit::modify(
        &text,
        &[crate::jsonc_edit::Segment::from("shell")],
        value.as_ref(),
        &crate::jsonc_edit::ModifyOptions::formatted(),
    )
    .map_err(std::io::Error::other)?;
    let updated = crate::jsonc_edit::apply_edits(&text, &edits).map_err(std::io::Error::other)?;
    let updated = if updated.ends_with('\n') {
        updated
    } else {
        format!("{updated}\n")
    };
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&file, updated)?;
    Ok(file)
}
