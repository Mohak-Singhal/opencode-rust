//! The space store (`server/src/space-store.ts`): client-defined state served as pages and pushed to subscribed
//! streams as single events.
//!
//! Rows live in `oc_storage::space`; this keeps the epoch, turns cursors into reads and back, and remembers which
//! spaces each open event stream follows.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::broadcast;

use oc_schema::event::Envelope;
use oc_storage::Database;
use oc_storage::space::{self as rows};

mod page;
mod read;
mod subscribe;
mod write;

pub use page::{Page, entries_json};
pub use subscribe::AttachedStream;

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
mod tests;
