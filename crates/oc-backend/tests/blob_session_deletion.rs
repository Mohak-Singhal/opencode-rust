//! Session deletion keeps blobs (matrix: "Session deletion keeps blobs").
//!
//! `blob_create` checks only that a *named* session exists at create time; once the blob is
//! stored, deleting that session must not take its blobs with it — they stay readable and
//! listable by the (now deleted) session's ID.

use std::sync::Arc;

use oc_backend::Engine;
use oc_server::RequestContext;
use oc_server::generated::{
    BlobInfo, ExperimentalBlobCreateRequest, ExperimentalBlobGetRequest,
    ExperimentalBlobListRequest,
};

fn engine() -> (Arc<Engine>, Arc<oc_core::app::App>, tempfile::TempDir) {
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
    let app = oc_core::app::App::new(global, oc_storage::Database::memory().unwrap(), "test");
    let engine = Engine::new(app.clone());
    let work = path("work");
    let _ = work;
    (engine, app, root)
}

fn ctx(content_type: Option<&str>) -> RequestContext {
    let mut ctx = RequestContext::for_test("/tmp");
    if let Some(value) = content_type {
        ctx.headers.insert(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_str(value).unwrap(),
        );
    }
    ctx
}

#[tokio::test]
async fn deleting_a_session_keeps_its_blobs_readable_and_listed() {
    let (engine, app, root) = engine();
    let work = root.path().join("work");
    let session = app
        .sessions
        .create(oc_core::session::CreateInput {
            location: Some(oc_schema::types::LocationRef {
                directory: work.display().to_string(),
                workspace_id: None,
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    let sid = session.id.clone();

    let created = engine
        .blob_create(
            &ctx(Some("text/plain")),
            ExperimentalBlobCreateRequest {
                name: Some("kept".into()),
                session_id: Some(sid.clone()),
                body: bytes::Bytes::from_static(b"hello blob"),
            },
        )
        .await
        .unwrap();
    let blob_id = match &created {
        oc_server::generated::BlobInfo::File(f) => f.id.clone(),
        other => panic!("text blob should be a file variant: {other:?}"),
    };

    // Delete the owning session.
    app.sessions.remove(&sid).unwrap();

    // The blob is still fully readable...
    let read = engine
        .blob_get(
            &ctx(None),
            ExperimentalBlobGetRequest {
                blob_id: blob_id.clone(),
            },
        )
        .await
        .unwrap();
    match &read {
        oc_server::generated::BlobInfo::File(f) => {
            assert_eq!(f.id, blob_id);
            assert_eq!(f.session_id.as_deref(), Some(sid.as_str()));
            assert_eq!(f.name.as_deref(), Some("kept"));
        }
        other => panic!("expected file variant: {other:?}"),
    }
    assert!(app.blobs.get(&blob_id).is_ok());

    // ...and still listed under the deleted session's ID.
    let listed = engine
        .blob_list(
            &ctx(None),
            ExperimentalBlobListRequest {
                session_id: Some(sid.clone()),
                mime: None,
                limit: None,
                cursor: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(listed.data.len(), 1);
    match &listed.data[0] {
        BlobInfo::File(f) => assert_eq!(f.id, blob_id),
        other => panic!("expected file variant: {other:?}"),
    }

    // But a *new* blob cannot be created against the deleted session.
    let err = engine
        .blob_create(
            &ctx(Some("text/plain")),
            ExperimentalBlobCreateRequest {
                name: None,
                session_id: Some(sid),
                body: bytes::Bytes::from_static(b"late"),
            },
        )
        .await;
    assert!(err.is_err(), "creating against a deleted session must fail");
}
