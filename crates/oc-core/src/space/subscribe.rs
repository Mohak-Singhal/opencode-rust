//! Event stream attachment and subscriptions: catch-up reads followed by live changes.

use std::collections::HashMap;

use serde_json::{Value, json};

use oc_schema::event::Envelope;
use oc_storage::space::{self as rows, From};

use super::page::parse_cursor;
use super::{Attached, BATCH_SIZE, Sink, SpaceStore, Subscription};

impl SpaceStore {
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
