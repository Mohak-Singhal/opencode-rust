//! V1 → V2 session history import (`core/src/database/v1-migration.bun.ts`, spec 02 §2.8).
//!
//! When the database still has the v1 `session` table, the server imports v1 sessions, messages and parts into
//! `session_v2` / `session_message` / `event_sequence` in the background (one transaction per session, resumable
//! through the KV cursor `migration.v1-v2`). Nothing is gated while it runs; the status is exposed through
//! `GET /api/experimental/migration/v1` ([`Importer::status`]).
//!
//! Output is byte-compatible with upstream: message `data` is serialized like `JSON.stringify` (JS number
//! formatting, integer-like keys first), IDs are reused from v1 and synthetic ones derived with the same SHA-256
//! scheme, and V1 rows are validated against the same `SessionV1.Info` / `SessionV1.Part` schemas.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context as _, anyhow};
use base64::Engine as _;
use oc_storage::Database;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

mod js;
mod migrate;
mod next_db;
mod schema;
mod session;
mod transform;

use js::{decode_uri_component, node_base64_decode, serialize_recent};
pub use js::{js_f64, js_number, js_stringify};
pub use migrate::synthetic_id;
use migrate::{
    legacy_tool_notice, migrate_error, migrate_file, migrate_tool, normalize_finish,
    unavailable_file,
};
use next_db::{count_next_sessions, import_next_database};
use session::{import_session, resolve_directory, stored_absolute_path};
pub use transform::transform_session;
use transform::{Msg, get_bool, get_obj, get_str, ptype};

pub const MIGRATION_STATE_KEY: &str = "migration.v1-v2";
const EVENT_DELETE_BATCH_SIZE: i64 = 1_000;
const GLOBAL_PROJECT: &str = "global";

// ---------------------------------------------------------------------------------------------------------------
// Status / runtime state
// ---------------------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    pub label: String,
    pub numerator: Option<u64>,
    pub denominator: Option<u64>,
}

impl Progress {
    fn label(label: &str) -> Self {
        Progress {
            label: label.into(),
            numerator: None,
            denominator: None,
        }
    }
    fn migrating(numerator: u64, denominator: u64) -> Self {
        Progress {
            label: "Migrating sessions".into(),
            numerator: Some(numerator),
            denominator: Some(denominator),
        }
    }
}

/// `V1Migration.Status`.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Required,
    Completed,
    Running(Progress),
    Error(String),
}

impl Status {
    /// Wire shape of `experimental.migration.v1.status`.
    pub fn to_json(&self) -> Value {
        match self {
            Status::Required => json!({"status": "required"}),
            Status::Completed => json!({"status": "completed"}),
            Status::Running(p) => {
                let mut progress = Map::new();
                progress.insert("label".into(), Value::from(p.label.clone()));
                if let Some(n) = p.numerator {
                    progress.insert("numerator".into(), Value::from(n));
                }
                if let Some(d) = p.denominator {
                    progress.insert("denominator".into(), Value::from(d));
                }
                json!({"status": "running", "progress": progress})
            }
            Status::Error(e) => json!({"status": "error", "error": e}),
        }
    }
}

#[derive(Clone, Debug)]
enum RuntimeState {
    Idle,
    Running(Progress),
    Error(String),
}

#[derive(Clone, Debug, PartialEq)]
enum MigrationState {
    Sessions { cursor: Option<String> },
    Completed,
}

/// Options for [`Importer::run`].
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The pre-split V2 database (`<data>/opencode-next.db` by default).
    pub next_database_path: Option<PathBuf>,
}

/// Module-level state of upstream's `v1-migration.bun.ts` (`runtimeState` + the run semaphore).
pub struct Importer {
    runtime: Mutex<RuntimeState>,
    lock: Mutex<()>,
}

impl Default for Importer {
    fn default() -> Self {
        Importer {
            runtime: Mutex::new(RuntimeState::Idle),
            lock: Mutex::new(()),
        }
    }
}

impl Importer {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The process-wide importer (upstream keeps the state at module level).
    pub fn global() -> Arc<Importer> {
        static GLOBAL: OnceLock<Arc<Importer>> = OnceLock::new();
        GLOBAL.get_or_init(Importer::new).clone()
    }

    /// `V1Migration.status()`.
    pub fn status(&self, db: &Database) -> anyhow::Result<Status> {
        if !db.with(has_legacy_sessions)? {
            return Ok(Status::Completed);
        }
        let state = db.with(|c| Ok(read_state(c)))??;
        match &*self.runtime.lock() {
            RuntimeState::Running(p) => return Ok(Status::Running(p.clone())),
            RuntimeState::Error(e) => return Ok(Status::Error(e.clone())),
            RuntimeState::Idle => {}
        }
        if state == Some(MigrationState::Completed) {
            return Ok(Status::Completed);
        }
        Ok(Status::Required)
    }

    /// `V1Migration.layer`: mark the import running and run it on a background thread. Never blocks the caller.
    pub fn start(self: &Arc<Self>, db: Database, data_dir: PathBuf) -> std::thread::JoinHandle<()> {
        *self.runtime.lock() = RuntimeState::Running(Progress::label("Clearing old events"));
        let this = self.clone();
        std::thread::Builder::new()
            .name("v1-import".into())
            .spawn(move || {
                let options = Options {
                    next_database_path: default_next_path(&data_dir),
                };
                match this.run(&db, &data_dir, &options) {
                    Ok(()) => *this.runtime.lock() = RuntimeState::Idle,
                    Err(e) => {
                        let text = error_text(&e);
                        tracing::error!(cause = %text, "V1 migration failed");
                        *this.runtime.lock() = RuntimeState::Error(text);
                    }
                }
            })
            .expect("spawn v1-import thread")
    }

    fn update_progress(&self, progress: Progress) {
        let mut rt = self.runtime.lock();
        if matches!(*rt, RuntimeState::Running(_)) {
            *rt = RuntimeState::Running(progress);
        }
    }

    fn increment_progress(&self, denominator: u64) {
        let mut rt = self.runtime.lock();
        if let RuntimeState::Running(p) = &*rt {
            let numerator = p.numerator.unwrap_or(0) + 1;
            *rt = RuntimeState::Running(Progress::migrating(numerator, denominator));
        }
    }

    /// `V1Migration.run()`: import everything that is left. `data_dir` is `Global.data`.
    pub fn run(&self, db: &Database, data_dir: &Path, options: &Options) -> anyhow::Result<()> {
        let _permit = self.lock.lock();
        let state = db.with(|c| Ok(read_state(c)))??;
        if state == Some(MigrationState::Completed) {
            return Ok(());
        }
        if !db.with(has_legacy_sessions)? {
            return Ok(());
        }
        let now = oc_storage::db::now_ms();
        let root = path_root(data_dir);
        db.with(|c| {
            c.execute(
                "INSERT OR IGNORE INTO project (id, worktree, time_created, time_updated, time_active, sandboxes)
                 VALUES (?, ?, ?, ?, ?, '[]')",
                params![GLOBAL_PROJECT, root, now, now, now],
            )
        })?;
        if state.is_none() {
            db.transaction(|tx| {
                loop {
                    let deleted = tx.execute(
                        "DELETE FROM event WHERE rowid IN (SELECT rowid FROM event LIMIT ?)",
                        [EVENT_DELETE_BATCH_SIZE],
                    )? as i64;
                    if deleted < EVENT_DELETE_BATCH_SIZE {
                        break;
                    }
                }
                let now = oc_storage::db::now_ms();
                tx.execute(
                    "INSERT INTO kv (key, value, time_created, time_updated) VALUES (?, ?, ?, ?)",
                    params![MIGRATION_STATE_KEY, r#"{"phase":"sessions"}"#, now, now],
                )?;
                Ok(())
            })?;
        }
        let next_path = options.next_database_path.as_deref();
        let source_total = count_next_sessions(next_path)?;
        let legacy_total: u64 = db
            .with(|c| c.query_row("SELECT COUNT(*) FROM session", [], |r| r.get::<_, i64>(0)))?
            as u64;
        let cursor = match &state {
            Some(MigrationState::Sessions { cursor }) => cursor.clone(),
            _ => None,
        };
        let migrated: u64 = match &cursor {
            Some(cursor) => db.with(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM session WHERE id >= ?",
                    [cursor],
                    |r| r.get::<_, i64>(0),
                )
            })? as u64,
            None => 0,
        };
        let denominator = source_total + legacy_total;
        self.update_progress(Progress::migrating(migrated, denominator));
        import_next_database(db, next_path, &mut |completed| {
            self.update_progress(Progress::migrating(migrated + completed, denominator));
        })?;
        self.update_progress(Progress::migrating(migrated + source_total, denominator));
        let mut projects: HashMap<String, String> = db.with(|c| {
            let mut s = c.prepare("SELECT id, worktree FROM project")?;

            s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<HashMap<_, _>>>()
        })?;
        let mut directories: HashMap<String, Option<Owner>> = HashMap::new();
        let mut lookup_timed_out = false;
        loop {
            let state = db.with(|c| Ok(read_state(c)))??;
            let cursor = match state {
                Some(MigrationState::Sessions { cursor }) => cursor,
                _ => None,
            };
            let next: Option<NextSession> = db.with(|c| {
                let sql = format!(
                    "SELECT id, project_id, workspace_id, directory, path, time_updated,
                       EXISTS (SELECT 1 FROM session_v2 WHERE session_v2.id = session.id) AS imported
                     FROM session {} ORDER BY id DESC LIMIT 1",
                    if cursor.is_some() { "WHERE id < ?1" } else { "" }
                );
                let read = |r: &rusqlite::Row| {
                    Ok(NextSession {
                        id: r.get(0)?,
                        project_id: r.get(1)?,
                        workspace_id: r.get(2)?,
                        directory: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                        path: r.get(4)?,
                        time_updated: r.get(5)?,
                        imported: r.get::<_, i64>(6)? != 0,
                    })
                };
                match &cursor {
                    None => c.query_row(&sql, [], read),
                    Some(cursor) => c.query_row(&sql, [cursor], read),
                }
                .optional()
            })?;
            let Some(next) = next else { break };
            let project_id = if projects.contains_key(&next.project_id) {
                next.project_id.clone()
            } else {
                GLOBAL_PROJECT.to_string()
            };
            // Legacy ACP sessions can store a cwd relative to an unknown process directory. Use the project
            // worktree instead, and leave the original V1 row intact.
            let directory =
                if next.directory.is_empty() || stored_absolute_path(&next.directory).is_some() {
                    next.directory.clone()
                } else {
                    let worktree = projects
                        .get(&project_id)
                        .cloned()
                        .unwrap_or_else(|| path_root(data_dir));
                    stored_absolute_path(&worktree).unwrap_or_default()
                };
            let unowned = project_id == GLOBAL_PROJECT
                && next.workspace_id.is_none()
                && !next.imported
                && directory == next.directory;
            if unowned && !lookup_timed_out && !directories.contains_key(&directory) {
                let resolved = resolve_directory(&directory);
                // One hung directory (e.g. a dead network mount) usually means more; leave the rest under global.
                if resolved.is_none() {
                    lookup_timed_out = true;
                    tracing::warn!(directory = %directory, "Stopped resolving V1 session directories after a timeout");
                }
                directories.insert(directory.clone(), resolved.flatten());
            }
            let owner = if unowned {
                directories.get(&directory).cloned().flatten()
            } else {
                None
            };
            let target = SessionTarget {
                directory: &directory,
                owner: owner.as_ref(),
                projects: &projects,
            };
            db.transaction(|tx| import_session(tx, &next, &target))?;
            if let Some(owner) = owner
                && !projects.contains_key(&owner.id)
            {
                projects.insert(owner.id.clone(), owner.canonical.clone());
            }
            self.increment_progress(denominator);
            std::thread::yield_now();
        }
        db.transaction(|tx| {
            let now = oc_storage::db::now_ms();
            tx.execute(
                "INSERT INTO kv (key, value, time_created, time_updated) VALUES (?1, ?2, ?3, ?3)
                 ON CONFLICT (key) DO UPDATE SET value = ?2, time_updated = ?3",
                params![MIGRATION_STATE_KEY, r#"{"phase":"completed"}"#, now],
            )?;
            Ok(())
        })?;
        Ok(())
    }
}

/// `errorText`: the message followed by `Caused by:` lines.
fn error_text(e: &anyhow::Error) -> String {
    let mut out = e.to_string();
    for cause in e.chain().skip(1) {
        out.push_str("\nCaused by: ");
        out.push_str(&cause.to_string());
    }
    out
}

/// `nextPath`: `<data>/opencode-next.db` unless the database is in memory.
pub fn default_next_path(data_dir: &Path) -> Option<PathBuf> {
    if std::env::var("OPENCODE_DB").ok().as_deref() == Some(":memory:") {
        return None;
    }
    Some(data_dir.join("opencode-next.db"))
}

/// `path.parse(dir).root`: the prefix (`C:`, `\\server\share`) and the separator after it, as written.
fn path_root(dir: &Path) -> String {
    use std::path::Component;
    let text = dir.to_string_lossy();
    let mut root = String::new();
    if let Some(Component::Prefix(p)) = dir.components().next() {
        root.push_str(&p.as_os_str().to_string_lossy());
    }
    if let Some(separator) = text[root.len()..]
        .chars()
        .next()
        .filter(|c| *c == '/' || std::path::is_separator(*c))
    {
        root.push(separator);
    }
    root
}

fn has_legacy_sessions(c: &Connection) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'session'",
        [],
        |_| Ok(()),
    )
    .optional()
    .map(|r| r.is_some())
}

/// `readState` + `parseState`. A value that is not valid JSON fails like drizzle's JSON column decoding.
fn read_state(c: &Connection) -> anyhow::Result<Option<MigrationState>> {
    let raw: Option<String> = c
        .query_row(
            "SELECT value FROM kv WHERE key = ?",
            [MIGRATION_STATE_KEY],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = raw else { return Ok(None) };
    let value: Value = serde_json::from_str(&raw).context("JSON Parse error")?;
    let Some(obj) = value.as_object() else {
        return Ok(None);
    };
    let Some(phase) = obj.get("phase") else {
        return Ok(None);
    };
    if phase == "completed" {
        return Ok(Some(MigrationState::Completed));
    }
    if phase != "sessions" {
        return Ok(None);
    }
    match obj.get("cursor") {
        None => Ok(Some(MigrationState::Sessions { cursor: None })),
        Some(Value::String(s)) => Ok(Some(MigrationState::Sessions {
            cursor: Some(s.clone()),
        })),
        Some(_) => Ok(None),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// One V1 session
// ---------------------------------------------------------------------------------------------------------------

/// A `session_v2` row as far as [`transform_session`] needs it.
#[derive(Clone, Debug, Default)]
pub struct SessionRow {
    pub id: String,
    pub agent: Option<String>,
    /// The parsed `model` JSON column.
    pub model: Option<Value>,
    pub time_updated: i64,
}

#[derive(Clone, Debug)]
pub struct SourceMessage {
    pub id: String,
    pub session_id: String,
    pub time_created: i64,
    pub time_updated: i64,
    pub data: String,
}

#[derive(Clone, Debug)]
pub struct SourcePart {
    pub id: String,
    pub message_id: String,
    pub session_id: String,
    pub time_created: i64,
    pub time_updated: i64,
    pub data: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MessageRow {
    pub id: String,
    pub session_id: String,
    pub r#type: String,
    pub seq: i64,
    pub time_created: i64,
    pub time_updated: i64,
    pub data: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionUpdate {
    pub agent: Option<String>,
    pub model: Option<Value>,
    pub cost: f64,
    pub tokens_input: f64,
    pub tokens_output: f64,
    pub tokens_reasoning: f64,
    pub tokens_cache_read: f64,
    pub tokens_cache_write: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Warning {
    pub reason: &'static str,
    pub session_id: String,
    pub message_id: Option<String>,
    pub part_id: Option<String>,
    pub observed_type: Option<String>,
}

#[derive(Clone, Debug)]
pub struct TransformResult {
    pub messages: Vec<MessageRow>,
    pub session: SessionUpdate,
    pub watermark: i64,
    pub warnings: Vec<Warning>,
}

const SESSION_JSON_COLUMNS: [&str; 6] = [
    "fork_boundary",
    "summary_diffs",
    "metadata",
    "revert",
    "permission",
    "model",
];

/// The next legacy session row to import.
struct NextSession {
    id: String,
    project_id: String,
    workspace_id: Option<String>,
    directory: String,
    path: Option<String>,
    time_updated: i64,
    /// Already stored in `session_v2` (an earlier V2 import kept it).
    imported: bool,
}

/// The V2 project that owns a V1 global session's directory, found without persisting it.
#[derive(Clone, Debug)]
struct Owner {
    id: String,
    canonical: String,
    vcs: Option<&'static str>,
    /// The directory relative to the project's worktree, `/`-separated.
    path: String,
}

struct SessionTarget<'a> {
    /// The session directory (a relative V1 cwd replaced by the project worktree).
    directory: &'a str,
    owner: Option<&'a Owner>,
    projects: &'a HashMap<String, String>,
}

#[cfg(test)]
mod tests;
