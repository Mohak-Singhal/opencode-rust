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
                        crate::blob::store::WriteOptions {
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
mod tests;
