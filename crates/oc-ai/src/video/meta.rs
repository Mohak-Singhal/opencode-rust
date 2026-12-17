use super::*;
use serde_json::{Value, json};

pub const DEFAULT_BASE_URL: &str = "https://api.meta.ai/v1";

static ROUTE: once_cell::sync::Lazy<Identity> =
    once_cell::sync::Lazy::new(|| Identity::new("meta-video", "Meta Video", "meta"));

pub struct MetaVideo;

impl VideoProtocol for MetaVideo {
    fn identity(&self) -> &Identity {
        &ROUTE
    }

    fn start_path(&self, _request: &VideoRequest) -> String {
        "/videos/generations".into()
    }

    fn start_body(&self, req: &VideoRequest) -> Result<Value, AIError> {
        let mut body = json!({
            "model": req.model.id,
            "prompt": req.prompt,
        });
        let obj = body.as_object_mut().expect("json! object literal");
        if let Some(a) = &req.start {
            obj.insert(
                "image".into(),
                json!({ "url": media::media_reference(a, None, &ROUTE.name)?.value() }),
            );
        }
        if let Some(a) = &req.end {
            obj.insert(
                "last_frame".into(),
                json!({ "url": media::media_reference(a, None, &ROUTE.name)?.value() }),
            );
        }
        if !req.references.is_empty() {
            let mut images = Vec::new();
            for a in &req.references {
                images
                    .push(json!({ "url": media::media_reference(a, None, &ROUTE.name)?.value() }));
            }
            obj.insert("reference_images".into(), Value::Array(images));
        }
        if let Some(d) = req.duration {
            obj.insert("duration".into(), json!(d));
        }
        if let Some(a) = &req.aspect {
            obj.insert("aspect_ratio".into(), json!(a));
        }
        if let Some(r) = &req.resolution {
            obj.insert("resolution".into(), json!(r));
        }
        if let Some(s) = req.sound {
            obj.insert("generate_audio".into(), json!(s));
        }
        if let Some(options) = req.provider_options.as_ref() {
            for (k, v) in options {
                obj.insert(k.clone(), v.clone());
            }
        }
        Ok(body)
    }

    fn decode_start(&self, r: &MediaResponse) -> Result<String, AIError> {
        let v = value(r, &ROUTE)?;
        v.get("id")
            .or_else(|| v.get("request_id"))
            .or_else(|| v.get("job_id"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| ROUTE.invalid(r, "Meta Video response has no job id"))
    }

    fn status_path(&self, id: &str) -> String {
        format!("/videos/{}", urlencoding(id))
    }

    fn decode_status(&self, r: &MediaResponse) -> Result<VideoStatus, AIError> {
        let v = value(r, &ROUTE)?;
        let raw = v.get("status").and_then(Value::as_str).unwrap_or("");
        let mut s = super::status_unknown(raw);
        s.progress = v.get("progress").and_then(Value::as_f64).map(|p| {
            if p > 1.0 {
                (p / 100.0).clamp(0.0, 1.0)
            } else {
                p.clamp(0.0, 1.0)
            }
        });
        if let Some(err) = v
            .pointer("/error/message")
            .or_else(|| v.get("error"))
            .and_then(Value::as_str)
        {
            s.error = Some(err.to_string());
        }
        super::reject_unknown_status(r, &ROUTE, s)
    }

    fn decode_result(&self, r: &MediaResponse) -> Result<VideoResult, AIError> {
        let v = value(r, &ROUTE)?;
        let raw = v.get("status").and_then(Value::as_str).unwrap_or("");
        let s = super::status_unknown(raw);
        if matches!(s.state, VideoState::Queued | VideoState::Running) {
            return Err(AIError::invalid_request(
                "Video generation is still running",
            ));
        }
        if s.state != VideoState::Completed {
            return Err(AIError::provider_internal(
                v.pointer("/error/message")
                    .or_else(|| v.get("error"))
                    .and_then(Value::as_str)
                    .unwrap_or("Meta video generation failed"),
            ));
        }
        let duration = v
            .pointer("/video/duration")
            .or_else(|| v.get("duration"))
            .and_then(Value::as_f64);
        let mut videos = Vec::new();
        if let Some(url) = v
            .pointer("/video/url")
            .or_else(|| v.get("url"))
            .and_then(Value::as_str)
        {
            videos.push(url_asset(url.to_string(), duration));
        } else if let Some(arr) = v.get("data").and_then(Value::as_array) {
            for item in arr {
                if let Some(url) = item.get("url").and_then(Value::as_str) {
                    videos.push(url_asset(
                        url.to_string(),
                        item.get("duration").and_then(Value::as_f64).or(duration),
                    ));
                }
            }
        }
        if videos.is_empty() {
            return Err(ROUTE.invalid(r, "Meta Video completed without a video URL"));
        }
        let mut meta = crate::json::Object::new();
        meta.insert(
            "meta".into(),
            json!({
                "id": v.get("id").or_else(|| v.get("request_id")),
                "model": v.get("model"),
            }),
        );
        Ok(VideoResult {
            videos,
            usage: v.get("usage").cloned(),
            provider_metadata: Some(meta),
        })
    }

    fn cancel_path(&self, id: &str) -> Option<String> {
        Some(format!("/videos/{}", urlencoding(id)))
    }
}

fn urlencoding(v: &str) -> String {
    v.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

pub fn model(
    id: &str,
    deployment: &Deployment,
    provider_options: Option<crate::json::Object>,
) -> VideoModel {
    let protocol = Arc::new(MetaVideo);
    let mut d = deployment.clone();
    if d.base_url.is_none() {
        d.base_url = Some(DEFAULT_BASE_URL.into());
    }
    VideoModel::from_route(protocol, id, &d, provider_options)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_model() -> VideoModel {
        let dep = Deployment::new(auth::none(), None, None, None);
        model("muse-video-2", &dep, None)
    }

    #[test]
    fn start_body_maps_muse_video_2_fields() {
        let mut req = VideoRequest::new(dummy_model(), "ocean waves at sunset");
        req.duration = Some(6.0);
        req.aspect = Some("16:9".into());
        req.resolution = Some("1080p".into());
        req.sound = Some(true);
        let body = MetaVideo.start_body(&req).unwrap();
        assert_eq!(body["model"], "muse-video-2");
        assert_eq!(body["prompt"], "ocean waves at sunset");
        assert_eq!(body["duration"], 6.0);
        assert_eq!(body["aspect_ratio"], "16:9");
        assert_eq!(body["resolution"], "1080p");
        assert_eq!(body["generate_audio"], true);
    }

    #[test]
    fn status_and_cancel_paths() {
        assert_eq!(MetaVideo.status_path("vid_123"), "/videos/vid_123");
        assert_eq!(
            MetaVideo.cancel_path("vid_123").as_deref(),
            Some("/videos/vid_123")
        );
    }
}
