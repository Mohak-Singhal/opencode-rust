//! The process-wide SQLite connection (`core/src/database/sqlite.ts`): opening, owner-only permissions and
//! serialized access through closures and transactions.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use rusqlite::Connection;

/// One connection per process, all statements serialized (`core/src/database/sqlite.ts`).
#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
    pub path: PathBuf,
}

pub fn now_ms() -> i64 {
    oc_schema::id::now_ms() as i64
}

#[cfg(unix)]
fn restrict_to_owner(path: &Path) {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if !path.exists() {
        let _ = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(path);
    }
    for suffix in ["", "-wal", "-shm"] {
        let p = PathBuf::from(format!("{}{}", path.display(), suffix));
        if p.exists() {
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
        }
    }
}
#[cfg(not(unix))]
fn restrict_to_owner(_: &Path) {}

impl Database {
    pub fn open(path: &Path, data_dir: &Path) -> anyhow::Result<Self> {
        Self::open_in(path, Some(data_dir))
    }

    /// `data_dir` is where the legacy `auth.json` is imported from; `None` imports nothing.
    fn open_in(path: &Path, data_dir: Option<&Path>) -> anyhow::Result<Self> {
        let conn = if path == Path::new(":memory:") {
            Connection::open_in_memory()?
        } else {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            restrict_to_owner(path);
            Connection::open(path)?
        };
        // Cache sized for RAM first: -16000 KiB (16 MiB) caps the page cache far below
        // the old 62.5 MiB ceiling; measured on a 101 MiB synthetic DB, indexed reads
        // cost ~0.2 ms/query more warm-cache while worst-case RSS drops ~50 MiB.
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA cache_size = -16000;",
        )?;
        // 2.4.1 (#64532): no `PRAGMA wal_checkpoint(PASSIVE)` on open.
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let db = Database {
            conn: Arc::new(Mutex::new(conn)),
            path: path.to_path_buf(),
        };
        // 2.3.1: only a database file the user opens imports their legacy `auth.json`; an in-memory one belongs to
        // embedders and tests, which must not pick up the user's credentials.
        let data_dir = data_dir.filter(|_| path != Path::new(":memory:"));
        crate::migrate::apply(&db, data_dir)?;
        if path != Path::new(":memory:") {
            restrict_to_owner(path);
        }
        Ok(db)
    }

    pub fn memory() -> anyhow::Result<Self> {
        Self::open_in(Path::new(":memory:"), None)
    }

    /// Run `f` with exclusive access to the connection.
    pub fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> anyhow::Result<T> {
        let conn = self.conn.lock();
        Ok(f(&conn)?)
    }

    /// `BEGIN DEFERRED` transaction.
    pub fn transaction<T>(
        &self,
        f: impl FnOnce(&Connection) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        self.tx("BEGIN DEFERRED", f)
    }

    /// `BEGIN IMMEDIATE` transaction (durable event commits).
    pub fn immediate<T>(
        &self,
        f: impl FnOnce(&Connection) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        self.tx("BEGIN IMMEDIATE", f)
    }

    fn tx<T>(
        &self,
        begin: &str,
        f: impl FnOnce(&Connection) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let conn = self.conn.lock();
        conn.execute_batch(begin)?;
        match f(&conn) {
            Ok(v) => {
                if let Err(e) = conn.execute_batch("COMMIT") {
                    // SQLite keeps the transaction open after some commit failures.
                    let _ = conn.execute_batch("ROLLBACK");
                    return Err(e.into());
                }
                Ok(v)
            }
            Err(e) => {
                // After errors such as SQLITE_FULL, SQLite rolls the whole transaction back itself, so this rollback
                // has nothing to undo and fails: the body's error is reported, never the rollback's.
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::OptionalExtension;

    fn seed_kv(db: &Database) {
        db.with(|c| {
            c.execute(
                "INSERT INTO kv (key, value, time_created, time_updated) VALUES ('probe', 'wal-survivor', 1, 1)",
                [],
            )
        })
        .unwrap();
    }

    fn kv_value(db: &Database) -> Option<String> {
        db.with(|c| {
            c.query_row("SELECT value FROM kv WHERE key = 'probe'", [], |r| r.get(0))
                .optional()
        })
        .unwrap()
    }

    fn integrity_ok(db: &Database) -> bool {
        db.with(|c| c.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)))
            .map(|v| v == "ok")
            .unwrap_or(false)
    }

    /// Copy the database trio (or only the main file) while the writer stays open,
    /// as a backup taken after an abrupt process exit would see them.
    fn copy_db(src: &Path, dst: &Path, with_wal: bool) {
        std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
        std::fs::copy(src, dst).unwrap();
        if with_wal {
            for suffix in ["-wal", "-shm"] {
                let from = PathBuf::from(format!("{}{suffix}", src.display()));
                if from.exists() {
                    std::fs::copy(&from, PathBuf::from(format!("{}{suffix}", dst.display())))
                        .unwrap();
                }
            }
        }
    }

    /// The main file holds little more than page 1 while writes live in the WAL
    /// (the app never checkpoints on open, and `process::exit` skips destructors).
    /// SQLite replays page 1 from the WAL, so a corrupted main header recovers
    /// fully when the WAL is present — verified against the release binary.
    #[test]
    fn wal_recovers_when_main_header_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("opencode.db");
        let db = Database::open(&src, dir.path()).unwrap();
        seed_kv(&db);

        let dst_dir = dir.path().join("copy");
        let dst = dst_dir.join("opencode.db");
        copy_db(&src, &dst, true);
        drop(db);

        let mut bytes = std::fs::read(&dst).unwrap();
        bytes[..16].copy_from_slice(b"CORRUPTEDNOTSQLI");
        std::fs::write(&dst, &bytes).unwrap();

        let recovered = Database::open(&dst, &dst_dir).unwrap();
        assert!(
            integrity_ok(&recovered),
            "recovered database must pass integrity_check"
        );
        assert_eq!(kv_value(&recovered).as_deref(), Some("wal-survivor"));
    }

    /// A fresh database with no WAL to recover from is a hard error, never a
    /// silent empty database.
    #[test]
    fn fresh_corrupt_database_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.db");
        std::fs::write(&path, b"CORRUPTEDNOTSQLITE".repeat(100)).unwrap();
        assert!(Database::open(&path, dir.path()).is_err());
    }

    /// Pins the backup contract: copying only the main file (the common mistake)
    /// loses every record still only in the WAL, silently and with integrity_ok.
    /// Backups must copy the `-wal`/`-shm` trio (or checkpoint first).
    #[test]
    fn db_only_copy_drops_uncheckpointed_wal_rows() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("opencode.db");
        let db = Database::open(&src, dir.path()).unwrap();
        seed_kv(&db);

        let dst_dir = dir.path().join("copy");
        let dst = dst_dir.join("opencode.db");
        copy_db(&src, &dst, false);
        drop(db);

        let reopened = Database::open(&dst, &dst_dir).unwrap();
        assert!(integrity_ok(&reopened));
        assert_eq!(
            kv_value(&reopened),
            None,
            "uncheckpointed WAL rows are not in a .db-only copy"
        );
    }
}
