//! Suspend bookkeeping (leaf-1.2.3): pure state mirroring upstream
//! repl.ts suspendEntryOnce/flushSuspendedOnce/resume/dropResumed
//! registries, plus the empty-notice predicate (split from `repl`).

use std::collections::HashMap;

use oc_schema::message::{AssistantContent, CompactionStatus, Message, ToolState};

use super::NOTICE_KIND;

#[derive(Default)]
pub struct SuspendGate {
    consumed_hashes: std::collections::HashSet<String>,
    pending_dropped: HashMap<String, std::collections::HashSet<String>>,
}

impl SuspendGate {
    /// Records a snapshot hash as consumed; returns false if it already was
    /// (upstream `consumedHashes` dedupe: a second resume must fail).
    pub fn consume(&mut self, hash: &str) -> bool {
        self.consumed_hashes.insert(hash.to_string())
    }

    pub fn is_consumed(&self, hash: &str) -> bool {
        self.consumed_hashes.contains(hash)
    }

    /// Pre-discards a run from a not-yet-consumed suspended snapshot
    /// (upstream `pendingDroppedRuns`, e.g. drop before resume after restart).
    pub fn pre_drop(&mut self, hash: &str, run_id: &str) {
        if self.consumed_hashes.contains(hash) {
            return;
        }
        self.pending_dropped
            .entry(hash.to_string())
            .or_default()
            .insert(run_id.to_string());
    }

    /// Drains pre-dropped runs for a hash being resumed now.
    pub fn take_dropped(&mut self, hash: &str) -> std::collections::HashSet<String> {
        self.pending_dropped.remove(hash).unwrap_or_default()
    }
}

/// SQL for the suspend-time staged-blob flush (upstream `flushPendingBlobs`):
/// inserts live staged blobs + refs in one transaction WITHOUT touching the
/// root snapshot row. Returns the hashes flushed.
pub fn flush_suspended_blobs_in_tx(
    conn: &rusqlite::Connection,
    session_id: &str,
    staged: &[(String, usize, Vec<u8>)],
) -> Result<Vec<String>, String> {
    let mut flushed = Vec::new();
    for (hash, bytes, data) in staged {
        conn.execute(
            "INSERT INTO codemode_repl_blob (hash, bytes, data) VALUES (?1, ?2, ?3) ON CONFLICT(hash) DO NOTHING",
            rusqlite::params![hash, *bytes as i64, data],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO codemode_repl_blob_ref (session_id, hash) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
            rusqlite::params![session_id, hash],
        )
        .map_err(|e| e.to_string())?;
        flushed.push(hash.clone());
    }
    Ok(flushed)
}

/// True if history has a completed `execute` call or compaction since the last
/// empty-REPL notice (upstream `needsEmptyNotice`).
pub fn needs_empty_notice(messages: &[Message]) -> bool {
    for message in messages.iter().rev() {
        match message {
            Message::Synthetic { metadata, .. } => {
                if let Some(meta) = metadata
                    && meta.get("notice").and_then(|v| v.as_str()) == Some(NOTICE_KIND)
                {
                    return false;
                }
            }
            Message::Compaction(c) => {
                if matches!(c.status, CompactionStatus::Completed { .. }) {
                    return true;
                }
            }
            Message::Assistant(a)
                if a.content.iter().any(|part| {
                    matches!(part, AssistantContent::Tool { name, state, .. }
                        if name == "execute" && matches!(&**state, ToolState::Completed { .. }))
                }) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}
