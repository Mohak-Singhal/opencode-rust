//! Client-defined state (`core/src/space.ts`, `SpaceRows`): one row per key with the revision of its last write.
//!
//! A deleted key keeps its row with a NULL value (a tombstone), so catch-up can report the deletion; each space keeps
//! only its newest tombstones and records the highest revision it purged (`floor`), so no revision is reissued.

use rusqlite::{Connection, OptionalExtension, params};

use crate::db::Database;

/// Client space names need at least one character, so the empty space holds the server's own rows: the epoch and each
/// space's floor, a revision as decimal text.
pub const META: &str = "";
/// Tombstones a space keeps once `purge` runs.
pub const TOMBSTONE_LIMIT: i64 = 10_000;

pub fn floor_key(space: &str) -> String {
    format!("floor:{space}")
}

/// One row of a space: `value` is `None` for a tombstone.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub key: String,
    pub value: Option<String>,
    pub revision: i64,
}

/// A change that was written, as `write` returns it.
#[derive(Debug, Clone, PartialEq)]
pub struct Written {
    pub space: String,
    pub key: String,
    pub value: Option<String>,
    pub revision: i64,
}

/// A space's head after a write.
#[derive(Debug, Clone, PartialEq)]
pub struct Head {
    pub space: String,
    pub revision: i64,
}

pub struct WrittenChanges {
    pub written: Vec<Written>,
    pub heads: Vec<Head>,
}

/// `From`: where a read starts.
#[derive(Debug, Clone, PartialEq)]
pub enum From {
    /// Every row after `since`, tombstones included; a space that never reached `since` or no longer holds every
    /// deletion after it gives a snapshot instead.
    Delta { since: i64, snapshot: bool },
    /// The live rows after `since` up to `until`, or from 0 up to the head without `until`.
    Snapshot { since: i64, until: Option<i64> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Read {
    pub head: i64,
    pub continued: bool,
    pub rows: Vec<Row>,
}

// One past the space's highest revision, read by the statement that writes the row. SQLite runs one write at a time,
// so revisions follow commit order, and purges keep the newest tombstone, so none is reissued after a restart.

/// Stores the value and returns the revision it was given.
pub fn set(c: &Connection, space: &str, key: &str, value: &str) -> rusqlite::Result<i64> {
    c.query_row(
        "INSERT INTO space (space, key, value, revision)
         SELECT ?1, ?2, ?3, (SELECT coalesce(max(revision), 0) + 1 FROM space WHERE space = ?1)
         ON CONFLICT (space, key) DO UPDATE SET value = excluded.value, revision = excluded.revision
         RETURNING revision",
        params![space, key, value],
        |r| r.get(0),
    )
}

/// Turns a stored value into a tombstone; returns its revision, or `None` when no value was stored.
pub fn remove(c: &Connection, space: &str, key: &str) -> rusqlite::Result<Option<i64>> {
    c.query_row(
        "UPDATE space SET value = NULL,
           revision = (SELECT coalesce(max(revision), 0) + 1 FROM space AS all_rows WHERE all_rows.space = space.space)
         WHERE space = ?1 AND key = ?2 AND value IS NOT NULL
         RETURNING revision",
        params![space, key],
        |r| r.get(0),
    )
    .optional()
}

/// Applies the changes in order in one transaction, as if written one after another: each that changes a row takes the
/// space's next revision, so a key changed twice gets both and keeps the last.
pub fn write(
    db: &Database,
    changes: &[(String, String, Option<String>)],
) -> anyhow::Result<WrittenChanges> {
    db.transaction(|c| {
        let mut written = Vec::new();
        for (space, key, value) in changes {
            match value {
                Some(value) => {
                    let revision = set(c, space, key, value)?;
                    written.push(Written {
                        space: space.clone(),
                        key: key.clone(),
                        value: Some(value.clone()),
                        revision,
                    });
                }
                None => {
                    if let Some(revision) = remove(c, space, key)? {
                        written.push(Written {
                            space: space.clone(),
                            key: key.clone(),
                            value: None,
                            revision,
                        });
                    }
                }
            }
        }
        let mut heads = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for (space, _, _) in changes {
            if seen.contains(space) {
                continue;
            }
            seen.push(space.clone());
            let last = written.iter().rev().find(|row| &row.space == space);
            let revision = match last {
                Some(row) => row.revision,
                None => head(c, space)?,
            };
            heads.push(Head {
                space: space.clone(),
                revision,
            });
        }
        Ok(WrittenChanges { written, heads })
    })
}

fn count_tombstones(c: &Connection, space: &str) -> rusqlite::Result<i64> {
    c.query_row(
        "SELECT count(*) FROM space WHERE space = ?1 AND value IS NULL",
        params![space],
        |r| r.get(0),
    )
}

/// Purges the space's oldest tombstones past `limit` and raises its floor to the highest one purged.
pub fn purge(db: &Database, space: &str, limit: i64) -> anyhow::Result<()> {
    db.transaction(|c| {
        let stored = count_tombstones(c, space)?;
        if stored <= limit {
            return Ok(());
        }
        let purged = c
            .query_row(
                "SELECT revision FROM space WHERE space = ?1 AND value IS NULL ORDER BY revision LIMIT 1 OFFSET ?2",
                params![space, stored - limit - 1],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        let Some(purged) = purged else {
            anyhow::bail!("space tombstones changed inside their transaction");
        };
        c.execute(
            "DELETE FROM space WHERE space = ?1 AND value IS NULL AND revision <= ?2",
            params![space, purged],
        )?;
        c.execute(
            "INSERT INTO space (space, key, value, revision) VALUES (?1, ?2, ?3, 0)
             ON CONFLICT (space, key) DO UPDATE SET value = excluded.value",
            params![META, floor_key(space), purged.to_string()],
        )?;
        Ok(())
    })
}

/// The highest purged revision of the space, 0 before any: a delta needs a cursor at or above it.
pub fn floor(c: &Connection, space: &str) -> rusqlite::Result<i64> {
    let value: Option<Option<String>> = c
        .query_row(
            "SELECT value FROM space WHERE space = ?1 AND key = ?2",
            params![META, floor_key(space)],
            |r| r.get(0),
        )
        .optional()?;
    Ok(value
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0))
}

/// The space's highest revision, 0 before its first write.
pub fn head(c: &Connection, space: &str) -> rusqlite::Result<i64> {
    let head: Option<i64> = c.query_row(
        "SELECT max(revision) FROM space WHERE space = ?1",
        params![space],
        |r| r.get(0),
    )?;
    Ok(head.unwrap_or(0))
}

/// The space's head and up to `limit` rows from `from` in revision order. `continued` is false when the rows are a
/// snapshot from 0 to the head instead, or none for a delta without `snapshot`.
pub fn read(c: &Connection, space: &str, from: &From, limit: i64) -> rusqlite::Result<Read> {
    let head = head(c, space)?;
    let continued = match from {
        // A cursor above the head is one this database issued before rows went: only a snapshot can serve it.
        From::Delta { since, .. } => head >= *since && floor(c, space)? <= *since,
        From::Snapshot { until, .. } => match until {
            None => false,
            Some(until) => head >= *until,
        },
    };
    let mut rows = Vec::new();
    match from {
        From::Delta { since, snapshot } => {
            let start = if continued { *since } else { head };
            for row in range(c, space, start, None, limit, true)? {
                rows.push(row);
            }
            if *snapshot && !continued {
                for row in range(c, space, 0, Some(head), limit, false)? {
                    rows.push(row);
                }
            }
        }
        From::Snapshot { since, until } => {
            let since = if continued { *since } else { 0 };
            let until = match until {
                Some(until) if continued => Some(*until),
                _ => Some(head),
            };
            rows = range(c, space, since, until, limit, false)?;
        }
    }
    Ok(Read {
        head,
        continued,
        rows,
    })
}

/// Up to `limit` rows after `since` (and up to `until`), tombstones included when `tombstones` is set.
fn range(
    c: &Connection,
    space: &str,
    since: i64,
    until: Option<i64>,
    limit: i64,
    tombstones: bool,
) -> rusqlite::Result<Vec<Row>> {
    if limit <= 0 {
        return Ok(Vec::new());
    }
    let mut sql =
        String::from("SELECT key, value, revision FROM space WHERE space = ?1 AND revision > ?2");
    if !tombstones {
        sql.push_str(" AND value IS NOT NULL");
    }
    if until.is_some() {
        sql.push_str(" AND revision <= ?4");
    }
    sql.push_str(" ORDER BY revision LIMIT ?3");
    let mut stmt = c.prepare(&sql)?;
    let read = |r: &rusqlite::Row<'_>| {
        Ok(Row {
            key: r.get(0)?,
            value: r.get(1)?,
            revision: r.get(2)?,
        })
    };
    let rows = match until {
        Some(until) => stmt
            .query_map(params![space, since, limit, until], read)?
            .collect::<rusqlite::Result<Vec<_>>>()?,
        None => stmt
            .query_map(params![space, since, limit], read)?
            .collect::<rusqlite::Result<Vec<_>>>()?,
    };
    Ok(rows)
}

/// This database's epoch: created once in the empty space, which no client can name, then kept.
pub fn epoch(db: &Database) -> anyhow::Result<String> {
    let value = uuid();
    db.transaction(|c| {
        c.execute(
            "INSERT INTO space (space, key, value, revision) VALUES (?1, 'epoch', ?2, 0)
             ON CONFLICT (space, key) DO NOTHING",
            params![META, value],
        )?;
        let stored: Option<String> = c.query_row(
            "SELECT value FROM space WHERE space = ?1 AND key = 'epoch'",
            params![META],
            |r| r.get(0),
        )?;
        match stored {
            Some(epoch) => Ok(epoch),
            None => anyhow::bail!("space epoch is missing"),
        }
    })
}

/// Replaces the epoch, so every client's cursor becomes unusable and it reads a fresh snapshot, as after a restore.
pub fn reset_epoch(db: &Database) -> anyhow::Result<String> {
    let value = uuid();
    db.transaction(|c| {
        c.execute(
            "INSERT INTO space (space, key, value, revision) VALUES (?1, 'epoch', ?2, 0)
             ON CONFLICT (space, key) DO UPDATE SET value = excluded.value",
            params![META, value],
        )?;
        Ok(())
    })?;
    Ok(value)
}

/// `crypto.randomUUID()`.
fn uuid() -> String {
    use rand::Rng;
    let mut bytes = [0u8; 16];
    rand::rng().fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(db: &Database, space: &str, from: From, limit: i64) -> Read {
        db.with(|c| read(c, space, &from, limit)).unwrap()
    }

    #[test]
    fn writes_take_the_next_revision_per_space_and_report_new_heads() {
        let db = Database::memory().unwrap();
        let out = write(
            &db,
            &[
                ("a".into(), "k".into(), Some("1".into())),
                ("b".into(), "k".into(), Some("x".into())),
                ("a".into(), "k".into(), Some("2".into())),
                ("a".into(), "missing".into(), None),
            ],
        )
        .unwrap();
        assert_eq!(
            out.written.len(),
            3,
            "deleting an absent key changes no row"
        );
        // Revisions are per space, so a write to `a` does not move `b` along.
        assert_eq!(out.written[0].revision, 1);
        assert_eq!(out.written[1].revision, 1);
        assert_eq!(
            out.written[2].revision, 2,
            "a key changed twice keeps both revisions"
        );
        assert_eq!(
            out.heads,
            vec![
                Head {
                    space: "a".into(),
                    revision: 2
                },
                Head {
                    space: "b".into(),
                    revision: 1
                }
            ]
        );
    }

    #[test]
    fn a_deletion_leaves_a_tombstone_a_delta_reports() {
        let db = Database::memory().unwrap();
        write(&db, &[("a".into(), "k".into(), Some("1".into()))]).unwrap();
        let out = write(&db, &[("a".into(), "k".into(), None)]).unwrap();
        assert_eq!(out.written[0].value, None);
        assert_eq!(out.written[0].revision, 2);
        // A cursor at 0 is below the space's head, and nothing was purged: the delta continues.
        let delta = rows(
            &db,
            "a",
            From::Delta {
                since: 1,
                snapshot: false,
            },
            10,
        );
        assert!(
            delta.continued,
            "a space that purged nothing continues a delta"
        );
        assert_eq!(
            delta.rows.len(),
            1,
            "the tombstone of revision 1 is behind the cursor"
        );
        assert_eq!(delta.rows[0].value, None);
    }
}
