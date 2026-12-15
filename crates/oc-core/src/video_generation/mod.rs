//! Durable asynchronous video generation jobs (`packages/core/src/video-generation.ts`).

use std::sync::Arc;
use std::time::Duration;

use oc_ai::catalog::resolve::{MediaModel, MediaType};
use oc_ai::media::MediaAsset;
use oc_ai::video::VideoRequest;
use oc_schema::types::ModelRef;
use serde_json::{Value, json};

use crate::generate::{GenerateError, provider_error};
use crate::runner::Engine;

mod poll;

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
}

#[cfg(test)]
mod tests;
