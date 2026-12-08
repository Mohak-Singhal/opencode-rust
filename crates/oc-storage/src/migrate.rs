//! Migration bootstrap/upgrade (`core/src/database/migration.ts`).

use std::collections::HashSet;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};

use crate::db::{Database, now_ms};

pub const SCHEMA: &str = include_str!("../../../assets/sql/schema.sql");
const IDS: &str = include_str!("../../../assets/sql/migration_ids.txt");
const PREVIOUS_V2_MARKER: &str = "20260730195856_optional_session_title";

pub fn ids() -> Vec<&'static str> {
    IDS.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect()
}

include!(concat!(env!("OUT_DIR"), "/migrations.rs"));

fn statements(sql: &str) -> Vec<&str> {
    sql.split("\n--> statement-breakpoint\n")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

fn tables(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND substr(name, 1, 1) <> '_'",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect()
}

pub fn apply(db: &Database, data_dir: Option<&Path>) -> anyhow::Result<()> {
    let existing = db.with(|c| tables(c))?;
    if existing.iter().any(|t| t == "session" || t == "session_v2") {
        return apply_only(db, data_dir);
    }
    if !existing.is_empty() {
        anyhow::bail!("Database is not empty and has no session table");
    }
    db.transaction(|c| {
        c.execute_batch(SCHEMA)?;
        // 2.2.7 (#62568): a fresh database imports the legacy `auth.json` too.
        if let Some(dir) = data_dir {
            import_legacy_credentials(c, &dir.join("auth.json"))?;
        }
        c.execute_batch(
            "CREATE TABLE \"migration\" (id TEXT PRIMARY KEY, time_completed INTEGER NOT NULL)",
        )?;
        let now = now_ms();
        for id in ids() {
            c.execute(
                "INSERT INTO migration (id, time_completed) VALUES (?, ?)",
                params![id, now],
            )?;
        }
        Ok(())
    })
}

fn completed(c: &Connection) -> rusqlite::Result<HashSet<String>> {
    let mut stmt = c.prepare("SELECT id FROM migration")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect()
}

fn apply_only(db: &Database, data_dir: Option<&Path>) -> anyhow::Result<()> {
    db.with(|c| c.execute_batch("CREATE TABLE IF NOT EXISTS \"migration\" (id TEXT PRIMARY KEY, time_completed INTEGER NOT NULL)"))?;
    let mut done = db.with(completed)?;
    if done.is_empty() {
        seed_from_drizzle(db)?;
        done = db.with(completed)?;
    }
    for (id, sql) in MIGRATIONS {
        if done.contains(*id) {
            continue;
        }
        let fk_off = *id == "20260823191254_nullable_workspace_binding";
        if fk_off {
            db.with(|c| c.execute_batch("PRAGMA foreign_keys = OFF"))?;
        }
        let result = db.transaction(|c| {
            run_migration(c, id, sql, data_dir)?;
            c.execute(
                "INSERT INTO migration (id, time_completed) VALUES (?, ?)",
                params![id, now_ms()],
            )?;
            Ok(())
        });
        if fk_off {
            db.with(|c| c.execute_batch("PRAGMA foreign_keys = ON"))?;
        }
        result?;
        tracing::info!(id = *id, "applied migration");
    }
    Ok(())
}

fn seed_from_drizzle(db: &Database) -> anyhow::Result<()> {
    db.transaction(|c| {
        let exists: bool = c
            .query_row("SELECT 1 FROM sqlite_master WHERE type='table' AND name='__drizzle_migrations'", [], |_| Ok(()))
            .optional()?
            .is_some();
        if !exists {
            return Ok(());
        }
        let has_name = {
            let mut s = c.prepare("PRAGMA table_info(`__drizzle_migrations`)")?;
            let cols = s.query_map([], |r| r.get::<_, String>(1))?.collect::<rusqlite::Result<Vec<_>>>()?;
            cols.iter().any(|n| n == "name")
        };
        let now = now_ms();
        if has_name {
            c.execute(
                "INSERT OR IGNORE INTO migration (id, time_completed) SELECT name, ? FROM __drizzle_migrations WHERE name IS NOT NULL",
                params![now],
            )?;
            return Ok(());
        }
        let mut s = c.prepare(
            "SELECT created_at, strftime('%Y%m%d%H%M%S', created_at / 1000, 'unixepoch') AS prefix FROM __drizzle_migrations WHERE created_at IS NOT NULL",
        )?;
        let rows = s
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (created, prefix) in rows {
            let Some(id) = ids().into_iter().find(|id| id.starts_with(&format!("{prefix}_"))) else {
                anyhow::bail!("Legacy migration timestamp {created} does not match any known migration");
            };
            c.execute("INSERT OR IGNORE INTO migration (id, time_completed) VALUES (?, ?)", params![id, now])?;
        }
        Ok(())
    })
}

fn run_migration(
    c: &Connection,
    id: &str,
    sql: &str,
    data_dir: Option<&Path>,
) -> anyhow::Result<()> {
    let stmts = statements(sql);
    match id {
        "20260511173437_session-metadata" => {
            let mut s = c.prepare("PRAGMA table_info(`session`)")?;
            let cols = s
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if cols.iter().any(|n| n == "metadata") {
                return Ok(());
            }
            for st in stmts {
                c.execute_batch(st)?;
            }
        }
        "20260804233008_loose_psylocke" => {
            let marker = c
                .query_row(
                    "SELECT id FROM migration WHERE id = ?",
                    [PREVIOUS_V2_MARKER],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            let (alt, main) = stmts.split_at(12);
            if marker {
                let v1_only = c
                    .query_row(
                        "SELECT 1 FROM message WHERE NOT EXISTS (SELECT 1 FROM session_message WHERE session_message.session_id = message.session_id) LIMIT 1",
                        [],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
                if v1_only {
                    anyhow::bail!("Previous V2 database contains V1-only session history");
                }
                for st in alt {
                    c.execute_batch(st)?;
                }
            } else {
                for st in main {
                    c.execute_batch(st)?;
                }
            }
        }
        "20260805200742_import_legacy_credentials" => {
            if let Some(dir) = data_dir {
                import_legacy_credentials(c, &dir.join("auth.json"))?;
            }
        }
        _ => {
            for st in stmts {
                c.execute_batch(st)?;
            }
        }
    }
    Ok(())
}

fn method_id(integration: &str) -> &'static str {
    match integration {
        "openai" => "chatgpt-browser",
        "github-copilot" | "opencode" | "xai" => "device",
        _ => "oauth",
    }
}

pub fn import_legacy_credentials(c: &Connection, file: &Path) -> anyhow::Result<()> {
    use serde_json::{Map, Value, json};
    let Ok(content) = std::fs::read_to_string(file) else {
        return Ok(());
    };
    let input: Option<Value> = serde_json::from_str(&content).ok();
    let Some(Value::Object(input)) = input else {
        tracing::warn!(path = %file.display(), "Skipped legacy credential file that is not a JSON object");
        return Ok(());
    };
    let mut origins: Vec<String> = Vec::new();
    for (id, raw) in input {
        let Some(obj) = raw.as_object() else { continue };
        let s = |k: &str| obj.get(k).and_then(Value::as_str).map(str::to_string);
        let kind = s("type").unwrap_or_default();
        let credential = match kind.as_str() {
            "api" => {
                let Some(key) = s("key") else { continue };
                let metadata = obj.get("metadata").filter(|m| {
                    m.as_object()
                        .is_some_and(|m| m.values().all(Value::is_string))
                });
                if obj.get("metadata").is_some() && metadata.is_none() {
                    continue;
                }
                let mut v = Map::new();
                v.insert("type".into(), json!("key"));
                v.insert("key".into(), json!(key));
                if let Some(m) = metadata {
                    v.insert("metadata".into(), m.clone());
                }
                Value::Object(v)
            }
            "wellknown" => {
                let (Some(_), Some(token)) = (s("key"), s("token")) else {
                    continue;
                };
                json!({"type": "key", "key": token})
            }
            "oauth" => {
                let (Some(refresh), Some(access)) = (s("refresh"), s("access")) else {
                    continue;
                };
                let Some(expires) = obj.get("expires").and_then(Value::as_u64) else {
                    continue;
                };
                let account = s("accountId").filter(|v| !v.is_empty());
                let enterprise = s("enterpriseUrl").filter(|v| !v.is_empty());
                let integration = id.trim_end_matches('/');
                let mut v = Map::new();
                v.insert("type".into(), json!("oauth"));
                v.insert("methodID".into(), json!(method_id(integration)));
                v.insert("refresh".into(), json!(refresh));
                v.insert("access".into(), json!(access));
                v.insert("expires".into(), json!(expires));
                if account.is_some() || enterprise.is_some() {
                    let mut m = Map::new();
                    if let Some(a) = account {
                        m.insert("accountID".into(), json!(a));
                    }
                    if let Some(e) = enterprise {
                        m.insert("enterpriseUrl".into(), json!(e));
                    }
                    v.insert("metadata".into(), Value::Object(m));
                }
                Value::Object(v)
            }
            _ => continue,
        };
        let integration = id.trim_end_matches('/').to_string();
        if integration.is_empty() {
            continue;
        }
        if kind == "wellknown" {
            origins.push(integration.clone());
        }
        let exists = c
            .query_row(
                "SELECT id FROM credential WHERE integration_id = ?",
                [&integration],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if exists {
            continue;
        }
        let label = if kind == "oauth" { "OAuth" } else { "API key" };
        let now = now_ms();
        c.execute(
            "INSERT INTO credential (id, integration_id, label, value, time_created, time_updated) VALUES (?, ?, ?, ?, ?, ?)",
            params![oc_schema::id::credential(), integration, label, credential.to_string(), now, now],
        )?;
    }
    if origins.is_empty() {
        return Ok(());
    }
    let stored: Option<String> = c
        .query_row(
            "SELECT value FROM kv WHERE key = 'wellknown:sources'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let mut current: Vec<String> = stored
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_array().cloned())
        .map(|a| {
            a.into_iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    for o in origins {
        if !current.contains(&o) {
            current.push(o);
        }
    }
    let now = now_ms();
    c.execute(
        "INSERT INTO kv (key, value, time_created, time_updated) VALUES ('wellknown:sources', ?, ?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value, time_updated = excluded.time_updated",
        params![serde_json::to_string(&current)?, now, now],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // The column order a database upgraded through the migrations ends up with:
    // `artifact-provider` appends visibility/destination/manifest/receipt, and
    // `codemode_repl_metadata` appends metadata after time_updated. A fresh
    // database must present exactly the same order.
    const ARTIFACT_COLUMNS: &[&str] = &[
        "id",
        "project_id",
        "session_id",
        "directory",
        "provider",
        "title",
        "entry",
        "url",
        "time_created",
        "time_updated",
        "visibility",
        "destination",
        "manifest",
        "receipt",
    ];
    const CODEMODE_REPL_SESSION_COLUMNS: &[&str] = &[
        "session_id",
        "visible_seq",
        "root_blob",
        "bytes",
        "time_updated",
        "metadata",
    ];
    const NEW_IDS: &[&str] = &[
        "20261125001949_artifact",
        "20261125002931_artifact-provider",
        "20261206024613_codemode_repl",
        "20261206082423_codemode_repl_metadata",
    ];

    #[derive(Debug, PartialEq)]
    struct ArtifactRow {
        id: String,
        project_id: String,
        session_id: Option<String>,
        directory: String,
        provider: String,
        title: String,
        entry: String,
        url: String,
        visibility: Option<String>,
        destination: Option<String>,
        manifest: String,
        receipt: Option<String>,
        time_created: i64,
        time_updated: i64,
    }

    fn column_names(db: &Database, table: &str) -> Vec<String> {
        db.with(|c| {
            let mut stmt = c.prepare(&format!("PRAGMA table_info(`{table}`)"))?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap()
    }

    fn object_exists(db: &Database, kind: &str, name: &str) -> bool {
        db.with(|c| {
            c.query_row(
                "SELECT 1 FROM sqlite_master WHERE type = ?1 AND name = ?2",
                params![kind, name],
                |_| Ok(()),
            )
            .optional()
        })
        .unwrap()
        .is_some()
    }

    #[test]
    fn migration_fresh_database_has_artifact_and_codemode_repl_schema() {
        let db = Database::memory().unwrap();
        assert_eq!(ids().len(), 74, "fresh schema covers all 74 migrations");
        let pos = |id: &str| ids().iter().position(|x| *x == id).unwrap();
        assert!(pos("20261123115523_space") < pos("20261125001949_artifact"));
        assert!(pos("20261125001949_artifact") < pos("20261125002931_artifact-provider"));
        assert!(
            pos("20261125002931_artifact-provider") < pos("20261130201611_blob_catalog"),
            "the Nov 25 artifact migrations sort before the Dec blob_catalog migration"
        );
        assert!(
            pos("20261203211648_session_parent_time_updated") < pos("20261206024613_codemode_repl")
        );
        assert_eq!(pos("20261206082423_codemode_repl_metadata"), 73);

        for table in [
            "artifact",
            "codemode_repl_blob_ref",
            "codemode_repl_blob",
            "codemode_repl_session",
        ] {
            assert!(object_exists(&db, "table", table), "{table} table exists");
        }
        for index in [
            "artifact_project_idx",
            "artifact_session_idx",
            "codemode_repl_blob_ref_hash_idx",
        ] {
            assert!(object_exists(&db, "index", index), "{index} index exists");
        }
        assert_eq!(column_names(&db, "artifact"), ARTIFACT_COLUMNS);
        assert_eq!(
            column_names(&db, "codemode_repl_session"),
            CODEMODE_REPL_SESSION_COLUMNS,
            "metadata replaced mode_key/binding_names and sorts last"
        );
        assert_eq!(
            column_names(&db, "codemode_repl_blob"),
            ["hash", "bytes", "data"]
        );
        assert_eq!(
            column_names(&db, "codemode_repl_blob_ref"),
            ["session_id", "hash"]
        );

        // The manifest default from `artifact-provider` applies on a fresh row.
        db.with(|c| {
            c.execute(
                "INSERT INTO artifact (id, project_id, directory, provider, title, entry, url, time_created, time_updated) VALUES ('art_fresh', 'prj_1', '/work', 'local', 'Fresh', 'index.html', 'https://example.test/art_fresh', 1, 2)",
                [],
            )
        })
        .unwrap();
        let manifest: String = db
            .with(|c| {
                c.query_row(
                    "SELECT manifest FROM artifact WHERE id = 'art_fresh'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(manifest, r#"{"spa":false,"bindings":[],"crons":[]}"#);

        let applied: i64 = db
            .with(|c| c.query_row("SELECT COUNT(*) FROM migration", [], |r| r.get(0)))
            .unwrap();
        assert_eq!(applied, 74);
    }

    #[test]
    fn migration_upgrade_from_70_state_backfills_artifacts_and_applies_codemode_repl() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "PRAGMA foreign_keys = ON;
                 CREATE TABLE session_v2 (id text PRIMARY KEY);
                 CREATE TABLE kv (
                   key text PRIMARY KEY,
                   value text NOT NULL,
                   time_created integer NOT NULL,
                   time_updated integer NOT NULL
                 );
                 CREATE TABLE migration (id TEXT PRIMARY KEY, time_completed INTEGER NOT NULL);",
            )
            .unwrap();
            conn.execute("INSERT INTO session_v2 (id) VALUES ('ses_1')", [])
                .unwrap();
            // A database already at the 70-migration state: every migration
            // except the four being ported is recorded as completed.
            for id in ids().into_iter().filter(|id| !NEW_IDS.contains(id)) {
                conn.execute(
                    "INSERT INTO migration (id, time_completed) VALUES (?, 1)",
                    params![id],
                )
                .unwrap();
            }
            // `artifact:item:<id>` KV records (console, local and a provider
            // with no declared audience), plus near misses that the range
            // predicate must leave alone: `artifact:itemX` would match a
            // `artifact:item_` LIKE pattern and sits above the `;` bound,
            // `artifact:item;decoy` is the exclusive upper bound plus a suffix.
            let kv_rows: &[(&str, &str)] = &[
                (
                    "artifact:item:art_console",
                    r#"{"projectID":"prj_1","directory":"/work/console","info":{"id":"art_console","sessionID":"ses_1","provider":"console","title":"Console Artifact","entry":"index.html","url":"https://console.example/art_console","time":{"created":111,"updated":222}}}"#,
                ),
                (
                    "artifact:item:art_local",
                    r#"{"projectID":"prj_1","directory":"/work/local","info":{"id":"art_local","sessionID":"ses_1","provider":"local","title":"Local Artifact","entry":"main.html","url":"https://local.example/art_local","time":{"created":333,"updated":444}}}"#,
                ),
                (
                    "artifact:item:art_other",
                    r#"{"projectID":"prj_2","directory":"/work/other","info":{"id":"art_other","provider":"custom","title":"Other Artifact","entry":"other.html","url":"https://other.example/art_other","time":{"created":555,"updated":666}}}"#,
                ),
                (
                    "artifact:itemX",
                    r#"{"projectID":"prj_9","directory":"/work/decoy","info":{"id":"art_decoy","sessionID":"ses_1","provider":"local","title":"Decoy","entry":"decoy.html","url":"https://decoy.example/art_decoy","time":{"created":777,"updated":888}}}"#,
                ),
                (
                    "artifact:item;decoy",
                    r#"{"projectID":"prj_9","directory":"/work/decoy2","info":{"id":"art_decoy2","sessionID":"ses_1","provider":"console","title":"Decoy2","entry":"decoy2.html","url":"https://decoy.example/art_decoy2","time":{"created":999,"updated":1000}}}"#,
                ),
                ("unrelated", r#"{"keep":true}"#),
            ];
            for (key, value) in kv_rows {
                conn.execute(
                    "INSERT INTO kv (key, value, time_created, time_updated) VALUES (?, ?, 1, 1)",
                    params![key, value],
                )
                .unwrap();
            }
        }

        let db = Database::open(&path, dir.path()).unwrap();

        // Backfilled artifact rows, in id order.
        let artifacts: Vec<ArtifactRow> = db
            .with(|c| {
                let mut stmt = c.prepare(
                    "SELECT id, project_id, session_id, directory, provider, title, entry, url, \
                     visibility, destination, manifest, receipt, time_created, time_updated \
                     FROM artifact ORDER BY id",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok(ArtifactRow {
                        id: r.get(0)?,
                        project_id: r.get(1)?,
                        session_id: r.get(2)?,
                        directory: r.get(3)?,
                        provider: r.get(4)?,
                        title: r.get(5)?,
                        entry: r.get(6)?,
                        url: r.get(7)?,
                        visibility: r.get(8)?,
                        destination: r.get(9)?,
                        manifest: r.get(10)?,
                        receipt: r.get(11)?,
                        time_created: r.get(12)?,
                        time_updated: r.get(13)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap();
        let manifest = r#"{"spa":false,"bindings":[],"crons":[]}"#.to_string();
        let row = |id: &str,
                   project_id: &str,
                   session_id: Option<&str>,
                   directory: &str,
                   provider: &str,
                   title: &str,
                   entry: &str,
                   url: &str,
                   visibility: Option<&str>,
                   destination: Option<&str>,
                   time_created: i64,
                   time_updated: i64| ArtifactRow {
            id: id.to_string(),
            project_id: project_id.to_string(),
            session_id: session_id.map(str::to_string),
            directory: directory.to_string(),
            provider: provider.to_string(),
            title: title.to_string(),
            entry: entry.to_string(),
            url: url.to_string(),
            visibility: visibility.map(str::to_string),
            destination: destination.map(str::to_string),
            manifest: manifest.clone(),
            receipt: None,
            time_created,
            time_updated,
        };
        assert_eq!(
            artifacts,
            vec![
                row(
                    "art_console",
                    "prj_1",
                    Some("ses_1"),
                    "/work/console",
                    "console",
                    "Console Artifact",
                    "index.html",
                    "https://console.example/art_console",
                    Some("private"),
                    None,
                    111,
                    222
                ),
                row(
                    "art_local",
                    "prj_1",
                    Some("ses_1"),
                    "/work/local",
                    "local",
                    "Local Artifact",
                    "main.html",
                    "https://local.example/art_local",
                    Some("local"),
                    Some("local"),
                    333,
                    444
                ),
                row(
                    "art_other",
                    "prj_2",
                    None,
                    "/work/other",
                    "custom",
                    "Other Artifact",
                    "other.html",
                    "https://other.example/art_other",
                    None,
                    None,
                    555,
                    666
                ),
            ],
            "console -> private, local -> local/local, other providers untouched, manifest defaulted"
        );

        // In-range KV rows are deleted; near misses and unrelated keys remain.
        let keys: Vec<String> = db
            .with(|c| {
                let mut stmt = c.prepare("SELECT key FROM kv ORDER BY key")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap();
        assert_eq!(keys, ["artifact:item;decoy", "artifact:itemX", "unrelated"]);

        // Migrated column order (ALTER-appended columns last), and it must
        // equal the fresh schema's column order for every new table.
        assert_eq!(column_names(&db, "artifact"), ARTIFACT_COLUMNS);
        assert_eq!(
            column_names(&db, "codemode_repl_session"),
            CODEMODE_REPL_SESSION_COLUMNS
        );
        let fresh = Database::memory().unwrap();
        for table in [
            "artifact",
            "codemode_repl_blob_ref",
            "codemode_repl_blob",
            "codemode_repl_session",
        ] {
            assert_eq!(
                column_names(&db, table),
                column_names(&fresh, table),
                "fresh and upgraded column order match for {table}"
            );
        }
        for index in [
            "artifact_project_idx",
            "artifact_session_idx",
            "codemode_repl_blob_ref_hash_idx",
        ] {
            assert!(object_exists(&db, "index", index), "{index} index exists");
        }

        // codemode_repl takes the final shape: metadata is writable, the
        // dropped mode_key/binding_names are gone, the session FK holds.
        db.with(|c| {
            c.execute(
                "INSERT INTO codemode_repl_blob (hash, bytes, data) VALUES ('h1', 1, X'00')",
                [],
            )?;
            c.execute(
                "INSERT INTO codemode_repl_session (session_id, visible_seq, root_blob, bytes, time_updated, metadata) VALUES ('ses_1', 1, X'00', 1, 42, '{\"k\":1}')",
                [],
            )?;
            c.execute(
                "INSERT INTO codemode_repl_blob_ref (session_id, hash) VALUES ('ses_1', 'h1')",
                [],
            )
        })
        .unwrap();
        let metadata: String = db
            .with(|c| {
                c.query_row(
                    "SELECT metadata FROM codemode_repl_session WHERE session_id = 'ses_1'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(metadata, r#"{"k":1}"#);
        let bogus = db.with(|c| {
            c.execute(
                "INSERT INTO codemode_repl_blob_ref (session_id, hash) VALUES ('ses_missing', 'h1')",
                [],
            )
        });
        assert!(
            bogus.is_err(),
            "codemode_repl_blob_ref FK rejects a missing session"
        );

        let applied: i64 = db
            .with(|c| c.query_row("SELECT COUNT(*) FROM migration", [], |r| r.get(0)))
            .unwrap();
        assert_eq!(applied, 74);
        for id in NEW_IDS {
            let present: i64 = db
                .with(|c| {
                    c.query_row(
                        "SELECT COUNT(*) FROM migration WHERE id = ?1",
                        params![id],
                        |r| r.get(0),
                    )
                })
                .unwrap();
            assert_eq!(present, 1, "{id} recorded as applied");
        }
    }
}
