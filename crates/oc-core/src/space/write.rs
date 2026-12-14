//! Committing changes to spaces and sending them to the live streams.

use std::collections::HashMap;

use serde_json::Value;

use oc_schema::event::Envelope;
use oc_storage::space::{self as rows, Row, Written};

use super::{Change, Sink, SpaceStore, WrittenSpace};

impl SpaceStore {
    /// Commits the changes in one transaction, then sends each one that changed a row in revision order. Returns each
    /// space's head after them, with its cursor, in the order the spaces first appear.
    pub async fn write(&self, changes: &[Change]) -> anyhow::Result<Vec<WrittenSpace>> {
        let mut spaces: Vec<&str> = Vec::new();
        for change in changes {
            if !spaces.iter().any(|s| *s == change.space) {
                spaces.push(&change.space);
            }
        }
        spaces.sort_unstable();
        let mut guards = Vec::new();
        for space in spaces.iter().rev() {
            guards.push(self.lock(space).lock_owned().await);
        }
        let rows: Vec<(String, String, Option<String>)> = changes
            .iter()
            .map(|c| (c.space.clone(), c.key.clone(), c.value.clone()))
            .collect();
        let result = rows::write(&self.db, &rows)?;
        // Tombstoned rows are counted so a space's oldest are purged before it keeps too many.
        let mut tombstones: HashMap<&str, i64> = HashMap::new();
        for row in result.written.iter().filter(|r| r.value.is_none()) {
            *tombstones.entry(&row.space).or_insert(0) += 1;
        }
        for (space, count) in tombstones {
            self.check_tombstones(space, count);
        }
        for row in &result.written {
            let change = self.change(row);
            let _ = self.changes.send(change.clone());
            self.deliver(&change);
        }
        drop(guards);
        Ok(result
            .heads
            .into_iter()
            .map(|head| WrittenSpace {
                space: head.space,
                revision: head.revision,
                cursor: format!("{}.{}", self.epoch(), head.revision),
            })
            .collect())
    }

    /// The event one committed row becomes.
    pub(super) fn change_row(&self, space: &str, row: &Row) -> Envelope {
        self.change(&Written {
            space: space.to_string(),
            key: row.key.clone(),
            value: row.value.clone(),
            revision: row.revision,
        })
    }

    /// Purges a space's oldest tombstones once `count` deletes have been made since the last check.
    fn check_tombstones(&self, space: &str, count: i64) {
        let stored: i64 = self
            .db
            .with(|c| {
                c.query_row(
                    "SELECT count(*) FROM space WHERE space = ?1 AND value IS NULL",
                    [space],
                    |r| r.get(0),
                )
            })
            .unwrap_or(0);
        // `SpaceRows.purge` keeps `TOMBSTONE_LIMIT` of them, so this only runs once the space is past that.
        if stored > rows::TOMBSTONE_LIMIT + count
            && let Err(error) = rows::purge(&self.db, space, rows::TOMBSTONE_LIMIT)
        {
            tracing::warn!(%error, space, "could not purge space tombstones");
        }
    }

    fn change(&self, row: &Written) -> Envelope {
        let kind = if row.value.is_none() {
            "experimental.space.deleted"
        } else {
            "experimental.space.updated"
        };
        let data = match &row.value {
            Some(value) => serde_json::json!({
                "space": row.space,
                "key": row.key,
                "value": value,
                "revision": row.revision,
            }),
            None => {
                serde_json::json!({ "space": row.space, "key": row.key, "revision": row.revision })
            }
        };
        Envelope {
            id: oc_schema::id::event(),
            created: oc_schema::id::now_ms(),
            metadata: None,
            kind: kind.to_string(),
            durable: None,
            location: None,
            data,
        }
    }

    fn deliver(&self, change: &Envelope) {
        let space = change
            .data
            .get("space")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let revision = change
            .data
            .get("revision")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let streams: Vec<(Sink, bool)> = {
            let mut attached = self.attached.lock();
            attached
                .values_mut()
                .filter_map(|stream| {
                    let subscription = stream.spaces.get_mut(space)?;
                    if let Some(pending) = subscription.pending.as_mut() {
                        pending.push(change.clone());
                        return None;
                    }
                    Some((stream.send.clone(), revision > subscription.covered))
                })
                .collect()
        };
        for (send, forwards) in streams {
            if forwards {
                send(change.clone());
            }
        }
    }
}
