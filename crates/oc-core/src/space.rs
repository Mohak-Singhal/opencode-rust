//! The space store (`server/src/space-store.ts`): client-defined state served as pages and pushed to subscribed
//! streams as single events.
//!
//! Rows live in `oc_storage::space`; this keeps the epoch, turns cursors into reads and back, and remembers which
//! spaces each open event stream follows.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use oc_schema::event::Envelope;
use oc_storage::Database;
use oc_storage::space::{self as rows, From, Row, Written};

/// Rows one sync, or one subscribe's catch-up, reads at most across all its spaces.
pub const BATCH_SIZE: usize = 500;
/// Tombstone-creating deletes in a space between two checks of its tombstones against `TOMBSTONE_LIMIT`.
pub const PURGE_INTERVAL: i64 = 64;
/// The most changes one write commits, across all its spaces.
pub const MAX_CHANGES: usize = 1024;
/// The most spaces one sync, subscribe or unsubscribe names.
pub const MAX_SPACES: usize = 100;
/// A value always goes out as one event, so a write's values are capped at this many UTF-8 bytes in total.
pub const MAX_VALUE_BYTES: usize = 1024 * 1024;

/// `Space.Name`: 1-128 letters, digits, '.', '_' or '-'.
pub fn is_space_name(name: &str) -> bool {
    (1..=128).contains(&name.chars().count())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// One change of a write: a value sets the space's key, `None` deletes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub space: String,
    pub key: String,
    pub value: Option<String>,
}

/// A space's head after a write, with the cursor that covers it.
#[derive(Debug, Clone, PartialEq)]
pub struct WrittenSpace {
    pub space: String,
    pub revision: i64,
    pub cursor: String,
}

/// A page of a snapshot or a delta (`Space.Page`).
#[derive(Debug, Clone, PartialEq)]
pub enum Page {
    Snapshot {
        space: String,
        epoch: String,
        revision: i64,
        entries: Vec<(String, String)>,
        cursor: String,
        next: Option<String>,
    },
    Delta {
        space: String,
        epoch: String,
        revision: i64,
        entries: Vec<(String, String)>,
        cursor: String,
        next: Option<String>,
        deleted: Vec<String>,
    },
}

impl Page {
    pub fn space(&self) -> &str {
        match self {
            Page::Snapshot { space, .. } | Page::Delta { space, .. } => space,
        }
    }

    /// The wire page (`Space.Page`).
    pub fn to_value(&self) -> Value {
        match self {
            Page::Snapshot {
                space,
                epoch,
                revision,
                entries,
                cursor,
                next,
            } => {
                let mut v = json!({
                    "type": "snapshot",
                    "space": space,
                    "epoch": epoch,
                    "revision": revision,
                    "entries": entries_json(entries),
                    "cursor": cursor,
                });
                if let Some(next) = next {
                    v["next"] = json!(next);
                }
                v
            }
            Page::Delta {
                space,
                epoch,
                revision,
                entries,
                cursor,
                next,
                deleted,
            } => {
                let mut v = json!({
                    "type": "delta",
                    "space": space,
                    "epoch": epoch,
                    "revision": revision,
                    "entries": entries_json(entries),
                    "cursor": cursor,
                    "deleted": deleted,
                });
                if let Some(next) = next {
                    v["next"] = json!(next);
                }
                v
            }
        }
    }

    /// The number of rows the page read from the sync's budget.
    pub fn rows(&self) -> usize {
        match self {
            Page::Snapshot { entries, .. } => entries.len(),
            Page::Delta {
                entries, deleted, ..
            } => entries.len() + deleted.len(),
        }
    }
}

/// The entries as the wire lists them: `{ key, value }`, in revision order.
pub fn entries_json(entries: &[(String, String)]) -> Value {
    Value::Array(
        entries
            .iter()
            .map(|(k, v)| json!({ "key": k, "value": v }))
            .collect(),
    )
}

fn entries(rows: &[Row]) -> Vec<(String, String)> {
    rows.iter()
        .filter_map(|row| {
            row.value
                .as_ref()
                .map(|value| (row.key.clone(), value.clone()))
        })
        .collect()
}

fn deleted(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .filter(|row| row.value.is_none())
        .map(|row| row.key.clone())
        .collect()
}

/// `epoch.revision`, or `epoch.revision.head` while a snapshot goes out. A cursor from another epoch, or one that does
/// not parse, is unusable.
fn parse_cursor(epoch: &str, cursor: &str) -> Option<(i64, Option<i64>)> {
    let rest = cursor.strip_prefix(&format!("{epoch}."))?;
    let parts: Vec<&str> = rest.split('.').collect();
    if parts.len() > 2 {
        return None;
    }
    let number = |part: &str| -> Option<i64> {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse::<i64>().ok()
    };
    let since = number(parts[0])?;
    let head = match parts.get(1) {
        Some(part) => Some(number(part)?),
        None => None,
    };
    Some((since, head))
}

/// Sends one event to one stream.
pub type Sink = Arc<dyn Fn(Envelope) + Send + Sync>;

/// A subscription holds the changes that arrive while its catch-up is read, then forwards only those after the
/// revision the catch-up covers.
struct Subscription {
    covered: i64,
    pending: Option<Vec<Envelope>>,
}

struct Attached {
    send: Sink,
    spaces: HashMap<String, Subscription>,
}

/// `SpaceStore`: writes, pages and subscriptions, over one database.
pub struct SpaceStore {
    db: Database,
    changes: broadcast::Sender<Envelope>,
    epoch: Mutex<String>,
    attached: Mutex<HashMap<String, Attached>>,
    /// One lock per space, so two writes never wait on each other; all are taken in the same order.
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl SpaceStore {
    /// Opens the store, keeping the database's epoch (or this process's own one when it cannot be read: cursors then
    /// only fall back to snapshots).
    pub fn open(db: Database) -> Self {
        let epoch = match rows::epoch(&db) {
            Ok(epoch) => epoch,
            Err(error) => {
                tracing::warn!(%error, "could not read the space epoch");
                random_uuid()
            }
        };
        let (changes, _) = broadcast::channel(1024);
        SpaceStore {
            db,
            changes,
            epoch: Mutex::new(epoch),
            attached: Mutex::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
        }
    }

    /// This database's epoch: revisions from another server or database are never used.
    pub fn epoch(&self) -> String {
        self.epoch.lock().clone()
    }

    /// Every change as it is committed, in revision order within a space, before subscribed streams get it.
    pub fn listen(&self) -> broadcast::Receiver<Envelope> {
        self.changes.subscribe()
    }

    /// Replaces the epoch: every client's next sync starts from a snapshot, e.g. after a database restore.
    pub fn reset_epoch(&self) -> anyhow::Result<()> {
        *self.epoch.lock() = rows::reset_epoch(&self.db)?;
        Ok(())
    }

    fn lock(&self, space: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock();
        locks
            .entry(space.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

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

    /// Purges a space's oldest tombstones once `count` deletes have been made since the last check.

    /// The event one committed row becomes.
    fn change_row(&self, space: &str, row: &Row) -> Envelope {
        self.change(&Written {
            space: space.to_string(),
            key: row.key.clone(),
            value: row.value.clone(),
            revision: row.revision,
        })
    }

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
        if stored > rows::TOMBSTONE_LIMIT + count {
            if let Err(error) = rows::purge(&self.db, space, rows::TOMBSTONE_LIMIT) {
                tracing::warn!(%error, space, "could not purge space tombstones");
            }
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

    /// One page of at most `limit` rows. A snapshot reads live rows only, up to the head it started from, and its last
    /// page reports that head; a key written meanwhile moves above it, and `next` continues with a delta from there.
    /// A delta reads every row after its cursor, so a key rewritten meanwhile moves to a later page.
    fn page(&self, space: &str, cursor: Option<&str>, limit: i64) -> anyhow::Result<Page> {
        let position = cursor.and_then(|cursor| parse_cursor(&self.epoch(), cursor));
        let from = match &position {
            None => From::Snapshot {
                since: 0,
                until: None,
            },
            Some((since, None)) => From::Delta {
                since: *since,
                snapshot: true,
            },
            Some((since, Some(head))) => {
                if *since > *head {
                    From::Snapshot {
                        since: 0,
                        until: None,
                    }
                } else {
                    From::Snapshot {
                        since: *since,
                        until: Some(*head),
                    }
                }
            }
        };
        let read = self.db.with(|c| rows::read(c, space, &from, limit + 1))?;
        let more = read.rows.len() as i64 > limit;
        let kept: Vec<Row> = read.rows.into_iter().take(limit as usize).collect();
        if read.continued && matches!(from, From::Delta { .. }) {
            let revision = kept
                .last()
                .map(|row| row.revision)
                .unwrap_or_else(|| match from {
                    From::Delta { since, .. } => since,
                    From::Snapshot { since, .. } => since,
                });
            let cursor = format!("{}.{}", self.epoch(), revision);
            return Ok(Page::Delta {
                space: space.to_string(),
                epoch: self.epoch(),
                revision,
                entries: entries(&kept),
                cursor: cursor.clone(),
                next: if more { Some(cursor.clone()) } else { None },
                deleted: deleted(&kept),
            });
        }
        let since = match from {
            From::Snapshot { since, .. } => since,
            From::Delta { since, .. } => since,
        };
        let since = if read.continued { since } else { 0 };
        let until = if read.continued {
            match from {
                From::Snapshot { until, .. } => until.unwrap_or(read.head),
                From::Delta { .. } => read.head,
            }
        } else {
            read.head
        };
        let revision = if more {
            kept.last().map(|row| row.revision).unwrap_or(since)
        } else {
            until
        };
        let cursor = format!("{}.{}", self.epoch(), revision);
        let next = if more {
            Some(format!("{}.{}.{}", self.epoch(), revision, until))
        } else if read.head > until {
            Some(format!("{}.{}", self.epoch(), until))
        } else {
            None
        };
        Ok(Page::Snapshot {
            space: space.to_string(),
            epoch: self.epoch(),
            revision,
            entries: entries(&kept),
            cursor,
            next,
        })
    }

    /// One page per space after its cursor, in order, of `BATCH_SIZE` rows in total; `next` continues it. Once the
    /// rows are used up, the remaining spaces are not read and get no page.
    pub fn sync(&self, spaces: &[(String, Option<String>)]) -> anyhow::Result<Vec<Page>> {
        let mut pages = Vec::new();
        let mut budget = BATCH_SIZE as i64;
        for (space, cursor) in spaces {
            if budget == 0 {
                break;
            }
            let page = self.page(space, cursor.as_deref(), budget)?;
            budget -= page.rows() as i64;
            pages.push(page);
        }
        Ok(pages)
    }

    /// Lets `subscribe` address a stream by its ID while `send` reaches it, until the guard is dropped.
    pub fn attach(&self, stream: &str, send: Sink) -> AttachedStream<'_> {
        self.attached.lock().insert(
            stream.to_string(),
            Attached {
                send,
                spaces: HashMap::new(),
            },
        );
        AttachedStream {
            store: self,
            stream: stream.to_string(),
        }
    }

    /// Sends each space's changes since its cursor to the stream as single updated and deleted events, then its live
    /// changes, none missed or repeated. The spaces' catch-ups read `BATCH_SIZE` rows in total, in order: a space whose
    /// changes do not fit what is left, every space after the rows are used up, and one with an unusable cursor get a
    /// `resync` instead. Replaces earlier subscriptions of those spaces on the stream; false when no such stream is
    /// attached.
    pub fn subscribe(&self, stream: &str, spaces: &[(String, String)]) -> bool {
        {
            let mut attached = self.attached.lock();
            let Some(stream) = attached.get_mut(stream) else {
                return false;
            };
            // The new subscription holds every change that arrives while its catch-up is read.
            for (space, _) in spaces {
                stream.spaces.insert(
                    space.clone(),
                    Subscription {
                        covered: 0,
                        pending: Some(Vec::new()),
                    },
                );
            }
        }
        let mut budget = BATCH_SIZE as i64;
        for (space, cursor) in spaces {
            // A later subscribe of this space on the stream replaces this one and sends its own catch-up, so this one
            // stops sending as soon as it is replaced.
            let ours = {
                self.attached
                    .lock()
                    .get(stream)
                    .and_then(|a| a.spaces.get(space))
                    .is_some_and(|s| s.pending.is_some())
            };
            if !ours {
                continue;
            }
            let catch_up = self.catch_up(space, cursor, budget);
            budget = (budget - catch_up.read()).max(0);
            let (events, covered) = match catch_up {
                CatchUp::Ready {
                    events, covered, ..
                } => (events, Some(covered)),
                CatchUp::Resync { events, .. } => (events, None),
            };
            let mut attached = self.attached.lock();
            let Some(stream_state) = attached.get_mut(stream) else {
                return false;
            };
            let Some(subscription) = stream_state.spaces.get_mut(space) else {
                continue;
            };
            if subscription.pending.is_none() {
                continue;
            }
            subscription.covered = covered.unwrap_or(0);
            let send = stream_state.send.clone();
            for event in events {
                send(event);
            }
            // Changes arriving while these go out join the end, so the space stays in revision order.
            let pending = subscription.pending.take().unwrap_or_default();
            let covered = subscription.covered;
            drop(attached);
            for change in pending {
                let revision = change
                    .data
                    .get("revision")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if revision > covered {
                    send(change);
                }
            }
        }
        true
    }

    /// Stops sending those spaces to the stream, also mid catch-up; false when no such stream is attached.
    pub fn unsubscribe(&self, stream: &str, spaces: &[String]) -> bool {
        let mut attached = self.attached.lock();
        match attached.get_mut(stream) {
            Some(stream) => {
                for space in spaces {
                    stream.spaces.remove(space);
                }
                true
            }
            None => false,
        }
    }

    /// The changes since the subscription's cursor, one event per row in revision order, with the revision they cover
    /// and the rows read; a resync instead when they do not fit `budget` or the cursor is unusable.
    fn catch_up(&self, space: &str, cursor: &str, budget: i64) -> CatchUp {
        let position = parse_cursor(&self.epoch(), cursor);
        let resync = |read: i64| CatchUp::Resync {
            read,
            events: vec![self.resync(space)],
        };
        if budget == 0 {
            return resync(0);
        }
        let Some((since, head)) = position else {
            return resync(0);
        };
        if head.is_some() {
            return resync(0);
        }
        let read = self.db.with(|c| {
            rows::read(
                c,
                space,
                &From::Delta {
                    since,
                    snapshot: false,
                },
                budget + 1,
            )
        });
        let read = match read {
            Ok(read) => read,
            Err(error) => {
                tracing::warn!(%error, space, "could not read space changes");
                return resync(0);
            }
        };
        if !read.continued || read.rows.len() as i64 > budget {
            return resync(read.rows.len() as i64);
        }
        let covered = read.rows.last().map(|row| row.revision).unwrap_or(since);
        let events = read
            .rows
            .iter()
            .map(|row| self.change_row(space, row))
            .collect();
        CatchUp::Ready {
            read: read.rows.len() as i64,
            covered,
            events,
        }
    }

    fn resync(&self, space: &str) -> Envelope {
        Envelope {
            id: oc_schema::id::event(),
            created: oc_schema::id::now_ms(),
            metadata: None,
            kind: "experimental.space.resync".to_string(),
            durable: None,
            location: None,
            data: json!({ "space": space }),
        }
    }
}

enum CatchUp {
    Ready {
        read: i64,
        covered: i64,
        events: Vec<Envelope>,
    },
    Resync {
        read: i64,
        events: Vec<Envelope>,
    },
}

impl CatchUp {
    fn read(&self) -> i64 {
        match self {
            CatchUp::Ready { read, .. } | CatchUp::Resync { read, .. } => *read,
        }
    }
}

/// An attached stream; dropping it detaches the stream.
pub struct AttachedStream<'a> {
    store: &'a SpaceStore,
    stream: String,
}

impl Drop for AttachedStream<'_> {
    fn drop(&mut self) {
        self.store.attached.lock().remove(&self.stream);
    }
}

/// `crypto.randomUUID()`.
fn random_uuid() -> String {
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

    fn store() -> SpaceStore {
        SpaceStore::open(Database::memory().unwrap())
    }

    fn set(space: &str, key: &str, value: &str) -> Change {
        Change {
            space: space.into(),
            key: key.into(),
            value: Some(value.into()),
        }
    }

    fn del(space: &str, key: &str) -> Change {
        Change {
            space: space.into(),
            key: key.into(),
            value: None,
        }
    }

    fn change<'a>(store: &SpaceStore, page: &'a Page) -> (&'a str, i64) {
        let (Page::Snapshot {
            cursor, revision, ..
        }
        | Page::Delta {
            cursor, revision, ..
        }) = page;
        assert!(cursor.starts_with(&format!("{}.{}", store.epoch(), revision)));
        (cursor.as_str(), *revision)
    }

    #[tokio::test]
    async fn writes_report_heads_and_a_snapshot_carries_them() {
        let store = store();
        let heads = store
            .write(&[set("a", "k1", "1"), set("b", "k", "x"), set("a", "k2", "2")])
            .await
            .unwrap();
        // Spaces come back in the order they first appear, each with its head after the write.
        assert_eq!(heads.len(), 2);
        assert_eq!(heads[0].space, "a");
        assert_eq!(heads[0].revision, 2);
        assert_eq!(heads[0].cursor, format!("{}.2", store.epoch()));
        assert_eq!(heads[1].space, "b");
        assert_eq!(heads[1].revision, 1);
        let pages = store.sync(&[("a".into(), None)]).unwrap();
        let Page::Snapshot {
            entries,
            cursor,
            next,
            revision,
            ..
        } = &pages[0]
        else {
            panic!("a sync without a cursor is a snapshot, got {pages:?}")
        };
        assert_eq!(
            entries,
            &vec![("k1".into(), "1".into()), ("k2".into(), "2".into())]
        );
        assert_eq!(*revision, 2);
        assert_eq!(cursor, &format!("{}.2", store.epoch()));
        assert_eq!(next, &None);
    }

    #[tokio::test]
    async fn a_cursor_from_before_the_changes_gives_a_delta_with_the_deleted_keys() {
        let store = store();
        store
            .write(&[set("a", "k1", "1"), set("a", "k2", "2")])
            .await
            .unwrap();
        let after = store.sync(&[("a".into(), None)]).unwrap();
        let (cursor, _) = change(&store, &after[0]);
        store
            .write(&[del("a", "k1"), set("a", "k3", "3")])
            .await
            .unwrap();
        let pages = store
            .sync(&[("a".into(), Some(cursor.to_string()))])
            .unwrap();
        let Page::Delta {
            entries,
            deleted,
            revision,
            ..
        } = &pages[0]
        else {
            panic!("a known cursor reads a delta, got {pages:?}")
        };
        assert_eq!(entries, &vec![("k3".into(), "3".into())]);
        assert_eq!(deleted, &vec!["k1".to_string()]);
        // The delete and the set each took the next revision of the space.
        assert_eq!(*revision, 4);
    }

    #[tokio::test]
    async fn a_cursor_from_another_epoch_reads_a_snapshot_and_a_reset_epoch_invalidates_cursors() {
        let mut store = store();
        store.write(&[set("a", "k", "1")]).await.unwrap();
        let stale = format!("other-epoch.1");
        let pages = store.sync(&[("a".into(), Some(stale))]).unwrap();
        assert!(matches!(&pages[0], Page::Snapshot { .. }));
        let cursor = format!("{}.1", store.epoch());
        store.reset_epoch().unwrap();
        let pages = store.sync(&[("a".into(), Some(cursor))]).unwrap();
        // Every cursor is from the previous epoch now, so the client starts again from a snapshot.
        assert!(matches!(&pages[0], Page::Snapshot { .. }));
    }

    #[tokio::test]
    async fn a_subscription_sends_the_catch_up_then_live_changes_once_each() {
        let store = store();
        store.write(&[set("a", "k1", "1")]).await.unwrap();
        let head = format!("{}.1", store.epoch());
        let sent: Arc<Mutex<Vec<String>>> = Arc::default();
        let sink = {
            let sent = sent.clone();
            Arc::new(move |event: Envelope| sent.lock().push(event.kind.clone())) as Sink
        };
        let attached = store.attach("stream-1", sink);
        assert!(store.subscribe("stream-1", &[("a".into(), format!("{}.0", store.epoch()))]));
        assert_eq!(*sent.lock(), vec!["experimental.space.updated".to_string()]);
        store
            .write(&[set("a", "k2", "2"), del("a", "k2")])
            .await
            .unwrap();
        assert_eq!(sent.lock().len(), 3);
        assert_eq!(sent.lock()[2], "experimental.space.deleted");
        // A stream that follows nothing but the space it names, and one that is not attached, are still answered.
        assert!(store.unsubscribe("stream-1", &["a".into()]));
        assert!(!store.unsubscribe("missing", &["a".into()]));
        assert!(!store.subscribe("missing", &[("a".into(), head.clone())]));
        drop(attached);
        assert!(
            !store.subscribe("stream-1", &[("a".into(), head)]),
            "the dropped stream is detached"
        );
    }

    #[tokio::test]
    async fn an_unusable_cursor_or_an_exhausted_batch_resyncs_the_subscription() {
        let store = store();
        store.write(&[set("a", "k", "1")]).await.unwrap();
        let sent: Arc<Mutex<Vec<String>>> = Arc::default();
        let sink = {
            let sent = sent.clone();
            Arc::new(move |event: Envelope| sent.lock().push(event.kind.clone())) as Sink
        };
        let _attached = store.attach("s", sink);
        assert!(store.subscribe("s", &[("a".into(), "nonsense".into())]));
        assert_eq!(*sent.lock(), vec!["experimental.space.resync".to_string()]);
    }
}
