//! Opt-in artifacts (`core/src/artifact.ts`, `experimental.artifacts`).
//!
//! An artifact is a set of files published through a provider. Records live in the `artifact` table
//! (`core/src/artifact/sql.ts`: visibility, destination, manifest and receipt columns included),
//! scoped to the project of the location that created them; the published files themselves are kept
//! as a snapshot under `<data>/artifacts/<id>/` for every provider. The built-in `local` provider
//! serves that snapshot from `/api/experimental/artifacts/<id>/view/`; plugins add providers through
//! `ctx.experimental.artifact.transform` (the sidecar's `artifact` transform domain), which may
//! replace any provider except `local` or pick another default.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::app::App;
use crate::location::Location;

mod bundle;
mod edit;
mod files;
mod provider;
mod publish;
mod store;

#[cfg(test)]
use bundle::resolve_entry;
pub use bundle::{Bundle, ParsedManifest, normalize_path, read_bundle, read_manifest};
use bundle::{decode_text, detect_file_mime, normalize_files, within};
use files::{inline_files, read_directory_files, replace_directory_files, snapshot_entry};
use provider::locale_compare;
pub use provider::{Provider, Providers, create_description, providers};
use publish::{PublishCall, js_trim, require_support};
#[cfg(test)]
use publish::{check_destination, plugin_publish_input};
use store::{Row, delete_row, insert_row, list_rows, load_row, update_row};

pub mod tools;

/// `Artifact.LocalProviderID`.
pub const LOCAL: &str = "local";
const LOCAL_NAME: &str = "Local";
const LOCAL_PROMPT: &str = "Artifacts are served as HTML by this OpenCode server under a path of its own, so link assets relatively (./app.js, Vite's base: './'). Only people who can reach this server can open them.";
/// `manifestFile`: the `artifact.json` at an artifact's root.
pub const MANIFEST_FILE: &str = "artifact.json";

/// The transform domain plugin providers register in.
pub const DOMAIN: &str = "artifact";

/// `/api/experimental/artifacts/<id>/view/`: where the local provider serves an artifact.
pub fn view_url(id: &str) -> String {
    format!(
        "/api/experimental/artifacts/{}/view/",
        encode_uri_component(id)
    )
}

fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ---- errors ---------------------------------------------------------------------------------

/// The service's failures (`Artifact.*Error`, plus `Session.NotFoundError`).
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    Disabled,
    NotFound(String),
    FileMissing {
        artifact_id: String,
        path: String,
    },
    ProviderNotFound(String),
    Invalid {
        reason: String,
        field: Option<&'static str>,
    },
    /// A provider failed; `message` is the cause's message when it was an Error with one.
    Provider {
        provider_id: String,
        message: Option<String>,
    },
    SessionNotFound(String),
    /// Not a typed failure (a provider that died, the database).
    Defect(String),
}

impl Error {
    pub fn message(&self) -> String {
        match self {
            Error::Disabled => {
                "Artifacts are disabled; set experimental.artifacts in config".into()
            }
            Error::NotFound(id) => format!("Artifact not found: {id}"),
            Error::FileMissing { path, .. } => format!("Artifact file not found: {path}"),
            Error::ProviderNotFound(id) => format!("Artifact provider not found: {id}"),
            Error::Invalid { reason, .. } => reason.clone(),
            Error::Provider {
                provider_id,
                message: Some(m),
            } => format!("Artifact provider {provider_id} failed: {m}"),
            Error::Provider {
                provider_id,
                message: None,
            } => format!("Artifact provider {provider_id} failed"),
            Error::SessionNotFound(id) => format!("Session not found: {id}"),
            Error::Defect(m) => m.clone(),
        }
    }

    fn invalid(reason: impl Into<String>, field: &'static str) -> Self {
        Error::Invalid {
            reason: reason.into(),
            field: Some(field),
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Error::Defect(format!("{e:#}"))
    }
}

// ---- schema ---------------------------------------------------------------------------------

/// `Artifact.Time`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Time {
    pub created: f64,
    pub updated: f64,
}

/// `Artifact.Info` (field order as upstream encodes it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Info {
    pub id: String,
    pub provider: String,
    #[serde(rename = "sessionID", default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub title: String,
    pub entry: String,
    pub url: String,
    /// Unknown (absent) for an artifact published before providers declared their audiences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    pub time: Time,
}

/// `Artifact.Binding`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Binding {
    pub name: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migrations: Option<Vec<String>>,
}

/// `Artifact.Cron`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cron {
    pub schedule: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// `Artifact.Manifest`: what an artifact deploys, from its `artifact.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Manifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assets: Option<String>,
    #[serde(default)]
    pub spa: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(default)]
    pub bindings: Vec<Binding>,
    #[serde(default)]
    pub crons: Vec<Cron>,
}

/// The files of an artifact, keyed by relative path (`Artifact.Files`, bytes).
pub type Files = Vec<(String, Vec<u8>)>;

fn file_map<'a>(files: &'a [(String, Vec<u8>)], path: &str) -> Option<&'a Vec<u8>> {
    files.iter().find(|(p, _)| p == path).map(|(_, b)| b)
}

/// `Artifact.CreateInput`.
#[derive(Debug, Clone, Default)]
pub struct CreateInput {
    pub title: String,
    /// The file map in the order a JS object enumerates it.
    pub files: Files,
    pub entry: Option<String>,
    pub provider: Option<String>,
    pub visibility: Option<String>,
    pub session_id: Option<String>,
}

/// `Artifact.UpdateInput`.
#[derive(Debug, Clone, Default)]
pub struct UpdateInput {
    pub title: Option<String>,
    pub files: Files,
    pub entry: Option<String>,
    pub session_id: Option<String>,
    /// The files are the whole artifact, so the ones a read leaves out aren't kept.
    pub complete: bool,
}

/// Where a publish goes, for the caller to approve before the provider uploads anything.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub provider: String,
    pub destination: String,
    pub visibility: String,
}

/// Runs before every non-local publish, once the provider has accepted what it publishes. Its
/// refusal surfaces as a defect carrying the caller's message (the tools' permission denial).
pub type AuthorizeFn =
    Arc<dyn Fn(Target) -> futures::future::BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// A JSON object's entries in the order a JS object enumerates them: integer-like keys first,
/// ascending, then the others in insertion order (a repeated key keeps its first position).
pub fn js_entries<T>(entries: impl IntoIterator<Item = (String, T)>) -> Vec<(String, T)> {
    let mut ordered: indexmap::IndexMap<String, T> = indexmap::IndexMap::new();
    for (key, value) in entries {
        ordered.insert(key, value);
    }
    let index = |k: &str| -> Option<u64> {
        let n: u64 = k.parse().ok()?;
        (n.to_string() == k && n < u32::MAX as u64).then_some(n)
    };
    let mut integers: Vec<(u64, String, T)> = Vec::new();
    let mut others: Vec<(String, T)> = Vec::new();
    for (k, v) in ordered {
        match index(&k) {
            Some(n) => integers.push((n, k, v)),
            None => others.push((k, v)),
        }
    }
    integers.sort_by_key(|(n, _, _)| *n);
    integers
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(others)
        .collect()
}

/// A JSON object's string entries (`Schema.Record(String, String)` input).
pub fn string_entries(value: &Value) -> Vec<(String, String)> {
    js_entries(
        value
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string())),
    )
}

// ---- service --------------------------------------------------------------------------------

/// A local file the view route serves.
#[derive(Debug, Clone)]
pub struct LocalFile {
    pub bytes: Vec<u8>,
    pub mime: String,
}

/// The artifact service of one location (`Artifact.Service` in its `Location` layer).
pub struct Service<'a> {
    pub app: &'a App,
    pub location: &'a Location,
}

/// `<data>/artifacts`.
pub fn root(app: &App) -> PathBuf {
    app.global.data.join("artifacts")
}

/// `Flag.enabled("artifacts")` for the location's config (2.2.7 flag registry).
pub fn enabled(location: &Location) -> bool {
    oc_config::flag::enabled(&location.entries, "artifacts")
}

/// `Artifact.locate`: the directory an artifact was created in, for routes without an explicit location.
pub fn locate(db: &oc_storage::Database, id: &str) -> Option<String> {
    db.with(|c| {
        c.query_row(
            "SELECT directory FROM artifact WHERE id = ?1",
            params![id],
            |r| r.get::<_, String>(0),
        )
        .optional()
    })
    .ok()
    .flatten()
}

/// The root session of `start` (a subagent's root: the session a person talks to), following
/// `parent` links. Cycles and missing parents stop the walk where it is.
pub fn root_session_of<F: Fn(&str) -> Option<String>>(start: &str, parent: F) -> String {
    let mut current = start.to_string();
    let mut seen: HashSet<String> = HashSet::new();
    while seen.insert(current.clone()) {
        match parent(&current) {
            Some(next) if !next.is_empty() && next != current => current = next,
            _ => break,
        }
    }
    current
}

// One lock per artifact, shared by every location in this process: it serializes directory swaps
// so two writes cannot move the same directory out from under each other (`writeLocks`).
static WRITE_LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock_for(id: &str) -> Arc<tokio::sync::Semaphore> {
    let mut locks = WRITE_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    locks
        .entry(id.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(1)))
        .clone()
}

impl<'a> Service<'a> {
    pub fn new(app: &'a App, location: &'a Location) -> Self {
        Service { app, location }
    }

    fn key(&self) -> &str {
        &self.location.key
    }

    fn project_id(&self) -> &str {
        &self.location.project.id
    }

    fn item_dir(&self, id: &str) -> PathBuf {
        root(self.app).join(id)
    }

    pub fn enabled(&self) -> bool {
        enabled(self.location)
    }

    fn require_enabled(&self) -> Result<(), Error> {
        if self.enabled() {
            Ok(())
        } else {
            Err(Error::Disabled)
        }
    }

    pub async fn registry(&self) -> Providers {
        providers(&self.app.plugins, self.key()).await
    }

    fn check_session(&self, session_id: Option<&str>) -> Result<(), Error> {
        let Some(id) = session_id else { return Ok(()) };
        match self.app.db.session_get(id)? {
            Some(_) => Ok(()),
            None => Err(Error::SessionNotFound(id.to_string())),
        }
    }

    /// The root session of `session_id` in the database (for Console's comment wakes).
    fn root_session(&self, session_id: &str) -> String {
        root_session_of(session_id, |id| {
            self.app
                .db
                .session_get(id)
                .ok()
                .flatten()
                .and_then(|s| s.parent_id)
        })
    }

    fn load(&self, id: &str) -> Result<Option<Row>, Error> {
        load_row(&self.app.db, id, self.project_id())
    }

    fn require_record(&self, id: &str) -> Result<Row, Error> {
        self.load(id)?
            .ok_or_else(|| Error::NotFound(id.to_string()))
    }

    fn resolve_provider(
        &self,
        registry: &Providers,
        requested: Option<&str>,
    ) -> Result<Provider, Error> {
        let target = requested.unwrap_or(registry.default_id());
        registry
            .get(target)
            .cloned()
            .ok_or_else(|| Error::ProviderNotFound(target.to_string()))
    }

    // `saveSnapshot`: the last published files of every artifact, whatever its provider.
    async fn save_snapshot(&self, id: &str, files: &[(String, Vec<u8>)]) -> Result<(), Error> {
        let _permit = lock_for(id)
            .acquire_owned()
            .await
            .map_err(|_| Error::Defect("artifact write lock closed".into()))?;
        replace_directory_files(&self.item_dir(id), files).map_err(|e| Error::Defect(e.to_string()))
    }

    async fn snapshot_exists(&self, id: &str) -> bool {
        std::fs::symlink_metadata(self.item_dir(id)).is_ok()
    }

    /// `providers()`: the default first, then by name.
    pub async fn providers(&self) -> Result<Vec<Value>, Error> {
        self.require_enabled()?;
        let registry = self.registry().await;
        let default = registry.default_id().to_string();
        let mut list: Vec<(bool, &Provider)> =
            registry.list.iter().map(|p| (p.id == default, p)).collect();
        list.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| locale_compare(&a.1.name, &b.1.name))
        });
        Ok(list
            .into_iter()
            .map(|(d, p)| {
                json!({
                    "id": p.id,
                    "name": p.name,
                    "capabilities": p.capabilities,
                    "audiences": p.audiences,
                    "defaultAudience": p.default_audience,
                    "default": d
                })
            })
            .collect())
    }
}

#[cfg(test)]
mod tests;
