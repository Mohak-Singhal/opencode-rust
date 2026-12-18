//! Revert staging/clear/commit and per-turn diffs (`SessionDiff.turn`).

use indexmap::IndexMap;
use oc_core::bus::without_location as unlocated;
use oc_core::inbox::Scope;
use oc_schema::event::SessionEvent;
use oc_schema::types::Revert;
use oc_server::{ApiError, generated as api};
use serde_json::Value;

use crate::engine::Engine;
use crate::store;
use crate::util::{conv, defect, defect_chain};

impl Engine {
    pub async fn revert_stage(
        &self,
        id: &str,
        message_id: &str,
        files: Option<bool>,
    ) -> Result<api::SessionRevert, ApiError> {
        let (session, loc) = self.session_scope(id).await?;
        if self.is_active(id) {
            return Err(ApiError::session_busy(id));
        }
        tracing::info!(
            session = id,
            message = message_id,
            ?files,
            "session.revert.stage"
        );
        let revert_files = files != Some(false);
        let snapshots = &loc.snapshots;
        // plan: files touched by assistant steps after the boundary, first start snapshot wins.
        let boundary = store::message_seq(&self.app.db, id, message_id).map_err(defect)?;
        let Some(boundary) = boundary else {
            return Err(ApiError::message_not_found(id, message_id));
        };
        // Upstream `beforeRestore` (5ddb4ca8): after validating the boundary message, cancel the
        // session's backgrounded REPL runs and forget its warm REPL before files are captured/restored.
        if let Some(repl) = &self.app.sessions.repl {
            for run_id in repl.background_runs(id) {
                self.app.jobs.cancel(&run_id);
            }
            repl.forget(id);
        }
        let original = if revert_files {
            match session.revert.as_ref().and_then(|r| r.snapshot.clone()) {
                Some(s) => Some(oc_git::git::TreeId(s)),
                None => snapshots.capture().await,
            }
        } else {
            session
                .revert
                .as_ref()
                .and_then(|r| r.snapshot.clone())
                .map(oc_git::git::TreeId)
        };
        let mut next: IndexMap<String, String> = IndexMap::new();
        if revert_files {
            for row in store::rows_of_types(&self.app.db, id, &["assistant"]).map_err(defect)? {
                if row.seq <= boundary {
                    continue;
                }
                let data = row.data();
                let Some(start) = data.pointer("/snapshot/start").and_then(Value::as_str) else {
                    continue;
                };
                for file in data
                    .pointer("/snapshot/files")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(f) = file.as_str() {
                        next.entry(f.to_string())
                            .or_insert_with(|| start.to_string());
                    }
                }
            }
        }
        let mut restore: IndexMap<String, String> = IndexMap::new();
        if let Some(o) = &original {
            for f in session
                .revert
                .as_ref()
                .and_then(|r| r.files.as_ref())
                .into_iter()
                .flatten()
            {
                restore.insert(f.file.clone(), o.0.clone());
            }
        }
        if revert_files {
            for (f, t) in &next {
                restore.insert(f.clone(), t.clone());
            }
        }
        let snapshot_err = |e: oc_git::SnapshotError| {
            ApiError::unknown(format!("failed to stage session revert ({id}): {e}"))
        };
        if !restore.is_empty() {
            let plan: Vec<(String, oc_git::git::TreeId)> = restore
                .into_iter()
                .map(|(f, t)| (f, oc_git::git::TreeId(t)))
                .collect();
            snapshots.restore(&plan).await.map_err(snapshot_err)?;
        }
        let diffs = if revert_files {
            match &original {
                Some(o) => {
                    let paths: Vec<String> = next.keys().cloned().collect();
                    let to = snapshots.capture().await.unwrap_or_else(|| o.clone());
                    snapshots
                        .diff(o, &to, None, Some(paths))
                        .await
                        .map_err(snapshot_err)?
                }
                None => vec![],
            }
        } else {
            vec![]
        };
        let revert = Revert {
            message_id: message_id.to_string(),
            part_id: None,
            snapshot: if revert_files {
                original.map(|o| o.0)
            } else {
                None
            },
            files: Some(diffs),
        };
        self.app
            .bus
            .commit_one(SessionEvent::RevertStaged {
                session_id: id.into(),
                revert: revert.clone(),
            })
            .map_err(defect_chain)?;
        conv(&revert)
    }

    pub async fn revert_clear(&self, id: &str) -> Result<(), ApiError> {
        let (session, loc) = self.session_scope(id).await?;
        if self.is_active(id) {
            return Err(ApiError::session_busy(id));
        }
        tracing::info!(session = id, "session.revert.clear");
        if let Some(repl) = &self.app.sessions.repl {
            repl.forget(id);
        }
        if let Some(revert) = &session.revert {
            if let Some(original) = &revert.snapshot {
                let plan: Vec<(String, oc_git::git::TreeId)> = revert
                    .files
                    .iter()
                    .flatten()
                    .map(|f| (f.file.clone(), oc_git::git::TreeId(original.clone())))
                    .collect();
                loc.snapshots.restore(&plan).await.map_err(|e| {
                    ApiError::unknown(format!("failed to clear session revert ({id}): {e}"))
                })?;
            }
            self.app
                .bus
                .commit_one(SessionEvent::RevertCleared {
                    session_id: id.into(),
                })
                .map_err(defect_chain)?;
        }
        self.wake(id, Scope::Input);
        Ok(())
    }

    pub async fn revert_commit(&self, id: &str) -> Result<(), ApiError> {
        let session = self.session(id)?;
        if self.is_active(id) {
            return Err(ApiError::session_busy(id));
        }
        tracing::info!(session = id, "session.revert.commit");
        // The route runs outside any location since 2.2 (unlike a commit staged by the next prompt).
        unlocated(|| self.app.sessions.commit_revert(&session)).map_err(defect_chain)
    }

    /// `SessionDiff.turn`.
    pub async fn diff(
        &self,
        id: &str,
        from: Option<String>,
        to: Option<String>,
        context: Option<i64>,
    ) -> Result<Vec<api::FileDiffInfo>, ApiError> {
        let session = self.session(id)?;
        let db = &self.app.db;
        // Only `seq`s and point lookups by id: the `(session_id, type, seq)` index answers these
        // without reading message rows, which can be megabytes each.
        let users = store::seqs_of_type(db, id, "user").map_err(defect)?;
        let markers = store::seqs_of_type(db, id, "idle").map_err(defect)?;
        let resolve = |field: &str, mid: &str| -> Result<(String, i64), ApiError> {
            let (row_id, kind, seq) = store::message_ref(db, id, mid)
                .map_err(defect)?
                .ok_or_else(|| ApiError::message_not_found(id, mid))?;
            if kind != "user" {
                return Err(ApiError::invalid_request(format!(
                    "Message {mid} is not a user message"
                ))
                .with_field(field));
            }
            Ok((row_id, seq))
        };
        let anchor = match &from {
            Some(f) => resolve("from", f)?,
            None => match store::last_of_type(db, id, "user").map_err(defect)? {
                Some(user) => user,
                None => return Ok(vec![]),
            },
        };
        let last = match &to {
            Some(t) => resolve("to", t)?,
            None => anchor.clone(),
        };
        if last.1 < anchor.1 {
            return Err(ApiError::invalid_request(format!(
                "Message {} precedes {}",
                last.0, anchor.0
            ))
            .with_field("to"));
        }
        // Without any marker, history predates idle markers and a prompt's turn ends at the next prompt.
        let legacy = markers.is_empty();
        let opened = markers
            .iter()
            .rev()
            .find(|seq| **seq < anchor.1)
            .copied()
            .unwrap_or(-1);
        let start = if legacy {
            anchor.1
        } else {
            users
                .iter()
                .find(|seq| **seq > opened)
                .copied()
                .unwrap_or(anchor.1)
        };
        let end = if legacy {
            users.iter().find(|seq| **seq > last.1).copied()
        } else {
            markers.iter().find(|seq| **seq > last.1).copied()
        };
        let steps = store::diff_steps(db, id, start, end).map_err(defect)?;
        let (Some(first), Some(final_)) = (steps.first(), steps.last()) else {
            return Ok(vec![]);
        };
        let Some(from_tree) = steps
            .iter()
            .find_map(|s| s.start.clone().filter(|tree| !tree.is_empty()))
        else {
            return Ok(vec![]);
        };
        let switches = store::location_switches(db, id).map_err(defect)?;
        if switches
            .iter()
            .any(|(seq, _, _)| *seq > first.seq && *seq < final_.seq)
        {
            return Err(
                ApiError::invalid_request("Turn range spans a location change").with_field("to"),
            );
        }
        let directory_of = |location: &Option<String>| {
            location
                .as_deref()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .and_then(|value| {
                    value
                        .get("directory")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
        };
        let before = switches
            .iter()
            .rev()
            .find(|(seq, _, _)| *seq < first.seq)
            .and_then(|(_, location, _)| directory_of(location));
        let after = switches
            .iter()
            .find(|(seq, _, _)| *seq > first.seq)
            .and_then(|(_, _, previous)| directory_of(previous));
        let directory = before
            .or(after)
            .unwrap_or_else(|| session.location.directory.clone());
        let recorded = steps
            .iter()
            .rev()
            .find_map(|s| s.end.clone().filter(|tree| !tree.is_empty()));
        let loc = self.locations.get(&directory).await?;
        let running = self.is_active(id) && !final_.completed;
        let to_tree = if running {
            loc.snapshots.capture().await.map(|t| t.0).or(recorded)
        } else {
            recorded
        };
        let Some(to_tree) = to_tree else {
            return Ok(vec![]);
        };
        let diffs = loc
            .snapshots
            .diff(
                &oc_git::git::TreeId(from_tree),
                &oc_git::git::TreeId(to_tree),
                Some(
                    context
                        .map(|c| c.max(0) as u64)
                        .unwrap_or(oc_git::patch::PATCH_CONTEXT_LINES),
                ),
                None,
            )
            .await
            .map_err(|e| ApiError::unknown(format!("failed to diff session turn ({id}): {e}")))?;
        conv(diffs)
    }
}
