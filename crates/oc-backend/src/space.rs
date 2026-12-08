//! `experimental.space.*` (`server/src/handlers/space.ts`): client-defined state, written through
//! the store and read back as pages. The size and repetition checks are the handler's; the
//! store's write, sync and subscriptions do the rest.

use oc_server::ApiError;
use oc_server::generated as api;

use crate::Engine;

/// The most UTF-8 bytes a write's values may hold in total (`Space.MaxValueBytes`).
const MAX_VALUE_BYTES: usize = 1024 * 1024;

fn repeated<'a>(spaces: impl IntoIterator<Item = &'a str>) -> bool {
    let mut seen = std::collections::HashSet::new();
    spaces.into_iter().any(|space| !seen.insert(space))
}

fn repeated_space() -> ApiError {
    ApiError::invalid_request("Each space may appear only once").with_field("spaces")
}

fn stream_not_found() -> ApiError {
    ApiError::invalid_request("No open event stream has this ID")
        .with_kind("stream_not_found")
        .with_field("stream")
}

pub(crate) async fn write(
    engine: &Engine,
    body: api::ExperimentalSpaceWriteBody,
) -> Result<api::ExperimentalSpaceWriteResponse, ApiError> {
    let bytes: usize = body
        .changes
        .iter()
        .filter_map(|change| change.value.as_ref())
        .map(|value| value.len())
        .sum();
    if bytes > MAX_VALUE_BYTES {
        return Err(
            ApiError::invalid_request("Values exceed 1 MiB of UTF-8 in total")
                .with_field("changes"),
        );
    }
    let changes: Vec<oc_core::space::Change> = body
        .changes
        .iter()
        .map(|change| oc_core::space::Change {
            space: change.space.clone(),
            key: change.key.clone(),
            value: change.value.clone(),
        })
        .collect();
    let written = engine
        .app
        .spaces
        .write(&changes)
        .await
        .map_err(|e| ApiError::storage("could not reach the space store", e.to_string()))?;
    Ok(api::ExperimentalSpaceWriteResponse {
        spaces: written
            .into_iter()
            .map(|space| api::ExperimentalSpaceWriteResponseSpacesItem {
                space: space.space,
                revision: space.revision,
                cursor: space.cursor,
            })
            .collect(),
    })
}

pub(crate) fn sync(
    engine: &Engine,
    body: api::ExperimentalSpaceSyncBody,
) -> Result<api::ExperimentalSpaceSyncResponse, ApiError> {
    if repeated(body.spaces.iter().map(|item| item.space.as_str())) {
        return Err(repeated_space());
    }
    let requested: Vec<(String, Option<String>)> = body
        .spaces
        .iter()
        .map(|item| (item.space.clone(), item.cursor.clone()))
        .collect();
    let pages = engine
        .app
        .spaces
        .sync(&requested)
        .map_err(|e| ApiError::storage("could not reach the space store", e.to_string()))?;
    Ok(api::ExperimentalSpaceSyncResponse {
        pages: pages.iter().map(page).collect(),
    })
}

fn page(page: &oc_core::space::Page) -> api::SpacePage {
    use oc_core::space::Page;
    match page {
        Page::Snapshot {
            space,
            epoch,
            revision,
            entries,
            cursor,
            next,
        } => api::SpacePage::Snapshot(api::SpaceSnapshot {
            r#type: api::LitSnapshot,
            space: space.clone(),
            epoch: epoch.clone(),
            revision: *revision,
            entries: entries_of(entries),
            cursor: cursor.clone(),
            next: next.clone(),
        }),
        Page::Delta {
            space,
            epoch,
            revision,
            entries,
            cursor,
            next,
            deleted,
        } => api::SpacePage::Delta(api::SpaceDelta {
            r#type: api::LitDelta,
            space: space.clone(),
            epoch: epoch.clone(),
            revision: *revision,
            entries: entries_of(entries),
            cursor: cursor.clone(),
            next: next.clone(),
            deleted: deleted.clone(),
        }),
    }
}

fn entries_of(entries: &[(String, String)]) -> Vec<api::SpaceEntry> {
    entries
        .iter()
        .map(|(key, value)| api::SpaceEntry {
            key: key.clone(),
            value: value.clone(),
        })
        .collect()
}

pub(crate) fn subscribe(
    engine: &Engine,
    body: api::ExperimentalSpaceSubscribeBody,
) -> Result<(), ApiError> {
    if repeated(body.spaces.iter().map(|item| item.space.as_str())) {
        return Err(repeated_space());
    }
    let spaces: Vec<(String, String)> = body
        .spaces
        .iter()
        .map(|item| (item.space.clone(), item.cursor.clone()))
        .collect();
    if engine.app.spaces.subscribe(&body.stream, &spaces) {
        Ok(())
    } else {
        Err(stream_not_found())
    }
}

pub(crate) fn unsubscribe(
    engine: &Engine,
    body: api::ExperimentalSpaceUnsubscribeBody,
) -> Result<(), ApiError> {
    if repeated(body.spaces.iter().map(String::as_str)) {
        return Err(repeated_space());
    }
    if engine.app.spaces.unsubscribe(&body.stream, &body.spaces) {
        Ok(())
    } else {
        Err(stream_not_found())
    }
}

pub(crate) fn reset(engine: &Engine) -> Result<(), ApiError> {
    engine
        .app
        .spaces
        .reset_epoch()
        .map_err(|e| ApiError::storage("could not reach the space store", e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_server::generated::SpaceChange;
    use oc_server::generated::{
        ExperimentalSpaceSyncBody, ExperimentalSpaceSyncBodySpacesItem,
        ExperimentalSpaceUnsubscribeBody, ExperimentalSpaceWriteBody,
    };
    use std::sync::Arc;

    fn engine() -> (Arc<Engine>, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let path = |name: &str| {
            let path = root.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            path
        };
        let global = oc_util::Global {
            home: path("home"),
            data: path("data"),
            cache: path("cache"),
            config: path("config"),
            state: path("state"),
            tmp: path("tmp"),
            bin: path("bin"),
            log: path("log"),
            repos: path("repos"),
        };
        let app = oc_core::app::App::new(global, oc_storage::Database::memory().unwrap(), "1.2.3");
        (Engine::new(app), root)
    }

    /// The JSON body of a typed error, the way the response writes it.
    fn error_body(error: &ApiError) -> serde_json::Value {
        error.body()
    }

    fn change(space: &str, key: &str, value: Option<&str>) -> SpaceChange {
        SpaceChange {
            space: space.into(),
            key: key.into(),
            value: value.map(String::from),
        }
    }

    #[tokio::test]
    async fn write_reports_a_cursor_a_sync_reads_back() {
        let (engine, _root) = engine();
        let written = write(
            &engine,
            ExperimentalSpaceWriteBody {
                changes: vec![
                    change("app", "theme", Some("dark")),
                    change("app", "gone", None),
                ],
            },
        )
        .await
        .unwrap();
        // Deleting a key that was never stored changes nothing, so the space reports no head of its own.
        assert_eq!(written.spaces.len(), 1);
        assert_eq!(written.spaces[0].space, "app");
        assert_eq!(written.spaces[0].revision, 1);
        assert!(
            written.spaces[0]
                .cursor
                .starts_with(&format!("{}.1", engine.app.spaces.epoch()))
        );
        let synced = sync(
            &engine,
            ExperimentalSpaceSyncBody {
                spaces: vec![ExperimentalSpaceSyncBodySpacesItem {
                    space: "app".into(),
                    cursor: None,
                }],
            },
        )
        .unwrap();
        let api::SpacePage::Snapshot(page) = &synced.pages[0] else {
            panic!("a sync without a cursor reads a snapshot");
        };
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].key, "theme");
        assert_eq!(page.entries[0].value, "dark");
        assert_eq!(page.cursor, written.spaces[0].cursor);
    }

    #[tokio::test]
    async fn a_write_over_one_mebibyte_of_values_is_refused() {
        let (engine, _root) = engine();
        let value = "x".repeat(1024 * 1024 + 1);
        let error = write(
            &engine,
            ExperimentalSpaceWriteBody {
                changes: vec![change("app", "k", Some(&value))],
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.status(), 400);
        assert_eq!(error.tag(), Some("InvalidRequestError"));
        let body = error_body(&error);
        assert_eq!(body["message"], "Values exceed 1 MiB of UTF-8 in total");
        assert_eq!(body["field"], "changes");
    }

    #[tokio::test]
    async fn repeated_spaces_and_unknown_streams_are_refused() {
        let (engine, _root) = engine();
        let repeated = sync(
            &engine,
            ExperimentalSpaceSyncBody {
                spaces: vec![
                    ExperimentalSpaceSyncBodySpacesItem {
                        space: "a".into(),
                        cursor: None,
                    },
                    ExperimentalSpaceSyncBodySpacesItem {
                        space: "a".into(),
                        cursor: None,
                    },
                ],
            },
        )
        .unwrap_err();
        assert_eq!(
            error_body(&repeated)["message"],
            "Each space may appear only once"
        );
        assert_eq!(error_body(&repeated)["field"], "spaces");
        let unknown = unsubscribe(
            &engine,
            ExperimentalSpaceUnsubscribeBody {
                stream: "missing".into(),
                spaces: vec!["a".into()],
            },
        )
        .unwrap_err();
        let body = error_body(&unknown);
        assert_eq!(body["kind"], "stream_not_found");
        assert_eq!(body["field"], "stream");
        assert_eq!(body["message"], "No open event stream has this ID");
        assert_eq!(unknown.status(), 400);
    }

    #[tokio::test]
    async fn a_subscription_reaches_an_attached_stream_and_reset_starts_a_new_epoch() {
        let (engine, _root) = engine();
        write(
            &engine,
            ExperimentalSpaceWriteBody {
                changes: vec![change("app", "k", Some("1"))],
            },
        )
        .await
        .unwrap();
        let epoch = engine.app.spaces.epoch();
        let sent = Arc::new(parking_lot::Mutex::new(Vec::<serde_json::Value>::new()));
        let stream = {
            let sent = sent.clone();
            engine.app.spaces.attach(
                "stream-1",
                Arc::new(move |event| sent.lock().push(serde_json::to_value(&event).unwrap())),
            )
        };
        subscribe(
            &engine,
            api::ExperimentalSpaceSubscribeBody {
                stream: "stream-1".into(),
                spaces: vec![api::ExperimentalSpaceSubscribeBodySpacesItem {
                    space: "app".into(),
                    cursor: format!("{epoch}.0"),
                }],
            },
        )
        .unwrap();
        assert_eq!(sent.lock()[0]["type"], "experimental.space.updated");
        assert_eq!(sent.lock()[0]["data"]["value"], "1");
        write(
            &engine,
            ExperimentalSpaceWriteBody {
                changes: vec![change("app", "k", None)],
            },
        )
        .await
        .unwrap();
        assert_eq!(sent.lock()[1]["type"], "experimental.space.deleted");
        drop(stream);
        reset(&engine).unwrap();
        assert_ne!(engine.app.spaces.epoch(), epoch);
    }
}
