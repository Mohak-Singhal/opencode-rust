//! Per-session registry entries: the live process, its saved record and idle/stop handling.

use super::super::convert::ToolResult;
use super::super::process::PendingTools;
use super::super::session::ClaudeSession;
use super::super::sync;
use super::super::sync::Record;
use super::IDLE;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(super) struct Live {
    pub(super) session: Arc<ClaudeSession>,
    pub(super) pending: Arc<PendingTools>,
    pub(super) model: Mutex<String>,
    pub(super) effort: Mutex<Option<String>>,
    pub(super) launch: String,
    pub(super) waiting: Mutex<Option<Vec<String>>>,
}

pub(super) struct Active {
    pub(super) cancel: CancellationToken,
    pub(super) done: tokio::sync::watch::Receiver<bool>,
}

#[derive(Default)]
pub(super) struct EntryData {
    pub(super) process: Option<Arc<Live>>,
    pub(super) record: Option<Record>,
    pub(super) config_dir: Option<String>,
    pub(super) idle: Option<tokio::task::AbortHandle>,
    pub(super) active: Option<Active>,
}

pub(super) struct Entry {
    pub(super) lock: tokio::sync::Mutex<()>,
    pub(super) data: Mutex<EntryData>,
}

impl Entry {
    pub(super) fn new() -> Arc<Entry> {
        Arc::new(Entry {
            lock: tokio::sync::Mutex::new(()),
            data: Mutex::new(EntryData::default()),
        })
    }

    pub(super) fn process(&self) -> Option<Arc<Live>> {
        self.data.lock().process.clone()
    }
}

pub(super) struct Continuation {
    pub(super) end: usize,
    pub(super) results: Vec<(String, ToolResult)>,
}

/// The turn's view of the reply, for the saved checkpoints.
#[derive(Default)]
pub(super) struct TurnLog {
    pub(super) reply: Vec<Value>,
    pub(super) tool_messages: HashMap<String, String>,
    pub(super) seen: HashSet<String>,
    pub(super) message_id: Option<String>,
    pub(super) waiting: Vec<String>,
}

pub(super) fn arm_idle(entry: &Arc<Entry>) {
    let weak = Arc::downgrade(entry);
    let task = tokio::spawn(async move {
        tokio::time::sleep(IDLE).await;
        let Some(entry) = weak.upgrade() else { return };
        let _guard = entry.lock.lock().await;
        stop(&entry).await;
    });
    if let Some(previous) = entry.data.lock().idle.replace(task.abort_handle()) {
        previous.abort();
    }
}

pub(super) async fn stop(entry: &Arc<Entry>) {
    let Some(process) = entry.process() else {
        return;
    };
    process.session.stop().await;
    process.pending.clear();
    let mut data = entry.data.lock();
    if data
        .process
        .as_ref()
        .is_some_and(|p| Arc::ptr_eq(p, &process))
    {
        data.process = None;
    }
}

pub(super) async fn interrupt(entry: &Arc<Entry>) -> Result<(), String> {
    let Some(process) = entry.process() else {
        return Ok(());
    };
    let result = process.session.interrupt().await;
    process.pending.clear();
    *process.waiting.lock() = None;
    result
}
