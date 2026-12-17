//! Video job polling, download retries and asset saving (extracted from
//! `video_generation.rs`; behavior-neutral relocation).

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use futures::StreamExt;
use oc_ai::catalog::resolve::{MediaModel, MediaType};
use oc_ai::media::{MediaAsset, MediaSource};
use oc_ai::video::{VideoModel, VideoState};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use super::{DEADLINE, error_value, key, model_ref};
use crate::runner::Engine;

impl Engine {
    pub(super) async fn poll_video_job(self: Arc<Self>, id: &str, interval: Duration) {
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
                    ) =>
                {
                    if let Some(progress) = status.progress {
                        let _ = self.store_video_outcome(
                            id,
                            json!({
                                "progress": progress,
                                "updated": chrono::Utc::now().timestamp_millis()
                            }),
                        );
                    }
                }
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

    pub(super) async fn save_video_assets(
        &self,
        video_model: &VideoModel,
        assets: Vec<MediaAsset>,
    ) -> anyhow::Result<Vec<String>> {
        let directory = self.app.global.data.join("blobs");
        tokio::fs::create_dir_all(&directory).await?;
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
                        let response =
                            fetch_credentialed_media(&url, asset.headers.as_ref()).await?;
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
                        let headers = oc_ai::video::same_origin_headers(video_model, &uri).await?;
                        let response = fetch_credentialed_media(&uri, headers.as_ref()).await?;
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

    pub(super) fn finish_video_error(&self, id: &str, reason: &str, message: &str) {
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

fn should_forward_headers(initial: &url::Url, current: &url::Url) -> bool {
    initial.origin() == current.origin()
}

async fn fetch_credentialed_media(
    raw_url: &str,
    headers: Option<&indexmap::IndexMap<String, String>>,
) -> anyhow::Result<reqwest::Response> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let initial = url::Url::parse(raw_url)?;
    let mut current = initial.clone();
    for _ in 0..10 {
        let mut req = client.get(current.clone());
        if should_forward_headers(&initial, &current)
            && let Some(headers) = headers
        {
            for (k, v) in headers {
                req = req.header(k.as_str(), v.as_str());
            }
        }
        let response = req.send().await?;
        if response.status().is_redirection()
            && let Some(loc) = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
        {
            current = current.join(loc)?;
            continue;
        }
        return Ok(response.error_for_status()?);
    }
    anyhow::bail!("Too many redirects fetching media from {raw_url}")
}

#[cfg(test)]
mod redirect_security_tests {
    use super::*;

    #[test]
    fn cross_origin_redirect_strips_custom_headers() {
        let a = url::Url::parse("https://api.provider.example/v1/videos/123").unwrap();
        let same = url::Url::parse("https://api.provider.example/v1/blobs/456").unwrap();
        let cross_host = url::Url::parse("https://cdn.other.example/video.mp4").unwrap();
        let cross_scheme = url::Url::parse("http://api.provider.example/v1/blobs/456").unwrap();
        assert!(should_forward_headers(&a, &same));
        assert!(!should_forward_headers(&a, &cross_host));
        assert!(!should_forward_headers(&a, &cross_scheme));
    }
}
