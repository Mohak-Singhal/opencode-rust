//! Unit tests for `video_generation`.

use super::*;
use crate::app::App;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn test_engine(config_json: Value) -> (tempfile::TempDir, Arc<Engine>, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let cfg = tmp.path().join("config");
    let cache = tmp.path().join("cache");
    let work = tmp.path().join("work");
    for d in [&data, &cfg, &cache, &work] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(work.join("opencode.json"), config_json.to_string()).unwrap();
    let mut global = oc_util::Global::resolve();
    global.config = cfg;
    global.data = data.clone();
    global.cache = cache;
    global.state = tmp.path().join("state");
    global.bin = tmp.path().join("bin");
    global.tmp = tmp.path().join("tmp");
    for d in [&global.state, &global.bin, &global.tmp] {
        std::fs::create_dir_all(d).unwrap();
    }
    let db = oc_storage::Database::open(&data.join("opencode.db"), &data).unwrap();
    let app = App::new(global, db, "2.4.2");
    let engine = Engine::new(app.clone(), &crate::services::default_services(&app));
    engine.install();
    (tmp, engine, work)
}

#[tokio::test]
async fn retention_and_expired_cleanup_removes_day_old_records() {
    let (_tmp, engine, _work) = test_engine(json!({})).await;
    let now = chrono::Utc::now().timestamp_millis();
    let old_id = "video_00000000000000000000000001";
    let fresh_id = "video_00000000000000000000000002";
    engine
        .app
        .db
        .kv_set(
            &key(old_id),
            &json!({
                "id": old_id,
                "status": "error",
                "reason": "failed",
                "error": "boom",
                "finished": now - (25 * 60 * 60 * 1000),
            }),
        )
        .unwrap();
    engine
        .app
        .db
        .kv_set(
            &key(fresh_id),
            &json!({
                "id": fresh_id,
                "status": "running",
                "remote": "r2",
                "model": { "providerID": "openrouter", "id": "test" },
                "directory": "/tmp",
                "created": now,
            }),
        )
        .unwrap();

    assert!(engine.generate_video_get(old_id).unwrap().is_none());
    assert_eq!(
        engine.generate_video_get(fresh_id).unwrap().unwrap()["status"],
        "running"
    );
}

#[tokio::test]
async fn mock_openrouter_video_start_poll_credentialed_download_and_cancel() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let origin_c = origin.clone();
    let mp4 = b"\x00\x00\x00\x14ftypmp42\x00\x00\x00\x00\x01\x02\x03\x04";
    let mp4_bytes = mp4.to_vec();

    let server = tokio::spawn(async move {
        for _ in 0..4 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("");
            let has_auth = req
                .to_ascii_lowercase()
                .contains("authorization: bearer or-secret");
            match path {
                "/v1/videos" => {
                    let body = json!({ "id": "or-remote-1", "status": "pending" }).to_string();
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(reply.as_bytes()).await;
                }
                "/v1/videos/or-remote-1" => {
                    let body = json!({
                        "id": "or-remote-1",
                        "status": "completed",
                        "unsigned_urls": [format!("{origin_c}/v1/videos/or-remote-1/content?index=0")],
                    })
                    .to_string();
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(reply.as_bytes()).await;
                }
                "/v1/videos/or-remote-1/content?index=0" => {
                    if !has_auth {
                        let _ = stream
                            .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
                            .await;
                    } else {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            mp4_bytes.len()
                        );
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(&mp4_bytes).await;
                    }
                }
                _ => {
                    let _ = stream
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                        .await;
                }
            }
        }
    });

    let (_tmp, engine, work) = test_engine(json!({
        "providers": {
            "openrouter": {
                "name": "OpenRouter",
                "package": "@opencode/ai/providers/openrouter",
                "settings": {
                    "apiKey": "or-secret",
                    "baseURL": format!("{origin}/v1")
                },
                "models": {
                    "test/video": {
                        "name": "Test Video",
                        "type": "video",
                        "package": "@opencode/ai/providers/openrouter/videos"
                    }
                }
            }
        }
    }))
    .await;

    let dir = work.display().to_string();
    let model = ModelRef {
        provider_id: "openrouter".into(),
        id: "test/video".into(),
        variant: None,
    };
    let MediaModel::Video(vm) = engine
        .media_model(&dir, MediaType::Video, &model)
        .await
        .unwrap()
    else {
        panic!("expected video model");
    };
    let mut req = VideoRequest::new(vm.clone(), "a kite");
    req.aspect = Some("16:9".into());
    let remote = oc_ai::video::start(engine.client.http(), req)
        .await
        .unwrap();
    assert_eq!(remote.id, "or-remote-1");

    let id = oc_schema::id::ascending("video");
    let now = chrono::Utc::now().timestamp_millis();
    engine
        .app
        .db
        .kv_set(
            &key(&id),
            &json!({
                "id": id,
                "status": "running",
                "remote": remote.id,
                "model": model,
                "directory": dir,
                "created": now,
            }),
        )
        .unwrap();

    let e2 = engine.clone();
    let id2 = id.clone();
    tokio::spawn(async move {
        e2.poll_video_job(&id2, Duration::from_millis(10)).await;
    });

    let done = engine.generate_video_wait(&id).await.unwrap();
    assert_eq!(done["status"], "completed");
    let blobs = done["blobs"].as_array().unwrap();
    assert_eq!(blobs.len(), 1);
    assert_eq!(blobs[0]["bytes"], mp4.len() as u64);
    assert_eq!(blobs[0]["mime"], "video/mp4");
    assert_eq!(blobs[0]["type"], "video");
    let blob_id = blobs[0]["id"].as_str().unwrap();
    assert!(crate::blob::is_id(blob_id));
    assert_eq!(
        engine.app.blobs.content(blob_id).unwrap().1,
        engine.app.blobs.directory().join({
            use sha2::{Digest as _, Sha256};
            hex::encode(Sha256::digest(mp4))
        })
    );

    server.await.unwrap();
}

#[tokio::test]
async fn generate_video_cancel_marks_cancelled_even_when_provider_lacks_cancel() {
    let (_tmp, engine, work) = test_engine(json!({})).await;
    let id = "video_00000000000000000000000099";
    let now = chrono::Utc::now().timestamp_millis();
    engine
        .app
        .db
        .kv_set(
            &key(id),
            &json!({
                "id": id,
                "status": "running",
                "remote": "r99",
                "model": { "providerID": "openrouter", "id": "vid" },
                "directory": work.display().to_string(),
                "created": now,
            }),
        )
        .unwrap();
    let res = engine.generate_video_cancel(id).await.unwrap().unwrap();
    assert_eq!(res["status"], "error");
    assert_eq!(res["reason"], "cancelled");
}

#[tokio::test]
async fn generate_video_tool_visibility_tracks_catalog_and_config_flag() {
    let (_tmp_off, engine_off, work_off) = test_engine(json!({
        "model": "mock/chat",
        "disabled_providers": ["opencode"],
        "providers": {
            "mock": {
                "name": "Mock",
                "package": "@opencode/ai/providers/openai-compatible",
                "settings": { "baseURL": "http://127.0.0.1:9/v1", "apiKey": "test" },
                "models": { "chat": { "name": "Chat", "limit": { "context": 100000, "output": 4096 } } }
            }
        }
    }))
    .await;
    let s_off = engine_off
        .app
        .sessions
        .create(crate::session::CreateInput {
            location: Some(oc_schema::types::LocationRef {
                directory: work_off.display().to_string(),
                workspace_id: None,
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    let sel_off = engine_off.select(&s_off.id).await.unwrap();
    assert!(sel_off.snapshot.codemode_tool("generate_video").is_none());

    let (_tmp_on, engine_on, work_on) = test_engine(json!({
        "model": "mock/chat",
        "disabled_providers": ["opencode"],
        "providers": {
            "mock": {
                "name": "Mock",
                "package": "@opencode/ai/providers/openai-compatible",
                "settings": { "baseURL": "http://127.0.0.1:9/v1", "apiKey": "test" },
                "models": { "chat": { "name": "Chat", "limit": { "context": 100000, "output": 4096 } } }
            },
            "openrouter": {
                "name": "OpenRouter",
                "package": "@opencode/ai/providers/openrouter",
                "settings": { "apiKey": "or-secret" },
                "models": {
                    "vid": {
                        "name": "Vid",
                        "type": "video",
                        "package": "@opencode/ai/providers/openrouter/videos"
                    }
                }
            }
        }
    }))
    .await;
    let s_on = engine_on
        .app
        .sessions
        .create(crate::session::CreateInput {
            location: Some(oc_schema::types::LocationRef {
                directory: work_on.display().to_string(),
                workspace_id: None,
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    let sel_on = engine_on.select(&s_on.id).await.unwrap();
    assert!(sel_on.snapshot.codemode_tool("generate_video").is_some());

    let (_tmp_dis, engine_dis, work_dis) = test_engine(json!({
        "model": "mock/chat",
        "experimental": { "video_generate": false },
        "providers": {
            "mock": {
                "name": "Mock",
                "package": "@opencode/ai/providers/openai-compatible",
                "settings": { "baseURL": "http://127.0.0.1:9/v1", "apiKey": "test" },
                "models": { "chat": { "name": "Chat", "limit": { "context": 100000, "output": 4096 } } }
            },
            "openrouter": {
                "name": "OpenRouter",
                "package": "@opencode/ai/providers/openrouter",
                "settings": { "apiKey": "or-secret" },
                "models": {
                    "vid": {
                        "name": "Vid",
                        "type": "video",
                        "package": "@opencode/ai/providers/openrouter/videos"
                    }
                }
            }
        }
    }))
    .await;
    let s_dis = engine_dis
        .app
        .sessions
        .create(crate::session::CreateInput {
            location: Some(oc_schema::types::LocationRef {
                directory: work_dis.display().to_string(),
                workspace_id: None,
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    let sel_dis = engine_dis.select(&s_dis.id).await.unwrap();
    assert!(sel_dis.snapshot.codemode_tool("generate_video").is_none());
}

async fn video_model(engine: &Arc<Engine>, work: &std::path::Path) -> oc_ai::video::VideoModel {
    let dir = work.display().to_string();
    let model = ModelRef {
        provider_id: "openrouter".into(),
        id: "test/video".into(),
        variant: None,
    };
    let MediaModel::Video(vm) = engine
        .media_model(&dir, MediaType::Video, &model)
        .await
        .unwrap()
    else {
        panic!("expected video model");
    };
    vm
}

fn blob_count(engine: &Arc<Engine>) -> usize {
    engine
        .app
        .blobs
        .list(crate::blob::store::ListQuery::default())
        .unwrap()
        .data
        .len()
}

/// A failure part-way through a multi-video save rolls back the blobs already saved:
/// the job is all or nothing, so no partial asset survives in the store.
#[tokio::test]
async fn failed_multi_video_save_rolls_back_saved_blobs() {
    let (_tmp, engine, work) = test_engine(json!({
        "providers": {
            "openrouter": {
                "name": "OpenRouter",
                "package": "@opencode/ai/providers/openrouter",
                "settings": { "apiKey": "or-secret", "baseURL": "http://127.0.0.1:9/v1" },
                "models": {
                    "test/video": {
                        "name": "Test Video",
                        "type": "video",
                        "package": "@opencode/ai/providers/openrouter/videos"
                    }
                }
            }
        }
    }))
    .await;
    let vm = video_model(&engine, &work).await;

    // One good asset, then an empty one: the second save fails after the first committed.
    let mp4 = b"\x00\x00\x00\x14ftypmp42\x00\x00\x00\x00\x01\x02\x03\x04".to_vec();
    let assets = vec![
        MediaAsset::bytes(mp4.clone(), Some("video/mp4")),
        MediaAsset::bytes(Vec::new(), Some("video/mp4")),
    ];
    let err = engine.save_video_assets(&vm, assets).await.unwrap_err();
    assert!(
        err.to_string().contains("empty video"),
        "unexpected error: {err}"
    );
    assert_eq!(
        blob_count(&engine),
        0,
        "the first blob must be rolled back when the second save fails"
    );

    // An undecodable base64 asset fails the same way, after an earlier good asset.
    let assets = vec![
        MediaAsset::bytes(mp4, Some("video/mp4")),
        MediaAsset::base64("!!!not-base64!!!".to_string(), "video/mp4".to_string()),
    ];
    assert!(engine.save_video_assets(&vm, assets).await.is_err());
    assert_eq!(blob_count(&engine), 0);

    // The all-good path still commits exactly the saved blobs.
    let saved = engine
        .save_video_assets(
            &vm,
            vec![MediaAsset::bytes(
                b"\x00\x00\x00\x14ftypmp42\x00\x00\x00\x00\x01\x02\x03\x04".to_vec(),
                Some("video/mp4"),
            )],
        )
        .await
        .unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(blob_count(&engine), 1);
}

/// `video.get` resolves the job's blob IDs to blob metadata, dropping IDs whose bytes are gone;
/// a completed job with no surviving blobs reads as no job at all.
#[tokio::test]
async fn video_get_drops_missing_blobs_and_hides_empty_jobs() {
    let (_tmp, engine, work) = test_engine(json!({
        "providers": {
            "openrouter": {
                "name": "OpenRouter",
                "package": "@opencode/ai/providers/openrouter",
                "settings": { "apiKey": "or-secret", "baseURL": "http://127.0.0.1:9/v1" },
                "models": {
                    "test/video": {
                        "name": "Test Video",
                        "type": "video",
                        "package": "@opencode/ai/providers/openrouter/videos"
                    }
                }
            }
        }
    }))
    .await;
    let vm = video_model(&engine, &work).await;
    let mp4 = b"\x00\x00\x00\x14ftypmp42\x00\x00\x00\x00\x01\x02\x03\x04".to_vec();
    let saved = engine
        .save_video_assets(&vm, vec![MediaAsset::bytes(mp4, Some("video/mp4"))])
        .await
        .unwrap();
    let real_id = saved[0].clone();
    let missing_id = "blob_00000000000000000000000000";
    assert!(crate::blob::is_id(missing_id));

    let now = chrono::Utc::now().timestamp_millis();
    let id = "video_00000000000000000000000077";
    engine
        .app
        .db
        .kv_set(
            &key(id),
            &json!({
                "id": id,
                "status": "completed",
                "blobs": [missing_id, real_id.clone(), 42],
                "finished": now,
                "remote": "r77",
                "model": { "providerID": "openrouter", "id": "test/video" },
                "directory": work.display().to_string(),
                "created": now,
            }),
        )
        .unwrap();

    let got = engine
        .generate_video_get(id)
        .unwrap()
        .expect("job resolves");
    let blobs = got["blobs"].as_array().unwrap();
    assert_eq!(
        blobs.len(),
        1,
        "missing and non-string entries are dropped: {got}"
    );
    assert_eq!(blobs[0]["id"], real_id);
    assert_eq!(blobs[0]["mime"], "video/mp4");
    // Internal fields never leak through `get`.
    assert!(got.get("remote").is_none() && got.get("model").is_none());

    // Once the surviving blob is removed, the completed job reads as gone.
    engine.app.blobs.remove(&real_id).unwrap();
    assert!(engine.generate_video_get(id).unwrap().is_none());
}
