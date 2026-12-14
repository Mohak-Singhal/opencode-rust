//! Content-addressed blob store (packages/core/src/blob-store.ts).
//!
//! Every blob is a file under <data>/blobs, named by the SHA-256 of its bytes and shared by blobs with the same
//! bytes; the blob_v2 table holds what is known about each blob. The ID names one immutable sequence of bytes,
//! so content can serve ranges straight from the file and cache forever.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use oc_storage::Database;
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::blob::{BlobAudio, BlobFile, BlobImage, BlobInfo, BlobVideo, Size};

/// blob_ + 12 lowercase hex + 14 base62; strict because the server names files after it.
pub const ID_PATTERN: &str = "^blob_[0-9a-f]{12}[0-9A-Za-z]{14}$";

/// Client-owned annotations, opaque to the server. At most this many bytes as JSON.
pub const METADATA_LIMIT: usize = 100 * 1024;

const DIRECTORY: &str = "blobs";
const LIST_LIMIT: i64 = 50;

/// BlobStore.NotFoundError.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotFound {
    pub id: String,
    pub message: String,
}

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for NotFound {}

/// BlobStore.InvalidCursorError.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidCursor {
    pub message: String,
}

impl std::fmt::Display for InvalidCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for InvalidCursor {}

/// BlobStore.UnavailableError.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable {
    pub message: String,
}

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Unavailable {}

/// What the caller supplies when storing bytes.
#[derive(Debug, Clone, Default)]
pub struct WriteOptions {
    pub session_id: Option<String>,
    pub name: Option<String>,
    /// The type the writer claims. The type read from the first bytes wins over it.
    pub mime: Option<String>,
}

/// One page of blobs, newest first.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub data: Vec<BlobInfo>,
    pub previous: Option<String>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ListQuery {
    pub session_id: Option<String>,
    pub mime: Option<String>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

/// The decoded cursor: the filter of the request that produced it, and the blob the page starts after.
#[derive(Debug, Clone)]
struct Anchor {
    session_id: Option<String>,
    mime: Option<String>,
    time: i64,
    id: String,
    previous: bool,
}

/// One blob_v2 row.
#[derive(Debug, Clone)]
struct Row {
    id: String,
    session_id: Option<String>,
    hash: String,
    mime: String,
    bytes: i64,
    name: Option<String>,
    width: Option<i64>,
    height: Option<i64>,
    duration_ms: Option<i64>,
    metadata: Option<String>,
    time_created: i64,
    time_updated: i64,
}

#[derive(Clone)]
pub struct BlobStore {
    db: Database,
    directory: PathBuf,
}

impl BlobStore {
    pub fn new(db: Database, data_dir: &Path) -> Self {
        Self {
            db,
            directory: data_dir.join(DIRECTORY),
        }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn file(&self, hash: &str) -> PathBuf {
        self.directory.join(hash)
    }

    fn missing(id: &str) -> NotFound {
        NotFound {
            id: id.to_string(),
            message: format!("Blob not found: {id}"),
        }
    }

    fn find(&self, id: &str) -> Result<Row, NotFound> {
        self.db
            .with(|c| {
                c.query_row("SELECT * FROM blob_v2 WHERE id = ?1", params![id], row_from)
                    .optional()
            })
            .map_err(|e| NotFound {
                id: id.to_string(),
                message: format!("Blob not found: {id} ({e})"),
            })?
            .ok_or_else(|| Self::missing(id))
    }

    pub fn get(&self, id: &str) -> Result<BlobInfo, NotFound> {
        self.find(id).map(to_info)
    }

    /// Stores the bytes as a new blob, flushed before it returns. A failed write leaves no blob.
    pub fn write(&self, bytes: &[u8], options: WriteOptions) -> Result<BlobInfo, Unavailable> {
        let id = oc_schema::id::descending("blob");
        self.store(&id, bytes, options)
            .map_err(|error| Unavailable {
                message: format!("Could not store blob {id}: {error:#}"),
            })
    }

    /// Stores a file's contents without loading them: hashes while copying, then links the copy into place. The
    /// source file is left alone, so a caller that fails afterwards still owns it.
    pub fn write_file(
        &self,
        source: &Path,
        options: WriteOptions,
    ) -> Result<BlobInfo, Unavailable> {
        let id = oc_schema::id::descending("blob");
        self.store_file(&id, source, options)
            .map_err(|error| Unavailable {
                message: format!("Could not store blob {id}: {error:#}"),
            })
    }

    fn store_file(&self, id: &str, source: &Path, options: WriteOptions) -> Result<BlobInfo> {
        use std::io::{Read as _, Write as _};

        std::fs::create_dir_all(&self.directory)
            .with_context(|| format!("creating {}", self.directory.display()))?;
        let part = self.directory.join(format!("{id}.part"));
        let result = (|| -> Result<(String, i64, String, bool)> {
            let mut input = std::fs::File::open(source)
                .with_context(|| format!("opening {}", source.display()))?;
            let mut output = std::fs::File::create(&part)
                .with_context(|| format!("writing {}", part.display()))?;
            let mut hash = Sha256::new();
            let mut head = Vec::with_capacity(64);
            let mut total = 0i64;
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                let read = input.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                let chunk = &buffer[..read];
                hash.update(chunk);
                if head.len() < 64 {
                    let take = (64 - head.len()).min(chunk.len());
                    head.extend_from_slice(&chunk[..take]);
                }
                output.write_all(chunk)?;
                total += read as i64;
            }
            output.sync_all()?;
            let hash = hex::encode(hash.finalize());
            let mime = oc_ai::media::detect_media_type(&head)
                .map(str::to_string)
                .or_else(|| options.mime.clone())
                .unwrap_or_else(|| "application/octet-stream".to_string());
            // Renaming over a file with the same bytes changes nothing, so remember whether this write created it:
            // only then may a failed row take it away again.
            let existed = self.file(&hash).exists();
            std::fs::rename(&part, self.file(&hash))
                .with_context(|| format!("renaming {}", part.display()))?;
            Ok((hash, total, mime, existed))
        })();
        let (hash, bytes, mime, existed) = match result {
            Ok(value) => value,
            Err(error) => {
                let _ = std::fs::remove_file(&part);
                return Err(error);
            }
        };
        let now = oc_storage::db::now_ms();
        let row = Row {
            id: id.to_string(),
            session_id: options.session_id,
            hash: hash.clone(),
            mime,
            bytes,
            name: options.name,
            width: None,
            height: None,
            duration_ms: None,
            metadata: None,
            time_created: now,
            time_updated: now,
        };
        if let Err(error) = self.insert(&row) {
            if !existed {
                let _ = std::fs::remove_file(self.file(&hash));
            }
            return Err(error);
        }
        Ok(to_info(row))
    }

    fn store(&self, id: &str, bytes: &[u8], options: WriteOptions) -> Result<BlobInfo> {
        let hash = hex::encode(Sha256::digest(bytes));
        // The type read from the first bytes wins over the writer's claim.
        let mime = oc_ai::media::detect_media_type(&bytes[..bytes.len().min(64)])
            .map(str::to_string)
            .or_else(|| options.mime.clone())
            .unwrap_or_else(|| "application/octet-stream".to_string());
        std::fs::create_dir_all(&self.directory)
            .with_context(|| format!("creating {}", self.directory.display()))?;
        let part = self.directory.join(format!("{id}.part"));
        let existed = self.file(&hash).exists();
        let write = || -> Result<()> {
            std::fs::write(&part, bytes).with_context(|| format!("writing {}", part.display()))?;
            // Renaming over a file with the same bytes changes nothing.
            std::fs::rename(&part, self.file(&hash))
                .with_context(|| format!("renaming {}", part.display()))
        };
        if let Err(error) = write() {
            let _ = std::fs::remove_file(&part);
            return Err(error);
        }
        let now = oc_storage::db::now_ms();
        let row = Row {
            id: id.to_string(),
            session_id: options.session_id,
            hash,
            mime,
            bytes: bytes.len() as i64,
            name: options.name,
            width: None,
            height: None,
            duration_ms: None,
            metadata: None,
            time_created: now,
            time_updated: now,
        };
        // The row and the file land together.
        if let Err(error) = self.insert(&row) {
            if !existed {
                let _ = std::fs::remove_file(self.file(&row.hash));
            }
            return Err(error);
        }
        Ok(to_info(row))
    }

    fn insert(&self, row: &Row) -> Result<()> {
        self.db.with(|c| {
            c.execute(
                "INSERT INTO blob_v2 (id, session_id, hash, mime, bytes, name, width, height, duration_ms, metadata, time_created, time_updated) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    row.id,
                    row.session_id,
                    row.hash,
                    row.mime,
                    row.bytes,
                    row.name,
                    row.width,
                    row.height,
                    row.duration_ms,
                    row.metadata,
                    row.time_created,
                    row.time_updated,
                ],
            )
        })?;
        Ok(())
    }

    /// Newest first, one session's blobs or every blob, optionally only those whose mime type starts with a prefix.
    /// A cursor carries its filter, so one given with it is ignored.
    pub fn list(&self, query: ListQuery) -> Result<Page, InvalidCursor> {
        let anchor = match &query.cursor {
            Some(cursor) => Some(parse_cursor(cursor).ok_or(InvalidCursor {
                message: "Invalid cursor".into(),
            })?),
            None => None,
        };
        let session_id = anchor
            .as_ref()
            .map_or(query.session_id.clone(), |a| a.session_id.clone());
        let mime = anchor
            .as_ref()
            .map_or(query.mime.clone(), |a| a.mime.clone());
        let previous = anchor.as_ref().is_some_and(|a| a.previous);
        let mut sql = String::from("SELECT * FROM blob_v2 WHERE 1 = 1");
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(session) = &session_id {
            sql.push_str(" AND session_id = ?");
            args.push(rusqlite::types::Value::Text(session.clone()));
        }
        if let Some(prefix) = &mime {
            // A literal, case-sensitive prefix: LIKE ignores case, and LIKE and GLOB both read wildcards in the value.
            sql.push_str(" AND substr(mime, 1, length(?)) = ?");
            args.push(rusqlite::types::Value::Text(prefix.clone()));
            args.push(rusqlite::types::Value::Text(prefix.clone()));
        }
        if let Some(anchor) = &anchor {
            if previous {
                sql.push_str(" AND (time_created > ? OR (time_created = ? AND id < ?))");
            } else {
                sql.push_str(" AND (time_created < ? OR (time_created = ? AND id > ?))");
            }
            args.push(rusqlite::types::Value::Integer(anchor.time));
            args.push(rusqlite::types::Value::Integer(anchor.time));
            args.push(rusqlite::types::Value::Text(anchor.id.clone()));
        }
        sql.push_str(if previous {
            " ORDER BY time_created ASC, id DESC"
        } else {
            " ORDER BY time_created DESC, id ASC"
        });
        sql.push_str(" LIMIT ?");
        args.push(rusqlite::types::Value::Integer(
            query.limit.unwrap_or(LIST_LIMIT),
        ));
        let rows = self
            .db
            .with(|c| {
                let mut stmt = c.prepare(&sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), row_from)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(|e| InvalidCursor {
                message: format!("Invalid cursor: {e}"),
            })?;
        let mut rows = rows;
        if previous {
            rows.reverse();
        }
        let data: Vec<BlobInfo> = rows.into_iter().map(to_info).collect();
        let previous = data.first().map(|first| {
            make_cursor(&CursorAnchor {
                session_id: session_id.clone(),
                mime: mime.clone(),
                time: first.time().created,
                id: first.id().to_string(),
                previous: true,
            })
        });
        let next = data.last().map(|last| {
            make_cursor(&CursorAnchor {
                session_id: session_id.clone(),
                mime: mime.clone(),
                time: last.time().created,
                id: last.id().to_string(),
                previous: false,
            })
        });
        Ok(Page {
            data,
            previous,
            next,
        })
    }

    /// The bytes, or the given range of them.
    pub fn content(&self, id: &str) -> Result<(BlobInfo, PathBuf), NotFound> {
        let row = self.find(id)?;
        let path = self.file(&row.hash);
        if !path.exists() {
            return Err(Self::missing(id));
        }
        Ok((to_info(row), path))
    }

    /// Replaces the name or metadata given; the bytes and what was read from them never change.
    pub fn update(
        &self,
        id: &str,
        name: Option<&str>,
        metadata: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Result<BlobInfo, NotFound> {
        if name.is_none() && metadata.is_none() {
            return self.get(id);
        }
        // Only the fields given change, as upstream's drizzle update leaves undefined columns out of the SET.
        let mut sets = vec!["time_updated = ?1".to_string()];
        let mut args: Vec<rusqlite::types::Value> =
            vec![rusqlite::types::Value::Integer(oc_storage::db::now_ms())];
        if let Some(name) = name {
            args.push(rusqlite::types::Value::Text(name.to_string()));
            sets.push(format!("name = ?{}", args.len()));
        }
        if let Some(metadata) = metadata {
            args.push(rusqlite::types::Value::Text(
                serde_json::Value::Object(metadata.clone()).to_string(),
            ));
            sets.push(format!("metadata = ?{}", args.len()));
        }
        let sql = format!(
            "UPDATE blob_v2 SET {} WHERE id = ?{} RETURNING *",
            sets.join(", "),
            args.len() + 1
        );
        args.push(rusqlite::types::Value::Text(id.to_string()));
        let row = self
            .db
            .with(|c| {
                c.query_row(&sql, rusqlite::params_from_iter(args.iter()), row_from)
                    .optional()
            })
            .map_err(|e| NotFound {
                id: id.to_string(),
                message: format!("Blob not found: {id} ({e})"),
            })?;
        match row {
            Some(row) => Ok(to_info(row)),
            None => Err(Self::missing(id)),
        }
    }

    /// Deletes the row, and the file once no row shares its bytes. In one write transaction with the check, so a write
    /// of the same bytes cannot land between them and lose its file.
    pub fn remove(&self, id: &str) -> Result<(), NotFound> {
        let outcome = self
            .db
            .immediate(|c| {
                let hash: Option<String> = c
                    .query_row("SELECT hash FROM blob_v2 WHERE id = ?1", params![id], |r| {
                        r.get(0)
                    })
                    .optional()?;
                let Some(hash) = hash else {
                    return Ok(None);
                };
                c.execute("DELETE FROM blob_v2 WHERE id = ?1", params![id])?;
                let shared: Option<String> = c
                    .query_row(
                        "SELECT id FROM blob_v2 WHERE hash = ?1 LIMIT 1",
                        params![hash],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(Some((hash, shared.is_none())))
            })
            .map_err(|e| NotFound {
                id: id.to_string(),
                message: format!("Blob not found: {id} ({e})"),
            })?;
        match outcome {
            Some((hash, unshared)) => {
                if unshared {
                    let _ = std::fs::remove_file(self.file(&hash));
                }
                Ok(())
            }
            None => Err(Self::missing(id)),
        }
    }
}

fn row_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        id: row.get("id")?,
        session_id: row.get("session_id")?,
        hash: row.get("hash")?,
        mime: row.get("mime")?,
        bytes: row.get("bytes")?,
        name: row.get("name")?,
        width: row.get("width")?,
        height: row.get("height")?,
        duration_ms: row.get("duration_ms")?,
        metadata: row.get("metadata")?,
        time_created: row.get("time_created")?,
        time_updated: row.get("time_updated")?,
    })
}

struct CursorAnchor {
    session_id: Option<String>,
    mime: Option<String>,
    time: i64,
    id: String,
    previous: bool,
}

/// Base64url JSON of the anchor: {sessionID?, mime?, time, id, direction}.
fn make_cursor(anchor: &CursorAnchor) -> String {
    let mut object = serde_json::Map::new();
    if let Some(session) = &anchor.session_id {
        object.insert(
            "sessionID".into(),
            serde_json::Value::String(session.clone()),
        );
    }
    if let Some(mime) = &anchor.mime {
        object.insert("mime".into(), serde_json::Value::String(mime.clone()));
    }
    object.insert("time".into(), serde_json::Value::Number(anchor.time.into()));
    object.insert("id".into(), serde_json::Value::String(anchor.id.clone()));
    object.insert(
        "direction".into(),
        serde_json::Value::String(if anchor.previous { "previous" } else { "next" }.into()),
    );
    URL_SAFE_NO_PAD.encode(serde_json::Value::Object(object).to_string())
}

fn parse_cursor(cursor: &str) -> Option<Anchor> {
    let bytes = URL_SAFE_NO_PAD.decode(cursor).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let object = value.as_object()?;
    let time = object.get("time")?.as_i64()?;
    let id = object.get("id")?.as_str()?.to_string();
    if !crate::blob::is_id(&id) {
        return None;
    }
    let previous = match object.get("direction")?.as_str()? {
        "previous" => true,
        "next" => false,
        _ => return None,
    };
    let session_id = match object.get("sessionID") {
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(_) => return None,
        None => None,
    };
    let mime = match object.get("mime") {
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(_) => return None,
        None => None,
    };
    Some(Anchor {
        session_id,
        mime,
        time,
        id,
        previous,
    })
}

/// The row's columns are flat; which facts a blob has depends on its type.
fn to_info(row: Row) -> BlobInfo {
    let metadata = row
        .metadata
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok());
    let base = crate::blob::Base {
        id: row.id,
        session_id: row.session_id,
        mime: row.mime.clone(),
        bytes: row.bytes,
        name: row.name,
        metadata,
        created: row.time_created,
        updated: row.time_updated,
    };
    let size = match (row.width, row.height) {
        (Some(width), Some(height)) => Some(Size { width, height }),
        _ => None,
    };
    if row.mime.starts_with("image/") {
        BlobInfo::Image(BlobImage { base, size })
    } else if row.mime.starts_with("video/") {
        BlobInfo::Video(BlobVideo {
            base,
            size,
            duration_ms: row.duration_ms,
        })
    } else if row.mime.starts_with("audio/") {
        BlobInfo::Audio(BlobAudio {
            base,
            duration_ms: row.duration_ms,
        })
    } else {
        BlobInfo::File(BlobFile { base })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, BlobStore) {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::memory().unwrap();
        oc_storage::migrate::apply(&db, None).unwrap();
        let store = BlobStore::new(db, dir.path());
        (dir, store)
    }

    #[test]
    fn writes_reads_and_lists() {
        let (_dir, store) = store();
        let info = store
            .write(
                b"hello world",
                WriteOptions {
                    name: Some("greeting".into()),
                    mime: Some("text/plain".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(crate::blob::is_id(info.id()));
        let read = store.get(info.id()).unwrap();
        assert_eq!(read.bytes(), 11);
        assert_eq!(read.name(), Some("greeting"));
        assert_eq!(read.mime(), "text/plain");
        assert_eq!(read.tag(), "file");
        let page = store.list(ListQuery::default()).unwrap();
        assert_eq!(page.data.len(), 1);
        assert!(page.previous.is_some() && page.next.is_some());
        let (_, path) = store.content(info.id()).unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"hello world");
    }

    #[test]
    fn bytes_are_shared_and_removed_once_the_last_reference_goes() {
        let (_dir, store) = store();
        let a = store.write(b"same", WriteOptions::default()).unwrap();
        let b = store.write(b"same", WriteOptions::default()).unwrap();
        let hash = store.find(a.id()).unwrap().hash.clone();
        let file = store.file(&hash);
        assert!(file.exists());
        store.remove(a.id()).unwrap();
        assert!(file.exists(), "a shared file survives the first removal");
        store.remove(b.id()).unwrap();
        assert!(!file.exists(), "the last reference takes the file with it");
    }

    #[test]
    fn update_only_touches_name_and_metadata() {
        let (_dir, store) = store();
        let info = store.write(b"x", WriteOptions::default()).unwrap();
        let mut metadata = serde_json::Map::new();
        metadata.insert("k".to_string(), serde_json::json!("v"));
        let updated = store
            .update(info.id(), Some("named"), Some(&metadata))
            .unwrap();
        assert_eq!(updated.name(), Some("named"));
        assert_eq!(
            updated.metadata().unwrap().get("k"),
            Some(&serde_json::json!("v"))
        );
        assert_eq!(updated.bytes(), 1);
        // Only the fields a patch names change: a name-only update keeps the metadata.
        let renamed = store.update(info.id(), Some("again"), None).unwrap();
        assert_eq!(renamed.name(), Some("again"));
        assert_eq!(
            renamed.metadata().unwrap().get("k"),
            Some(&serde_json::json!("v"))
        );
        // A patch with neither field is a plain read.
        let same = store.update(info.id(), None, None).unwrap();
        assert_eq!(same.name(), Some("again"));
    }

    #[test]
    fn cursor_carries_its_filter() {
        let (_dir, store) = store();
        let first = store
            .write(
                b"a",
                WriteOptions {
                    session_id: Some("ses_a".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let second = store
            .write(
                b"b",
                WriteOptions {
                    session_id: Some("ses_b".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_ne!(first.id(), second.id());
        let page = store
            .list(ListQuery {
                session_id: Some("ses_a".into()),
                limit: Some(1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page.data.len(), 1);
        assert_eq!(page.data[0].id(), first.id());
        // The cursor carries ses_a, so the caller's ses_b is ignored.
        let next = store
            .list(ListQuery {
                session_id: Some("ses_b".into()),
                cursor: page.next.clone(),
                ..Default::default()
            })
            .unwrap();
        assert!(next.data.is_empty());
        // An empty page has no ends to walk from.
        assert!(next.next.is_none() && next.previous.is_none());
        // The newest of the filter has nothing before it.
        let back = store
            .list(ListQuery {
                cursor: page.previous,
                ..Default::default()
            })
            .unwrap();
        assert!(back.data.is_empty());
        assert!(back.next.is_none() && back.previous.is_none());
    }

    #[test]
    fn lists_newest_first_and_pages_by_time() {
        let (_dir, store) = store();
        let a = store.write(b"a", WriteOptions::default()).unwrap();
        let b = store.write(b"b", WriteOptions::default()).unwrap();
        let page = store
            .list(ListQuery {
                limit: Some(1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page.data[0].id(), b.id(), "newest first");
        let older = store
            .list(ListQuery {
                limit: Some(1),
                cursor: page.next,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(older.data[0].id(), a.id());
    }

    #[test]
    fn mime_filter_is_a_literal_prefix() {
        let (_dir, store) = store();
        store
            .write(
                b"%",
                WriteOptions {
                    mime: Some("text/plain".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let page = store
            .list(ListQuery {
                mime: Some("text".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page.data.len(), 1);
        // The prefix is matched literally: a wildcard in the value is just a character.
        let none = store
            .list(ListQuery {
                mime: Some("%".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(none.data.is_empty(), "wildcards in the value are literal");
        let all = store
            .list(ListQuery {
                mime: Some("TEXT".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(all.data.is_empty(), "the prefix is case-sensitive");
    }

    #[test]
    fn rejects_unknown_cursor() {
        let (_dir, store) = store();
        assert!(
            store
                .list(ListQuery {
                    cursor: Some("nope".into()),
                    ..Default::default()
                })
                .is_err()
        );
    }

    #[test]
    fn missing_blobs_are_not_found() {
        let (_dir, store) = store();
        let id = "blob_000000000000AAAAAAAAAAAAAA";
        assert!(store.get(id).is_err());
        assert!(store.remove(id).is_err());
        assert!(store.update(id, Some("x"), None).is_err());
        assert!(store.content(id).is_err());
    }

    #[test]
    fn reads_the_type_from_the_bytes_before_the_claim() {
        let (_dir, store) = store();
        // A 1x1 PNG.
        let png =
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89";
        let info = store
            .write(
                png,
                WriteOptions {
                    mime: Some("text/plain".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(info.mime(), "image/png");
        assert_eq!(info.tag(), "image");
    }
}
