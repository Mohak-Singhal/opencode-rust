//! Durable asynchronous video generation jobs (`packages/core/src/video-generation.ts`).

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use futures::StreamExt;
use oc_ai::catalog::resolve::{MediaModel, MediaType};
use oc_ai::media::{MediaAsset, MediaSource};
use oc_ai::video::{VideoModel, VideoRequest, VideoState};
use oc_schema::types::ModelRef;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::generate::{GenerateError, provider_error};
use crate::runner::Engine;

const PREFIX: &str = "video:";
const INTERVAL: Duration = Duration::from_secs(5);
const DEADLINE: Duration = Duration::from_secs(2 * 60 * 60);
const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
const WAIT_POLL: Duration = Duration::from_millis(250);

fn key(id: &str) -> String {
    format!("{PREFIX}{id}")
}

fn model_ref(value: &Value) -> Result<ModelRef, GenerateError> {
    serde_json::from_value(value.clone()).map_err(|error| GenerateError::InvalidRequest {
        message: error.to_string(),
        field: Some("model".into()),
    })
}

fn asset(value: &Value) -> MediaAsset {
    if let Ok(parsed) = serde_json::from_value::<MediaAsset>(value.clone()) {
        return parsed;
    }
    if let Some(url) = value.get("url").and_then(Value::as_str) {
        return MediaAsset::url(
            url,
            value
                .get("mediaType")
                .or_else(|| value.get("mime"))
                .and_then(Value::as_str)
                .map(str::to_owned),
        );
    }
    MediaAsset::base64(
        value
            .get("data")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        value
            .get("mime")
            .or_else(|| value.get("mediaType"))
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )
}

fn error_value(id: &str, reason: &str, message: impl Into<String>) -> Value {
    json!({ "id": id, "status": "error", "reason": reason, "error": message.into() })
}

fn is_expired(value: &Value, now: i64) -> bool {
    let status = value.get("status").and_then(Value::as_str);
    let finished = if status == Some("running") {
        let created = value.get("created").and_then(Value::as_i64).unwrap_or(0);
        created.saturating_add(DEADLINE.as_millis() as i64)
    } else {
        value.get("finished").and_then(Value::as_i64).unwrap_or(0)
    };
    finished.saturating_add(RETENTION.as_millis() as i64) <= now
}

impl Engine {
    /// Submit a provider job and start its durable poller. `input` matches Generate.VideoRequest.
    pub async fn generate_video_start(
        self: &Arc<Self>,
        directory: &str,
        input: &Value,
    ) -> Result<Value, GenerateError> {
        let model = model_ref(&input["model"])?;
        let MediaModel::Video(video_model) = self
            .media_model(directory, MediaType::Video, &model)
            .await?
        else {
            unreachable!("video media resolution must return a video model")
        };
        let mut request = VideoRequest::new(
            video_model,
            input
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        request.start = input.get("start").filter(|v| !v.is_null()).map(asset);
        request.end = input.get("end").filter(|v| !v.is_null()).map(asset);
        request.references = input
            .get("references")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(asset)
            .collect();
        request.duration = input.get("duration").and_then(Value::as_f64);
        request.aspect = input
            .get("aspect")
            .and_then(|v| {
                v.as_str()
                    .or_else(|| v.get("ImageAspect").and_then(Value::as_str))
            })
            .map(str::to_owned);
        request.resolution = input
            .get("resolution")
            .and_then(|v| {
                v.as_str()
                    .or_else(|| v.get("String").and_then(Value::as_str))
            })
            .or_else(|| {
                input.pointer("/resolution/Enum").and_then(|v| {
                    v.as_str()
                        .or_else(|| v.get("V480p").and_then(Value::as_str))
                })
            })
            .map(str::to_owned);
        request.sound = input.get("sound").and_then(Value::as_bool);
        request.provider_options = input
            .get("providerOptions")
            .and_then(Value::as_object)
            .cloned();

        let http = self.client.http().clone();
        let remote = oc_ai::video::start(&http, request)
            .await
            .map_err(|e| provider_error(&model, &e))?
            .id;
        let id = oc_schema::id::ascending("video");
        let now = chrono::Utc::now().timestamp_millis();
        self.app
            .db
            .kv_set(
                &key(&id),
                &json!({
                    "id": id,
                    "status": "running",
                    "remote": remote,
                    "model": model,
                    "directory": directory,
                    "created": now,
                }),
            )
            .map_err(|e| GenerateError::Unavailable {
                message: e.to_string(),
                service: Some("video".into()),
            })?;
        let engine = self.clone();
        let id_task = id.clone();
        tokio::spawn(async move {
            engine.poll_video_job(&id_task, INTERVAL).await;
        });
        Ok(json!({ "id": id, "status": "running" }))
    }

    /// Read a durable video job record. Completed blobs are exposed through the blob endpoint.
    pub fn generate_video_get(&self, id: &str) -> anyhow::Result<Option<Value>> {
        let Some(mut value) = self.app.db.kv_get(&key(id))? else {
            return Ok(None);
        };
        let Some(status) = value.get("status").and_then(Value::as_str) else {
            self.app.db.kv_remove(&key(id))?;
            return Ok(None);
        };
        let now = chrono::Utc::now().timestamp_millis();
        if is_expired(&value, now) {
            self.app.db.kv_remove(&key(id))?;
            return Ok(None);
        }
        if status == "completed" {
            let blobs = value
                .get("blobs")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            // The IDs resolve to the blobs themselves; one whose bytes were deleted is left out of the job.
            let mut present = Vec::new();
            for blob in blobs {
                let Some(blob_id) = blob.as_str() else {
                    continue;
                };
                if let Ok(info) = self.app.blobs.get(blob_id) {
                    present.push(info.to_json());
                }
            }
            if present.is_empty() {
                return Ok(None);
            }
            value["blobs"] = Value::Array(present);
        }
        if let Some(o) = value.as_object_mut() {
            o.remove("remote");
            o.remove("model");
            o.remove("directory");
            o.remove("created");
            o.remove("finished");
        }
        Ok(Some(value))
    }

    /// `VideoGeneration.wait`: wait until the durable video job reaches `completed` or `error`.
    pub async fn generate_video_wait(&self, id: &str) -> Result<Value, GenerateError> {
        loop {
            let job = self
                .generate_video_get(id)
                .map_err(|e| GenerateError::Unavailable {
                    message: e.to_string(),
                    service: Some("video".into()),
                })?
                .ok_or_else(|| GenerateError::InvalidRequest {
                    message: format!("Video not found: {id}"),
                    field: Some("id".into()),
                })?;
            if job.get("status").and_then(Value::as_str) != Some("running") {
                return Ok(job);
            }
            tokio::time::sleep(WAIT_POLL).await;
        }
    }

    /// `VideoGeneration.cancel`: mark the durable video job cancelled and issue best-effort provider cancel.
    pub async fn generate_video_cancel(
        self: &Arc<Self>,
        id: &str,
    ) -> anyhow::Result<Option<Value>> {
        let Some(job) = self.app.db.kv_get(&key(id))? else {
            return Ok(None);
        };
        if job.get("status").and_then(Value::as_str) != Some("running") {
            return self.generate_video_get(id);
        }
        self.finish_video_error(id, "cancelled", "The video generation was cancelled");
        if let (Some(remote), Some(directory), Ok(model)) = (
            job.get("remote").and_then(Value::as_str),
            job.get("directory").and_then(Value::as_str),
            model_ref(&job["model"]),
        ) && let Ok(MediaModel::Video(video_model)) =
            self.media_model(directory, MediaType::Video, &model).await
        {
            let _ = oc_ai::video::cancel(self.client.http(), &video_model, remote).await;
        }
        self.generate_video_get(id)
    }

    /// Scan `video:*` KV entries on startup/sweep: drop expired jobs and resume polling running ones.
    pub fn recover_video_jobs(self: &Arc<Self>) -> anyhow::Result<usize> {
        let mut after: Option<String> = None;
        let mut resumed = 0usize;
        let now = chrono::Utc::now().timestamp_millis();
        loop {
            let (entries, next) = self.app.db.kv_scan(PREFIX, after.as_deref(), Some(500))?;
            for (k, value) in entries {
                let Some(id) = k.strip_prefix(PREFIX).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if !value.is_object() || is_expired(&value, now) {
                    let _ = self.app.db.kv_remove(&k);
                    continue;
                }
                if value.get("status").and_then(Value::as_str) == Some("running") {
                    let engine = self.clone();
                    let id = id.to_string();
                    tokio::spawn(async move {
                        engine.poll_video_job(&id, INTERVAL).await;
                    });
                    resumed += 1;
                }
            }
            match next {
                Some(cursor) => after = Some(cursor),
                None => break,
            }
        }
        Ok(resumed)
    }

    /// Prune expired `video:*` records (`finished + 24h <= now`).
    pub fn cleanup_video_jobs(&self) -> anyhow::Result<usize> {
        let mut after: Option<String> = None;
        let mut removed = 0usize;
        let now = chrono::Utc::now().timestamp_millis();
        loop {
            let (entries, next) = self.app.db.kv_scan(PREFIX, after.as_deref(), Some(500))?;
            for (k, value) in entries {
                if !value.is_object() || is_expired(&value, now) {
                    let _ = self.app.db.kv_remove(&k);
                    removed += 1;
                }
            }
            match next {
                Some(cursor) => after = Some(cursor),
                None => break,
            }
        }
        Ok(removed)
    }

    async fn poll_video_job(self: Arc<Self>, id: &str, interval: Duration) {
        let Some(job) = self.app.db.kv_get(&key(id)).ok().flatten() else {
            return;
        };
        let Some(remote) = job.get("remote").and_then(Value::as_str).map(str::to_owned) else {
            return;
        };
        let Some(directory) = job
            .get("directory")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return;
        };
        let model = match model_ref(&job["model"]) {
            Ok(model) => model,
            Err(_) => return,
        };
        let created = job
            .get("created")
            .and_then(Value::as_i64)
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
        loop {
            let Some(current) = self.app.db.kv_get(&key(id)).ok().flatten() else {
                return;
            };
            if current.get("status").and_then(Value::as_str) != Some("running") {
                return;
            }
            if chrono::Utc::now()
                .timestamp_millis()
                .saturating_sub(created)
                >= DEADLINE.as_millis() as i64
            {
                self.finish_video_error(
                    id,
                    "unknown",
                    "The provider had no result two hours after submission",
                );
                return;
            }
            let resolved = self.media_model(&directory, MediaType::Video, &model).await;
            let MediaModel::Video(video_model) = (match resolved {
                Ok(m) => m,
                Err(_) => {
                    tokio::time::sleep(interval).await;
                    continue;
                }
            }) else {
                return;
            };
            let http = self.client.http().clone();
            match oc_ai::video::status(&http, &video_model, &remote).await {
                Err(error) => tracing::warn!(video_id = id, %error, "video status request failed"),
                Ok(status)
                    if matches!(
                        status.state,
                        VideoState::Queued | VideoState::Running | VideoState::Unknown(_)
                    ) => {}
                Ok(status) if status.state == VideoState::Completed => {
                    // Fetch result & write blobs with up to 2 exponential retries (1s, 2s),
                    // rolling back any partial blobs on failure.
                    let outcome = self
                        .download_with_retries(&http, &video_model, &remote, id)
                        .await;
                    match outcome {
                        Ok(blobs) if !blobs.is_empty() => {
                            let now = chrono::Utc::now().timestamp_millis();
                            if let Err(e) = self.store_video_outcome(
                                id,
                                json!({ "id": id, "status": "completed", "blobs": blobs, "finished": now }),
                            ) {
                                tracing::error!(video_id = id, %e, "failed storing video outcome");
                            }
                        }
                        Ok(_) => self.finish_video_error(
                            id,
                            "failed",
                            "The provider returned no video files",
                        ),
                        Err(error) => self.finish_video_error(id, "failed", &error.to_string()),
                    }
                    return;
                }
                Ok(status) => {
                    let reason = match status.state {
                        VideoState::Cancelled => "cancelled",
                        VideoState::Expired => "expired",
                        VideoState::Unknown(_) => "unknown",
                        _ => "failed",
                    };
                    self.finish_video_error(
                        id,
                        reason,
                        &status.error.unwrap_or_else(|| {
                            format!("The provider reported the job as {reason}")
                        }),
                    );
                    return;
                }
            }
            tokio::time::sleep(interval).await;
        }
    }

    async fn download_with_retries(
        &self,
        http: &reqwest::Client,
        video_model: &VideoModel,
        remote: &str,
        id: &str,
    ) -> anyhow::Result<Vec<String>> {
        let mut last_err = None;
        for attempt in 0..=2u32 {
            if attempt > 0 {
                let delay = Duration::from_secs(1 << (attempt - 1));
                tokio::time::sleep(delay).await;
            }
            match oc_ai::video::result(http, video_model, remote).await {
                Ok(result) => match self.save_video_assets(video_model, result.videos).await {
                    Ok(blobs) => return Ok(blobs),
                    Err(e) => {
                        tracing::warn!(video_id = id, attempt, error = %e, "video blob save failed");
                        last_err = Some(e);
                    }
                },
                Err(e) => {
                    tracing::warn!(video_id = id, attempt, error = %e, "video result fetch failed");
                    last_err = Some(anyhow::anyhow!("{e}"));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("video download failed")))
    }

    async fn save_video_assets(
        &self,
        video_model: &VideoModel,
        assets: Vec<MediaAsset>,
    ) -> anyhow::Result<Vec<String>> {
        let directory = self.app.global.data.join("blobs");
        tokio::fs::create_dir_all(&directory).await?;
        let client = self.client.http().clone();
        let mut saved: Vec<String> = Vec::new();

        // Videos are blobs: the ID names one immutable sequence of bytes, which is what the job lists.
        let commit = |temp: std::path::PathBuf, mime: String| {
            let store = self.app.blobs.clone();
            async move {
                let info = tokio::task::spawn_blocking(move || {
                    let info = store.write_file(
                        &temp,
                        crate::blob_store::WriteOptions {
                            mime: Some(mime),
                            ..Default::default()
                        },
                    )?;
                    let _ = std::fs::remove_file(&temp);
                    anyhow::Ok(info)
                })
                .await??;
                if info.bytes() == 0 {
                    anyhow::bail!("The provider returned an empty video");
                }
                anyhow::Ok(info.id().to_string())
            }
        };

        let run = async {
            for asset in assets {
                let temp = directory.join(format!("{}.part", oc_schema::id::ascending("video")));
                let (bytes, mime) = match asset.source {
                    MediaSource::Bytes { data, media_type } => (Some(data), media_type),
                    MediaSource::Base64 { data, media_type } => (
                        Some(base64::engine::general_purpose::STANDARD.decode(data.trim())?),
                        media_type,
                    ),
                    MediaSource::Url {
                        url, media_type, ..
                    } => {
                        let mut req = client.get(&url);
                        if let Some(headers) = &asset.headers {
                            for (k, v) in headers {
                                req = req.header(k.as_str(), v.as_str());
                            }
                        }
                        let response = req.send().await?.error_for_status()?;
                        let mime = media_type
                            .or_else(|| {
                                response
                                    .headers()
                                    .get(reqwest::header::CONTENT_TYPE)
                                    .and_then(|v| v.to_str().ok())
                                    .map(|v| v.split(';').next().unwrap_or(v).to_string())
                            })
                            .unwrap_or_else(|| "video/mp4".into());
                        let mut file = tokio::fs::File::create(&temp).await?;
                        let mut stream = response.bytes_stream();
                        while let Some(chunk) = stream.next().await {
                            file.write_all(&chunk?).await?;
                        }
                        file.flush().await?;
                        drop(file);
                        saved.push(commit(temp.clone(), mime).await?);
                        continue;
                    }
                    MediaSource::Ref {
                        provider,
                        id: uri,
                        media_type,
                    } if provider == "google"
                        && (uri.starts_with("http://") || uri.starts_with("https://")) =>
                    {
                        let mut req = client.get(&uri);
                        if let Some(headers) =
                            oc_ai::video::same_origin_headers(video_model, &uri).await?
                        {
                            for (k, v) in headers {
                                req = req.header(k.as_str(), v.as_str());
                            }
                        }
                        let response = req.send().await?.error_for_status()?;
                        let mime = media_type
                            .or_else(|| {
                                response
                                    .headers()
                                    .get(reqwest::header::CONTENT_TYPE)
                                    .and_then(|v| v.to_str().ok())
                                    .map(|v| v.split(';').next().unwrap_or(v).to_string())
                            })
                            .unwrap_or_else(|| "video/mp4".into());
                        let mut file = tokio::fs::File::create(&temp).await?;
                        let mut stream = response.bytes_stream();
                        while let Some(chunk) = stream.next().await {
                            file.write_all(&chunk?).await?;
                        }
                        file.flush().await?;
                        drop(file);
                        saved.push(commit(temp.clone(), mime).await?);
                        continue;
                    }
                    MediaSource::Ref { .. } => {
                        anyhow::bail!("Provider returned an unresolved media reference")
                    }
                };
                let bytes = bytes.unwrap_or_default();
                if bytes.is_empty() {
                    anyhow::bail!("The provider returned an empty video");
                }
                tokio::fs::write(&temp, &bytes).await?;
                saved.push(commit(temp, mime).await?);
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;

        if let Err(err) = run {
            // All or nothing: never leave partial blobs from a failed multi-video job.
            for id in &saved {
                let _ = self.app.blobs.remove(id);
            }
            return Err(err);
        }
        Ok(saved)
    }

    fn finish_video_error(&self, id: &str, reason: &str, message: &str) {
        let now = chrono::Utc::now().timestamp_millis();
        let value = error_value(id, reason, message)
            .as_object()
            .map(|v| {
                let mut v = v.clone();
                v.insert("finished".into(), json!(now));
                Value::Object(v)
            })
            .unwrap_or(Value::Null);
        if let Err(error) = self.store_video_outcome(id, value) {
            tracing::error!(video_id = id, %error, "failed storing video error outcome");
        }
    }

    fn store_video_outcome(&self, id: &str, outcome: Value) -> anyhow::Result<()> {
        let Some(mut current) = self.app.db.kv_get(&key(id))? else {
            return Ok(());
        };
        if current.get("status").and_then(Value::as_str) != Some("running") {
            return Ok(());
        }
        let Some(outcome) = outcome.as_object() else {
            return Ok(());
        };
        let obj = current
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("invalid video job record"))?;
        for (k, v) in outcome {
            obj.insert(k.clone(), v.clone());
        }
        self.app.db.kv_set(&key(id), &current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn test_engine(
        config_json: Value,
    ) -> (tempfile::TempDir, Arc<Engine>, std::path::PathBuf) {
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
                                .write_all(
                                    b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n",
                                )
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
            .list(crate::blob_store::ListQuery::default())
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
}
