//! The blob.* handlers (packages/server/src/handlers/blob.ts) over oc_core::blob_store.

use oc_core::blob::{BlobInfo, Size, Time};
use oc_server::ApiError;
use oc_server::RequestContext;
use oc_server::generated::{
    BlobAudio as ApiAudio, BlobAudioTime, BlobFile as ApiFile, BlobFileTime, BlobImage as ApiImage,
    BlobImageTime, BlobInfo as GeneratedInfo, BlobListResponse, BlobListResponseCursor, BlobSize,
    BlobVideo as ApiVideo, BlobVideoTime, ExperimentalBlobCreateRequest,
    ExperimentalBlobGetRequest, ExperimentalBlobListRequest, ExperimentalBlobRemoveRequest,
    ExperimentalBlobUpdateRequest,
};

use crate::engine::Engine;

/// The stored blob as the API's tagged union (toInfo: the type chooses the variant).
pub fn to_api(info: &BlobInfo) -> GeneratedInfo {
    let base = info.base();
    let Time { created, updated } = info.time();
    let (created, updated) = (created as f64, updated as f64);
    let size = info.size().map(|Size { width, height }| BlobSize {
        width: width as f64,
        height: height as f64,
    });
    let id = base.id.clone();
    let session_id = base.session_id.clone();
    let mime = base.mime.clone();
    let bytes = base.bytes as f64;
    let name = base.name.clone();
    let metadata = base.metadata.clone();
    match info {
        BlobInfo::Image(_) => GeneratedInfo::Image(ApiImage {
            r#type: Default::default(),
            id,
            session_id,
            mime,
            bytes,
            name,
            metadata,
            time: BlobImageTime { created, updated },
            size,
        }),
        BlobInfo::Video(video) => GeneratedInfo::Video(ApiVideo {
            r#type: Default::default(),
            id,
            session_id,
            mime,
            bytes,
            name,
            metadata,
            time: BlobVideoTime { created, updated },
            size,
            duration_ms: video.duration_ms.map(|ms| ms as f64),
        }),
        BlobInfo::Audio(audio) => GeneratedInfo::Audio(ApiAudio {
            r#type: Default::default(),
            id,
            session_id,
            mime,
            bytes,
            name,
            metadata,
            time: BlobAudioTime { created, updated },
            duration_ms: audio.duration_ms.map(|ms| ms as f64),
        }),
        BlobInfo::File(_) => GeneratedInfo::File(ApiFile {
            r#type: Default::default(),
            id,
            session_id,
            mime,
            bytes,
            name,
            metadata,
            time: BlobFileTime { created, updated },
        }),
    }
}

fn not_found(error: oc_core::blob_store::NotFound) -> ApiError {
    ApiError::blob_not_found(error.id)
}

impl Engine {
    pub async fn blob_list(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalBlobListRequest,
    ) -> Result<BlobListResponse, ApiError> {
        let limit = match req.limit.as_deref() {
            None => None,
            Some(raw) => match raw.parse::<i64>() {
                Ok(value) if value > 0 => Some(value),
                _ => {
                    return Err(
                        ApiError::invalid_request("limit must be a positive integer")
                            .with_field("limit"),
                    );
                }
            },
        };
        let page = self
            .app
            .blobs
            .list(oc_core::blob_store::ListQuery {
                session_id: req.session_id,
                mime: req.mime,
                limit,
                cursor: req.cursor,
            })
            .map_err(|e| ApiError::invalid_cursor(e.message))?;
        Ok(BlobListResponse {
            data: page.data.iter().map(to_api).collect(),
            cursor: BlobListResponseCursor {
                previous: page.previous,
                next: page.next,
            },
        })
    }

    pub async fn blob_create(
        &self,
        ctx: &RequestContext,
        req: ExperimentalBlobCreateRequest,
    ) -> Result<GeneratedInfo, ApiError> {
        // Checked only here: a deleted session's blobs are kept and still listed by its ID.
        if let Some(session) = &req.session_id
            && self
                .app
                .db
                .session_get(session)
                .map_err(|e| ApiError::defect(e.to_string()))?
                .is_none()
        {
            return Err(ApiError::session_not_found(session));
        }
        let mime = ctx
            .headers
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let info = self
            .app
            .blobs
            .write(
                &req.body,
                oc_core::blob_store::WriteOptions {
                    session_id: req.session_id,
                    name: req.name,
                    mime,
                },
            )
            .map_err(|e| ApiError::service_unavailable(e.message, Some("blob".into())))?;
        Ok(to_api(&info))
    }

    pub async fn blob_get(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalBlobGetRequest,
    ) -> Result<GeneratedInfo, ApiError> {
        let info = self.app.blobs.get(&req.blob_id).map_err(not_found)?;
        Ok(to_api(&info))
    }

    pub async fn blob_content(
        &self,
        _ctx: &RequestContext,
        req: oc_server::generated::ExperimentalBlobContentRequest,
    ) -> Result<oc_server::BlobFile, ApiError> {
        let (info, path) = self.app.blobs.content(&req.blob_id).map_err(not_found)?;
        Ok(oc_server::BlobFile {
            path,
            mime: info.mime().to_string(),
            bytes: info.bytes() as u64,
        })
    }

    pub async fn blob_update(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalBlobUpdateRequest,
    ) -> Result<GeneratedInfo, ApiError> {
        if let Some(metadata) = &req.body.metadata {
            let encoded = serde_json::Value::Object(metadata.clone()).to_string();
            if encoded.len() > oc_core::blob_store::METADATA_LIMIT {
                return Err(ApiError::invalid_request(format!(
                    "metadata must be at most {} bytes as JSON",
                    oc_core::blob_store::METADATA_LIMIT
                ))
                .with_field("metadata"));
            }
        }
        let info = self
            .app
            .blobs
            .update(
                &req.blob_id,
                req.body.name.as_deref(),
                req.body.metadata.as_ref(),
            )
            .map_err(not_found)?;
        Ok(to_api(&info))
    }

    pub async fn blob_remove(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalBlobRemoveRequest,
    ) -> Result<(), ApiError> {
        self.app.blobs.remove(&req.blob_id).map_err(not_found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_server::generated::{
        BlobUpdatePayload, ExperimentalBlobCreateRequest, ExperimentalBlobListRequest,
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

    fn create(
        body: &'static [u8],
        session: Option<&str>,
        name: Option<&str>,
    ) -> ExperimentalBlobCreateRequest {
        ExperimentalBlobCreateRequest {
            name: name.map(str::to_string),
            session_id: session.map(str::to_string),
            body: bytes::Bytes::from_static(body),
        }
    }

    fn id_of(info: &GeneratedInfo) -> String {
        match info {
            GeneratedInfo::Image(blob) => blob.id.clone(),
            GeneratedInfo::Video(blob) => blob.id.clone(),
            GeneratedInfo::Audio(blob) => blob.id.clone(),
            GeneratedInfo::File(blob) => blob.id.clone(),
        }
    }

    #[tokio::test]
    async fn crud_round_trip() {
        let (engine, _root) = engine();
        let created = engine
            .blob_create(
                &ctx(Some("text/plain")),
                create(b"hello blob", None, Some("greeting")),
            )
            .await
            .unwrap();
        let id = id_of(&created);
        assert!(oc_core::blob::is_id(&id));
        let GeneratedInfo::File(file) = &created else {
            panic!("text is a file, not an image");
        };
        assert_eq!(file.mime, "text/plain");
        assert_eq!(file.name.as_deref(), Some("greeting"));
        assert_eq!(file.bytes, 10.0);

        let read = engine
            .blob_get(
                &ctx(None),
                ExperimentalBlobGetRequest {
                    blob_id: id.clone(),
                },
            )
            .await
            .unwrap();
        assert_eq!(id_of(&read), id);

        let listed = engine
            .blob_list(
                &ctx(None),
                ExperimentalBlobListRequest {
                    session_id: None,
                    mime: None,
                    limit: None,
                    cursor: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(listed.data.len(), 1);
        assert!(listed.cursor.previous.is_some() && listed.cursor.next.is_some());

        let mut metadata = serde_json::Map::new();
        metadata.insert("source".into(), serde_json::json!("test"));
        let updated = engine
            .blob_update(
                &ctx(None),
                ExperimentalBlobUpdateRequest {
                    blob_id: id.clone(),
                    body: BlobUpdatePayload {
                        name: Some("renamed".into()),
                        metadata: Some(metadata),
                    },
                },
            )
            .await
            .unwrap();
        let GeneratedInfo::File(file) = &updated else {
            panic!("the type never changes");
        };
        assert_eq!(file.name.as_deref(), Some("renamed"));
        assert_eq!(
            file.metadata.as_ref().unwrap().get("source"),
            Some(&serde_json::json!("test"))
        );
        assert_eq!(file.bytes, 10.0);

        let content = engine
            .blob_content(
                &ctx(None),
                oc_server::generated::ExperimentalBlobContentRequest {
                    blob_id: id.clone(),
                },
            )
            .await
            .unwrap();
        assert_eq!(std::fs::read(&content.path).unwrap(), b"hello blob");
        assert_eq!(content.mime, "text/plain");
        assert_eq!(content.bytes, 10);

        engine
            .blob_remove(
                &ctx(None),
                ExperimentalBlobRemoveRequest {
                    blob_id: id.clone(),
                },
            )
            .await
            .unwrap();
        let missing = engine
            .blob_get(
                &ctx(None),
                ExperimentalBlobGetRequest {
                    blob_id: id.clone(),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(missing.status(), 404);
        let ApiError::Typed { body, .. } = &missing else {
            panic!("a typed BlobNotFoundError");
        };
        assert_eq!(body["_tag"], "BlobNotFoundError");
        assert_eq!(body["blobID"], serde_json::json!(id));
        assert!(!content.path.exists(), "the bytes go with the last row");
    }

    #[tokio::test]
    async fn identical_bytes_share_one_file() {
        let (engine, _root) = engine();
        let first = engine
            .blob_create(&ctx(None), create(b"same bytes", None, None))
            .await
            .unwrap();
        let second = engine
            .blob_create(&ctx(None), create(b"same bytes", None, None))
            .await
            .unwrap();
        let (a, b) = (id_of(&first), id_of(&second));
        assert_ne!(a, b, "each upload is its own blob");
        let path = |id: &str| engine.app.blobs.content(id).unwrap().1;
        let shared = path(&a);
        assert_eq!(shared, path(&b));
        engine
            .blob_remove(&ctx(None), ExperimentalBlobRemoveRequest { blob_id: a })
            .await
            .unwrap();
        assert!(
            shared.exists(),
            "the shared file survives while one row names it"
        );
        engine
            .blob_remove(&ctx(None), ExperimentalBlobRemoveRequest { blob_id: b })
            .await
            .unwrap();
        assert!(!shared.exists());
    }

    #[tokio::test]
    async fn create_rejects_a_session_that_does_not_exist() {
        let (engine, _root) = engine();
        let error = engine
            .blob_create(&ctx(None), create(b"x", Some("ses_missing"), None))
            .await
            .unwrap_err();
        assert_eq!(error.status(), 404);
        let ApiError::Typed { body, .. } = &error else {
            panic!("a typed SessionNotFoundError");
        };
        assert_eq!(body["_tag"], "SessionNotFoundError");
        assert_eq!(
            engine
                .app
                .blobs
                .list(oc_core::blob_store::ListQuery::default())
                .unwrap()
                .data
                .len(),
            0
        );
    }

    #[tokio::test]
    async fn update_bounds_metadata_and_keeps_what_it_is_not_given() {
        let (engine, _root) = engine();
        let created = engine
            .blob_create(&ctx(None), create(b"x", None, Some("kept")))
            .await
            .unwrap();
        let id = id_of(&created);
        let mut metadata = serde_json::Map::new();
        metadata.insert(
            "big".into(),
            serde_json::json!("x".repeat(oc_core::blob_store::METADATA_LIMIT)),
        );
        let error = engine
            .blob_update(
                &ctx(None),
                ExperimentalBlobUpdateRequest {
                    blob_id: id.clone(),
                    body: BlobUpdatePayload {
                        name: None,
                        metadata: Some(metadata),
                    },
                },
            )
            .await
            .unwrap_err();
        assert_eq!(error.status(), 400);
        let ApiError::Typed { body, .. } = &error else {
            panic!("a typed InvalidRequestError");
        };
        assert_eq!(body["_tag"], "InvalidRequestError");
        assert_eq!(body["field"], "metadata");

        let kept = engine
            .blob_update(
                &ctx(None),
                ExperimentalBlobUpdateRequest {
                    blob_id: id,
                    body: BlobUpdatePayload {
                        name: None,
                        metadata: None,
                    },
                },
            )
            .await
            .unwrap();
        let GeneratedInfo::File(file) = &kept else {
            panic!("a file")
        };
        assert_eq!(file.name.as_deref(), Some("kept"));
    }

    #[tokio::test]
    async fn list_rejects_a_bad_cursor_and_a_bad_limit() {
        let (engine, _root) = engine();
        let bad_cursor = engine
            .blob_list(
                &ctx(None),
                ExperimentalBlobListRequest {
                    session_id: None,
                    mime: None,
                    limit: None,
                    cursor: Some("not-a-cursor".into()),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(bad_cursor.status(), 400);

        let bad_limit = engine
            .blob_list(
                &ctx(None),
                ExperimentalBlobListRequest {
                    session_id: None,
                    mime: None,
                    limit: Some("0".into()),
                    cursor: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(bad_limit.status(), 400);
        let ApiError::Typed { body, .. } = &bad_limit else {
            panic!("typed")
        };
        assert_eq!(body["field"], "limit");
    }

    #[tokio::test]
    async fn the_type_follows_the_bytes_not_the_claim() {
        let (engine, _root) = engine();
        // PNG magic bytes, uploaded as a text file.
        let png: &'static [u8] =
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89";
        let created = engine
            .blob_create(&ctx(Some("text/plain")), create(png, None, None))
            .await
            .unwrap();
        assert!(matches!(created, GeneratedInfo::Image(_)));
        let GeneratedInfo::Image(image) = created else {
            panic!("an image")
        };
        assert_eq!(image.mime, "image/png");
    }
}
