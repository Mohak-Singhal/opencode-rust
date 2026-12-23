//! Unit tests for migrations: a fresh database and one upgraded from the migration-70 state end with the
//! same artifact and codemode REPL schema.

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
fn removed_env_secret_values_are_cleared_on_upgrade() {
    const ID: &str = "20261220221803_clear_env_secret";
    let db = Database::memory().unwrap();
    db.with(|c| {
        c.execute("DELETE FROM migration WHERE id = ?", [ID])?;
        c.execute(
            "INSERT INTO env_secret (id, name, scope, scope_key, project_id, value, time_created, time_updated) VALUES ('env_1', 'TOKEN', 'global', 'global', NULL, 'plaintext-secret', 1, 1)",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    apply(&db, None).unwrap();

    let count = db
        .with(|c| {
            c.query_row("SELECT COUNT(*) FROM env_secret", [], |r| {
                r.get::<_, i64>(0)
            })
        })
        .unwrap();
    assert_eq!(
        count, 0,
        "retired experiment values must not survive an upgrade"
    );
}

#[test]
fn migration_fresh_database_has_artifact_and_codemode_repl_schema() {
    let db = Database::memory().unwrap();
    assert_eq!(
        ids().len(),
        80,
        "fresh schema covers all upstream v2.6.7 migrations plus the local suspended-run migration"
    );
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
    assert_eq!(applied, 80);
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
    assert_eq!(applied, 80);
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
