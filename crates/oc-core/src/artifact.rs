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
mod store;

#[cfg(test)]
use bundle::resolve_entry;
pub use bundle::{Bundle, ParsedManifest, normalize_path, read_bundle, read_manifest};
use bundle::{decode_text, detect_file_mime, normalize_files, within};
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

// ---- providers ------------------------------------------------------------------------------

/// A registered provider: a native one (no handles: the local provider, or the OpenCode Console
/// plugin's `console` provider) or a plugin's (function handles).
#[derive(Debug, Clone, PartialEq)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub capabilities: Vec<String>,
    pub audiences: Vec<String>,
    pub default_audience: String,
    pub prompt: String,
    handles: Option<Handles>,
}

#[derive(Debug, Clone, PartialEq)]
struct Handles {
    destination: Option<String>,
    create: String,
    read: Option<String>,
    update: String,
    delete: String,
}

impl Provider {
    fn local() -> Self {
        Provider {
            id: LOCAL.into(),
            name: LOCAL_NAME.into(),
            capabilities: vec!["static".into()],
            audiences: vec!["local".into()],
            default_audience: "local".into(),
            prompt: LOCAL_PROMPT.into(),
            handles: None,
        }
    }

    /// The OpenCode Console plugin's provider (`opencode-artifacts.ts`), offered with `prompt`.
    fn console(prompt: String) -> Self {
        Provider {
            id: crate::console_artifacts::PROVIDER_ID.into(),
            name: crate::console_artifacts::NAME.into(),
            capabilities: vec!["static".into()],
            audiences: vec!["private".into()],
            default_audience: "private".into(),
            prompt,
            handles: None,
        }
    }

    /// Whether this is the native `local` provider.
    fn is_local(&self) -> bool {
        self.handles.is_none() && self.id == LOCAL
    }

    /// Whether this is the native `console` provider.
    fn is_console(&self) -> bool {
        self.handles.is_none() && self.id == crate::console_artifacts::PROVIDER_ID
    }

    fn native_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "capabilities": self.capabilities,
            "audiences": self.audiences,
            "defaultAudience": self.default_audience,
            "prompt": self.prompt,
            "native": true
        })
    }

    fn from_json(value: &Value) -> Option<Self> {
        let id = value.get("id")?.as_str()?.to_string();
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let strings = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|c| c.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        let capabilities: Vec<String> = strings("capabilities");
        let audiences: Vec<String> = strings("audiences");
        let default_audience = value
            .get("defaultAudience")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| audiences.first().cloned())
            .unwrap_or_else(|| "local".into());
        let prompt = value
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let handles = if value.get("native").and_then(Value::as_bool) == Some(true) {
            None
        } else {
            let handle = |k: &str| {
                value
                    .get(k)
                    .and_then(oc_plugin::protocol::function_handle)
                    .map(str::to_string)
            };
            Some(Handles {
                destination: handle("destination"),
                create: handle("create")?,
                read: handle("read"),
                update: handle("update")?,
                delete: handle("delete")?,
            })
        };
        Some(Provider {
            id,
            name,
            capabilities,
            audiences,
            default_audience,
            prompt,
            handles,
        })
    }
}

/// The provider registry of a location (`State<Data>`): providers in registration order, `local` first.
#[derive(Debug, Clone, PartialEq)]
pub struct Providers {
    pub list: Vec<Provider>,
    pub selection: Option<String>,
}

impl Default for Providers {
    fn default() -> Self {
        Providers {
            list: vec![Provider::local()],
            selection: None,
        }
    }
}

impl Providers {
    pub fn get(&self, id: &str) -> Option<&Provider> {
        self.list.iter().find(|p| p.id == id)
    }

    /// `activeDefaultID`: the selection while it names a provider, else `local`.
    pub fn default_id(&self) -> &str {
        match &self.selection {
            Some(s) if self.get(s).is_some() => s,
            _ => LOCAL,
        }
    }

    /// `snapshotProviders`: what `artifact.updated` compares, sorted by id.
    pub fn snapshot(&self) -> Value {
        let mut list: Vec<&Provider> = self.list.iter().collect();
        list.sort_by(|a, b| locale_compare(&a.id, &b.id));
        Value::Array(
            list.into_iter()
                .map(|p| {
                    let mut m = Map::new();
                    m.insert("id".into(), json!(p.id));
                    m.insert("name".into(), json!(p.name));
                    m.insert("capabilities".into(), json!(p.capabilities));
                    m.insert("audiences".into(), json!(p.audiences));
                    if let Some(s) = &self.selection {
                        m.insert("selection".into(), json!(s));
                    }
                    Value::Object(m)
                })
                .collect(),
        )
    }

    /// `prompts()`: the default provider and the others sorted by name.
    pub fn prompts(&self) -> (Provider, Vec<Provider>) {
        let default = self
            .get(self.default_id())
            .cloned()
            .unwrap_or_else(Provider::local);
        let mut others: Vec<Provider> = self
            .list
            .iter()
            .filter(|p| p.id != default.id)
            .cloned()
            .collect();
        others.sort_by(|a, b| locale_compare(&a.name, &b.name));
        (default, others)
    }
}

fn locale_compare(a: &str, b: &str) -> Ordering {
    oc_schema::collate::locale_compare(a, b)
}

/// The providers of location `key`: the local one, the OpenCode Console plugin's `console` provider (the default)
/// while the Console offers it, then what plugin `artifact` transforms make of them.
pub async fn providers(plugins: &crate::plugins::Plugins, key: &str) -> Providers {
    let mut native = Providers::default();
    if plugins.builtin_enabled(key, crate::console_config::PLUGIN_ID)
        && let Some(prompt) = crate::console_artifacts::offered(key)
    {
        native.list.push(Provider::console(prompt));
        native.selection = Some(crate::console_artifacts::PROVIDER_ID.into());
    }
    if !plugins.transforms(key, DOMAIN) {
        return native;
    }
    let mut input =
        json!({ "providers": native.list.iter().map(Provider::native_json).collect::<Vec<_>>() });
    if let Some(selection) = &native.selection {
        input["selection"] = json!(selection);
    }
    let out = plugins.transform(key, DOMAIN, input).await;
    let mut list: Vec<Provider> = out
        .get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Provider::from_json)
        .collect();
    let selection = out
        .get("selection")
        .and_then(Value::as_str)
        .map(str::to_string);
    if list.is_empty() {
        return Providers {
            selection,
            ..Providers::default()
        };
    }
    // This server's own provider is never replaced, whatever a transform claims.
    if !list.iter().any(|p| p.id == LOCAL) {
        list.insert(0, Provider::local());
    }
    Providers { list, selection }
}

/// The `create_description` of `artifact_create` (`renderCreateDescription`).
pub fn create_description(providers: &Providers) -> String {
    let (default, others) = providers.prompts();
    let describe = |p: &Provider| {
        format!(
            "{} [{}; {}]",
            p.id,
            p.capabilities.join(", "),
            p.audiences.join(", ")
        )
    };
    let mut lines = vec![
        "Publish a new artifact to the default artifact provider or a named override.".to_string(),
        format!(
            "Default provider ({}): {}",
            describe(&default),
            default.prompt
        ),
    ];
    if !others.is_empty() {
        let list: Vec<String> = others.iter().map(describe).collect();
        lines.push(format!(
            "Other active providers (pass provider to override): {}.",
            list.join(", ")
        ));
    }
    lines.push(
        "Without artifact.json, every file is served as is. With it, only the assets folder is public: {\"assets\": \"dist\", \"spa\": true, \"server\": \"server.js\", \"bindings\": [{\"name\": \"DB\", \"kind\": \"sqlite\" | \"kv\" | \"blob\", \"migrations\": [\"migrations\"]}], \"crons\": [{\"schedule\": \"0 * * * *\", \"path\": \"/tasks/hourly\"}]}. Every key is optional, but name assets, server, or both, and keep them, migrations and artifact.json apart. A provider refuses what its capabilities lack."
            .to_string(),
    );
    lines.join("\n")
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

/// What a provider publish produced (`ArtifactPublished`).
struct Published {
    url: Option<String>,
    receipt: Option<Value>,
}

/// One publish: the bundle's data plus where it goes.
struct PublishCall<'a> {
    id: &'a str,
    title: &'a str,
    visibility: &'a str,
    destination: &'a str,
    session_id: Option<&'a str>,
    receipt: Option<&'a Value>,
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

    /// `list({sessionID?, provider?})`: newest update first.
    pub fn list(
        &self,
        session_id: Option<&str>,
        provider: Option<&str>,
    ) -> Result<Vec<Info>, Error> {
        self.require_enabled()?;
        self.check_session(session_id)?;
        Ok(
            list_rows(&self.app.db, self.project_id(), session_id, provider)?
                .iter()
                .map(Row::to_info)
                .collect(),
        )
    }

    pub fn info(&self, id: &str) -> Result<Info, Error> {
        self.require_enabled()?;
        Ok(self.require_record(id)?.to_info())
    }

    /// `create` without an authorize hook (the HTTP routes).
    pub async fn create(&self, input: CreateInput) -> Result<Info, Error> {
        self.create_with(input, None).await
    }

    pub async fn create_with(
        &self,
        input: CreateInput,
        authorize: Option<AuthorizeFn>,
    ) -> Result<Info, Error> {
        self.require_enabled()?;
        self.check_session(input.session_id.as_deref())?;
        let title = js_trim(&input.title).to_string();
        if title.is_empty() {
            return Err(Error::invalid("Artifact title must not be empty", "title"));
        }
        let files = normalize_files(input.files)?;
        let bundle = read_bundle(&files, input.entry.as_deref(), None)?;
        let registry = self.registry().await;
        let provider = self.resolve_provider(&registry, input.provider.as_deref())?;
        let visibility = input
            .visibility
            .clone()
            .unwrap_or_else(|| provider.default_audience.clone());
        require_support(
            &registry,
            &provider,
            &bundle.needs,
            &visibility,
            input.visibility.as_deref(),
        )?;
        let id = oc_schema::id::ascending("art");
        let destination = self
            .provider_destination(&provider, &id, &title, None)
            .await?;
        self.authorize(&provider, &destination, &visibility, &authorize)
            .await?;
        let published = self
            .provider_publish(
                &provider,
                true,
                &PublishCall {
                    id: &id,
                    title: &title,
                    visibility: &visibility,
                    destination: &destination,
                    session_id: input.session_id.as_deref(),
                    receipt: None,
                },
                &bundle,
            )
            .await?;
        self.save_snapshot(&id, &bundle.published).await?;
        let now = oc_schema::id::now_ms() as i64;
        let row = Row {
            id: id.clone(),
            project_id: self.project_id().to_string(),
            session_id: input.session_id.clone(),
            directory: self.key().to_string(),
            provider: provider.id.clone(),
            title,
            entry: bundle.entry.clone(),
            url: published.url.unwrap_or_else(|| view_url(&id)),
            visibility: Some(visibility),
            destination: Some(destination),
            manifest: bundle.manifest.clone(),
            receipt: published.receipt,
            created: now,
            updated: now,
        };
        insert_row(&self.app.db, &row)?;
        Ok(row.to_info())
    }

    /// `update` without an authorize hook (the HTTP routes).
    pub async fn update(&self, id: &str, input: UpdateInput) -> Result<Info, Error> {
        self.update_with(id, input, None).await
    }

    pub async fn update_with(
        &self,
        id: &str,
        input: UpdateInput,
        authorize: Option<AuthorizeFn>,
    ) -> Result<Info, Error> {
        self.require_enabled()?;
        self.check_session(input.session_id.as_deref())?;
        let existing = self.require_record(id)?;
        let title = match &input.title {
            None => existing.title.clone(),
            Some(t) => js_trim(t).to_string(),
        };
        if title.is_empty() {
            return Err(Error::invalid("Artifact title must not be empty", "title"));
        }
        let supplied = normalize_files(input.files)?;
        // Files a read leaves out (binary, or past its limits) can't be sent back, so they stay
        // unless replaced. Only public assets carry over, and only into the same layout, so a
        // private file never becomes public.
        let previous: Vec<(String, Vec<u8>)> = if input.complete {
            Vec::new()
        } else {
            let _permit = lock_for(id)
                .acquire_owned()
                .await
                .map_err(|_| Error::Defect("artifact write lock closed".into()))?;
            read_directory_files(&self.item_dir(id))
        };
        let omitted: HashSet<String> = inline_files(&previous, &snapshot_entry(&existing))
            .1
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        let assets = existing.manifest.assets.clone();
        let same_layout = match file_map(&supplied, MANIFEST_FILE) {
            None => file_map(&previous, MANIFEST_FILE).is_none(),
            Some(manifest) => {
                file_map(&previous, MANIFEST_FILE).is_some()
                    && assets.is_some()
                    && read_manifest(manifest)?.manifest.assets == assets
            }
        };
        let mut files: Vec<(String, Vec<u8>)> = previous
            .iter()
            .filter(|(path, _)| {
                same_layout
                    && omitted.contains(path)
                    && assets
                        .as_deref()
                        .is_none_or(|a| path.starts_with(&format!("{a}/")))
            })
            .cloned()
            .collect();
        for entry in supplied {
            match files.iter_mut().find(|(p, _)| *p == entry.0) {
                Some(slot) => slot.1 = entry.1,
                None => files.push(entry),
            }
        }
        let bundle = read_bundle(&files, input.entry.as_deref(), Some(&existing.entry))?;
        let registry = self.registry().await;
        let provider = self.resolve_provider(&registry, Some(&existing.provider))?;
        // Only a create picks the audience, so an update never publishes wider than the artifact was.
        let visibility = existing
            .visibility
            .clone()
            .unwrap_or_else(|| provider.default_audience.clone());
        require_support(
            &registry,
            &provider,
            &bundle.needs,
            &visibility,
            Some(&visibility),
        )?;
        let destination = self.require_destination(&provider, &existing).await?;
        self.authorize(&provider, &destination, &visibility, &authorize)
            .await?;
        let session_id = input
            .session_id
            .clone()
            .or_else(|| existing.session_id.clone());
        let published = self
            .provider_publish(
                &provider,
                false,
                &PublishCall {
                    id,
                    title: &title,
                    visibility: &visibility,
                    destination: &destination,
                    session_id: session_id.as_deref(),
                    receipt: existing.receipt.as_ref(),
                },
                &bundle,
            )
            .await?;
        self.save_snapshot(id, &bundle.published).await?;
        let now = oc_schema::id::now_ms() as i64;
        let row = Row {
            session_id,
            title,
            entry: bundle.entry.clone(),
            url: published.url.unwrap_or_else(|| existing.url.clone()),
            visibility: Some(visibility),
            destination: Some(destination),
            manifest: bundle.manifest.clone(),
            receipt: published.receipt.or_else(|| existing.receipt.clone()),
            updated: now,
            ..existing
        };
        update_row(&self.app.db, &row)?;
        Ok(row.to_info())
    }

    /// `get(id)`: metadata and file contents (`Artifact.Content`).
    pub async fn get(&self, id: &str) -> Result<Value, Error> {
        self.require_enabled()?;
        let existing = self.require_record(id)?;
        let registry = self.registry().await;
        let provider = registry.get(&existing.provider).cloned();
        // A live copy pinned elsewhere is another artifact, so read the snapshot instead.
        let read_live = match &provider {
            Some(p) if self.has_read(p) => {
                if existing.destination.is_none() {
                    // A destination pinned only once the provider reads it there (see
                    // `require_destination`); here a live read is attempted and its failure is
                    // handled by the snapshot fallback below.
                    true
                } else {
                    match self
                        .provider_destination(
                            p,
                            &existing.id,
                            &existing.title,
                            existing.receipt.as_ref(),
                        )
                        .await
                    {
                        Ok(destination) => {
                            existing.destination.as_deref() == Some(destination.as_str())
                        }
                        Err(_) => false,
                    }
                }
            }
            _ => false,
        };
        // An artifact migrated from KV has no snapshot unless its provider was local.
        if !read_live && !self.snapshot_exists(id).await {
            return Err(Error::ProviderNotFound(existing.provider.clone()));
        }
        let snapshot: Vec<(String, Vec<u8>)> = {
            let _permit = lock_for(id)
                .acquire_owned()
                .await
                .map_err(|_| Error::Defect("artifact write lock closed".into()))?;
            read_directory_files(&self.item_dir(id))
        };
        // A host serves only public assets, so the live copy replaces those and keeps
        // artifact.json and server files.
        let (merged, live_used): (Vec<(String, Vec<u8>)>, bool) = if read_live {
            let provider = provider.expect("read_live implies a provider");
            match self.provider_read(&provider, &existing).await {
                Ok(live) => {
                    let assets = existing.manifest.assets.clone();
                    let has_manifest = file_map(&snapshot, MANIFEST_FILE).is_some();
                    let mut out: Vec<(String, Vec<u8>)> = snapshot
                        .iter()
                        .filter(|(path, _)| {
                            has_manifest && assets.as_deref().is_none_or(|a| !within(a, path))
                        })
                        .cloned()
                        .collect();
                    for (path, bytes) in live {
                        let key = match &assets {
                            Some(a) => format!("{a}/{path}"),
                            None => path,
                        };
                        match out.iter_mut().find(|(p, _)| *p == key) {
                            Some(slot) => slot.1 = bytes,
                            None => out.push((key, bytes)),
                        }
                    }
                    self.save_snapshot(id, &out).await?;
                    (out, true)
                }
                Err(error) => {
                    // The snapshot stands in for a host that can no longer be read, unless
                    // there is no snapshot at all.
                    if snapshot.is_empty() && !self.snapshot_exists(id).await {
                        return Err(error);
                    }
                    (snapshot, false)
                }
            }
        } else {
            (snapshot, false)
        };
        let (files, omitted) = inline_files(&merged, &snapshot_entry(&existing));
        Ok(json!({
            "info": existing.to_info(),
            "files": files
                .into_iter()
                .map(|(k, v)| (k, Value::String(v)))
                .collect::<Map<String, Value>>(),
            "omitted": omitted
                .into_iter()
                .map(|(p, n)| (p, json!(n)))
                .collect::<Map<String, Value>>(),
            "source": if live_used { "live" } else { "snapshot" },
        }))
    }

    pub async fn remove(&self, id: &str) -> Result<(), Error> {
        self.require_enabled()?;
        let existing = self.require_record(id)?;
        let registry = self.registry().await;
        let provider = self.resolve_provider(&registry, Some(&existing.provider))?;
        self.require_destination(&provider, &existing).await?;
        self.provider_delete(&provider, &existing).await?;
        {
            let _permit = lock_for(id)
                .acquire_owned()
                .await
                .map_err(|_| Error::Defect("artifact write lock closed".into()))?;
            match std::fs::remove_dir_all(self.item_dir(id)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::Defect(e.to_string())),
            }
        }
        delete_row(&self.app.db, id)
    }

    /// `readLocalFile(id, subpath?)`: a file of a local artifact (its entry without a subpath).
    pub fn read_local_file(&self, id: &str, subpath: Option<&str>) -> Result<LocalFile, Error> {
        self.require_enabled()?;
        let existing = self.require_record(id)?;
        if existing.provider != LOCAL {
            return Err(Error::invalid(
                format!(
                    "Artifact {id} is hosted by provider \"{}\", not the local server",
                    existing.provider
                ),
                "artifactID",
            ));
        }
        let requested = match subpath {
            Some(s) if !js_trim(s).is_empty() => normalize_path(s)?,
            _ => existing.entry.clone(),
        };
        let mut target = self.item_dir(id);
        if let Some(assets) = &existing.manifest.assets {
            for part in assets.split('/') {
                target.push(part);
            }
        }
        for part in requested.split('/') {
            target.push(part);
        }
        if !std::fs::metadata(&target).is_ok_and(|m| m.is_file()) {
            return Err(Error::FileMissing {
                artifact_id: id.to_string(),
                path: requested,
            });
        }
        let bytes = std::fs::read(&target).map_err(|e| Error::Defect(e.to_string()))?;
        let mime = detect_file_mime(&requested, &bytes);
        Ok(LocalFile { bytes, mime })
    }

    /// Runs the caller's approval for a non-local publish (`PublishOptions.authorize`).
    async fn authorize(
        &self,
        provider: &Provider,
        destination: &str,
        visibility: &str,
        authorize: &Option<AuthorizeFn>,
    ) -> Result<(), Error> {
        if provider.id == LOCAL {
            return Ok(());
        }
        if let Some(authorize) = authorize {
            authorize(Target {
                provider: provider.id.clone(),
                destination: destination.to_string(),
                visibility: visibility.to_string(),
            })
            .await
            .map_err(Error::Defect)?;
        }
        Ok(())
    }

    /// Whether the provider can read a live copy (`read` exists).
    fn has_read(&self, provider: &Provider) -> bool {
        if provider.is_console() {
            return true;
        }
        provider.handles.as_ref().is_some_and(|h| h.read.is_some())
    }

    /// `destinationOf`: where publishing would go right now. A destination with a wildcard would
    /// approve more than itself when saved as a permission rule, so it is refused as a provider error.
    async fn provider_destination(
        &self,
        provider: &Provider,
        id: &str,
        title: &str,
        receipt: Option<&Value>,
    ) -> Result<String, Error> {
        let destination = if provider.is_local() {
            LOCAL.to_string()
        } else if provider.is_console() {
            crate::console_artifacts::destination(self.key())
                .await
                .map_err(|m| provider_error(provider, m))?
        } else {
            let handles = provider
                .handles
                .as_ref()
                .expect("plugin provider has handles");
            let Some(handle) = &handles.destination else {
                return Err(Error::Provider {
                    provider_id: provider.id.clone(),
                    message: Some("missing destination".into()),
                });
            };
            let mut target = Map::new();
            target.insert("id".into(), json!(id));
            target.insert("title".into(), json!(title));
            if let Some(receipt) = receipt {
                target.insert("receipt".into(), receipt.clone());
            }
            let out = self
                .call(provider, handle, vec![Value::Object(target)])
                .await?;
            out.as_str()
                .map(str::to_string)
                .ok_or_else(|| Error::Defect("artifact provider returned no destination".into()))?
        };
        check_destination(&provider.id, destination)
    }

    /// An artifact pinned elsewhere is never changed or forgotten from here. One published before
    /// destinations were pinned takes the current one only once the provider reads it there.
    async fn require_destination(&self, provider: &Provider, row: &Row) -> Result<String, Error> {
        let destination = self
            .provider_destination(provider, &row.id, &row.title, row.receipt.as_ref())
            .await?;
        if row.destination.as_deref() == Some(destination.as_str()) {
            return Ok(destination);
        }
        if row.destination.is_none()
            && self.has_read(provider)
            && self.provider_read(provider, row).await.is_ok()
        {
            return Ok(destination);
        }
        Err(Error::invalid(
            if row.destination.is_none() {
                format!(
                    "Provider {} can't find artifact {} at {}, so it isn't changed or deleted there.",
                    provider.id, row.id, destination
                )
            } else {
                format!(
                    "Artifact {} was published to {}, but provider {} now publishes to {}. Switch back to change or delete it.",
                    row.id,
                    row.destination.as_deref().unwrap_or_default(),
                    provider.id,
                    destination
                )
            },
            "provider",
        ))
    }

    /// The provider's live files (`read`), keyed by their path as the provider serves them.
    async fn provider_read(
        &self,
        provider: &Provider,
        row: &Row,
    ) -> Result<Vec<(String, Vec<u8>)>, Error> {
        if provider.is_console() {
            return crate::console_artifacts::read(&self.app.db, self.key(), &row.id)
                .await
                .map_err(|m| provider_error(provider, m));
        }
        let handles = provider
            .handles
            .as_ref()
            .expect("plugin provider has handles");
        let Some(handle) = &handles.read else {
            return Err(Error::Defect("artifact provider has no read".into()));
        };
        let receipt = row.receipt.clone().unwrap_or(Value::Null);
        let out = self
            .call(provider, handle, vec![json!(row.id), receipt])
            .await?;
        Ok(js_entries(out.as_object().into_iter().flatten().map(
            |(k, v)| {
                let bytes = v
                    .as_str()
                    .and_then(|s| STANDARD.decode(s).ok())
                    .unwrap_or_default();
                (k.clone(), bytes)
            },
        )))
    }

    /// The provider's `delete`: the record is kept unless its host deleted the artifact.
    async fn provider_delete(&self, provider: &Provider, row: &Row) -> Result<(), Error> {
        if provider.is_console() {
            return crate::console_artifacts::delete(&self.app.db, self.key(), &row.id)
                .await
                .map_err(|m| provider_error(provider, m));
        }
        if let Some(handles) = &provider.handles {
            let receipt = row.receipt.clone().unwrap_or(Value::Null);
            self.call(provider, &handles.delete, vec![json!(row.id), receipt])
                .await?;
        }
        Ok(())
    }

    /// The provider's `create` (or `update`): the URL and receipt it reports, if any.
    async fn provider_publish(
        &self,
        provider: &Provider,
        create: bool,
        call: &PublishCall<'_>,
        bundle: &Bundle,
    ) -> Result<Published, Error> {
        if provider.is_console() {
            let files: Vec<(String, Vec<u8>)> = bundle
                .assets
                .iter()
                .map(|(p, b, _)| (p.clone(), b.clone()))
                .collect();
            let session_id = match call.session_id {
                Some(session) if crate::console_artifacts::wakes(self.key()) => {
                    Some(self.root_session(session))
                }
                other => other.map(str::to_string),
            };
            let url = if create {
                crate::console_artifacts::create(
                    &self.app.db,
                    self.key(),
                    call.id,
                    call.title,
                    &bundle.entry,
                    &files,
                    session_id.as_deref(),
                )
                .await
            } else {
                crate::console_artifacts::update(
                    &self.app.db,
                    self.key(),
                    call.id,
                    call.title,
                    &bundle.entry,
                    &files,
                    session_id.as_deref(),
                )
                .await
            };
            return url
                .map(|url| Published {
                    url: Some(url),
                    receipt: None,
                })
                .map_err(|m| provider_error(provider, m));
        }
        let Some(handles) = &provider.handles else {
            // The local provider: this server serves the snapshot, so publishing has nothing to do.
            return Ok(Published {
                url: Some(view_url(call.id)),
                receipt: None,
            });
        };
        let input = plugin_publish_input(call, bundle);
        let out = if create {
            self.call(provider, &handles.create, vec![input]).await?
        } else {
            self.call(provider, &handles.update, vec![json!(call.id), input])
                .await?
        };
        Ok(Published {
            url: out.get("url").and_then(Value::as_str).map(str::to_string),
            receipt: out.get("receipt").filter(|r| !r.is_null()).cloned(),
        })
    }

    /// Calls a plugin provider's wrapped function: `{ok}` or `{error}` (a typed failure).
    async fn call(
        &self,
        provider: &Provider,
        handle: &str,
        args: Vec<Value>,
    ) -> Result<Value, Error> {
        let out = self
            .app
            .plugins
            .call_handle(self.key(), handle, args)
            .await
            .map_err(|e| Error::Defect(e.message))?;
        if let Some(ok) = out.get("ok") {
            return Ok(ok.clone());
        }
        if out.get("error").is_some() {
            let message = out.get("error").and_then(Value::as_str).map(str::to_string);
            return Err(Error::Provider {
                provider_id: provider.id.clone(),
                message,
            });
        }
        Err(Error::Defect("artifact provider returned no result".into()))
    }
}

/// The `ArtifactPublishInput` a plugin provider receives (bytes base64, as on the wire).
fn plugin_publish_input(call: &PublishCall<'_>, bundle: &Bundle) -> Value {
    let mut assets = Map::new();
    for (path, bytes, mime) in &bundle.assets {
        assets.insert(
            path.clone(),
            json!({ "bytes": STANDARD.encode(bytes), "contentType": mime }),
        );
    }
    let mut server_files = Map::new();
    for (path, bytes) in &bundle.server_files {
        server_files.insert(path.clone(), json!(STANDARD.encode(bytes)));
    }
    let mut input = Map::new();
    input.insert("id".into(), json!(call.id));
    input.insert("title".into(), json!(call.title));
    input.insert("entry".into(), json!(bundle.entry));
    input.insert("visibility".into(), json!(call.visibility));
    input.insert("destination".into(), json!(call.destination));
    input.insert(
        "manifest".into(),
        serde_json::to_value(&bundle.manifest).unwrap_or(Value::Null),
    );
    input.insert("assets".into(), Value::Object(assets));
    input.insert("serverFiles".into(), Value::Object(server_files));
    if let Some(receipt) = call.receipt {
        input.insert("receipt".into(), receipt.clone());
    }
    if let Some(session_id) = call.session_id {
        input.insert("sessionID".into(), json!(session_id));
    }
    Value::Object(input)
}

/// Checked before any prompt or upload, so a provider never publishes what it can't serve to whom
/// it can't. The providers it suggests need the same audience only when one was chosen.
fn require_support(
    registry: &Providers,
    provider: &Provider,
    needs: &[String],
    visibility: &str,
    chosen: Option<&str>,
) -> Result<(), Error> {
    let fits = |item: &Provider, audience: Option<&str>| {
        audience.is_none_or(|a| item.audiences.iter().any(|x| x == a))
            && needs.iter().all(|need| item.capabilities.contains(need))
    };
    if fits(provider, Some(visibility)) {
        return Ok(());
    }
    let mut lacks: Vec<String> = needs
        .iter()
        .filter(|need| !provider.capabilities.contains(*need))
        .cloned()
        .collect();
    if !provider.audiences.iter().any(|a| a == visibility) {
        lacks.push(format!("{visibility} artifacts"));
    }
    let capable: Vec<&Provider> = registry
        .list
        .iter()
        .filter(|item| fits(item, chosen))
        .collect();
    Err(Error::invalid(
        format!(
            "Provider {} can't publish this artifact: it doesn't support {}. {}",
            provider.id,
            lacks.join(", "),
            if capable.is_empty() {
                "No active provider can.".to_string()
            } else {
                format!(
                    "Active providers that can: {}.",
                    capable
                        .iter()
                        .map(|item| item.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        ),
        "provider",
    ))
}

/// Saved approvals match destinations as rules, so one with a wildcard would approve more than itself.
fn check_destination(provider_id: &str, destination: String) -> Result<String, Error> {
    if destination.contains('*') || destination.contains('?') {
        return Err(Error::Provider {
            provider_id: provider_id.to_string(),
            message: Some(format!("Destination {destination} must not contain * or ?")),
        });
    }
    Ok(destination)
}

/// `ProviderError` of a native provider's failure (an Error with this message).
fn provider_error(provider: &Provider, message: String) -> Error {
    Error::Provider {
        provider_id: provider.id.clone(),
        message: (!message.is_empty()).then_some(message),
    }
}

fn js_trim(s: &str) -> &str {
    oc_tools::util::js::trim(s)
}

/// The entry's path in the snapshot, which keeps the files' published layout.
fn snapshot_entry(row: &Row) -> String {
    match &row.manifest.assets {
        None => row.entry.clone(),
        Some(assets) => format!("{assets}/{}", row.entry),
    }
}

/// Inlines UTF-8 text up to 64 KiB a file and 256 KiB in all, entry first, and lists the size of
/// the rest.
/// `(inlined, omitted)` of [`inline_files`].
type ManifestFiles = (Vec<(String, String)>, Vec<(String, usize)>);

fn inline_files(files: &[(String, Vec<u8>)], entry: &str) -> ManifestFiles {
    let mut sorted: Vec<&(String, Vec<u8>)> = files.iter().collect();
    sorted.sort_by(|a, b| {
        (b.0 == entry)
            .cmp(&(a.0 == entry))
            .then_with(|| locale_compare(&a.0, &b.0))
    });
    let mut content: Vec<(String, String)> = Vec::new();
    let mut omitted: Vec<(String, usize)> = Vec::new();
    let mut total = 0usize;
    for (path, bytes) in sorted {
        if bytes.len() > 64 * 1024
            || total + bytes.len() > 256 * 1024
            || std::str::from_utf8(bytes).is_err()
        {
            omitted.push((path.clone(), bytes.len()));
            continue;
        }
        content.push((path.clone(), decode_text(bytes)));
        total += bytes.len();
    }
    (content, omitted)
}

/// `replaceDirectoryFiles`: writes the files into a staging directory, then swaps it in for `base`.
fn replace_directory_files(base: &Path, files: &[(String, Vec<u8>)]) -> std::io::Result<()> {
    let parent = base.parent().unwrap_or(base);
    std::fs::create_dir_all(parent)?;
    let nonce = uuid::Uuid::new_v4();
    let name = base
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let staging = parent.join(format!("{name}.staging-{nonce}"));
    let backup = parent.join(format!("{name}.backup-{nonce}"));
    let result = (|| {
        std::fs::create_dir_all(&staging)?;
        for (rel, bytes) in files {
            let mut dest = staging.clone();
            for part in rel.split('/') {
                dest.push(part);
            }
            if let Some(dir) = dest.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&dest, bytes)?;
        }
        let existed = std::fs::symlink_metadata(base).is_ok();
        if existed {
            std::fs::rename(base, &backup)?;
        }
        if let Err(e) = std::fs::rename(&staging, base) {
            if existed {
                let _ = std::fs::rename(&backup, base);
            }
            return Err(e);
        }
        if existed {
            let _ = std::fs::remove_dir_all(&backup);
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

/// `readDirectoryFiles`: every file under `base` keyed by its relative path. Upstream reads them
/// concurrently, so a directory's files arrive before its subdirectories' (breadth first, each
/// directory in the order the file system lists it). A missing directory has none.
fn read_directory_files(base: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut level: Vec<(PathBuf, String)> = vec![(base.to_path_buf(), String::new())];
    while !level.is_empty() {
        let mut next = Vec::new();
        for (dir, prefix) in level {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let rel = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}/{name}")
                };
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    next.push((entry.path(), rel));
                } else if kind.is_file()
                    && let Ok(bytes) = std::fs::read(entry.path())
                {
                    out.push((rel, bytes));
                }
            }
        }
        level = next;
    }
    out
}

#[cfg(test)]
mod tests;
