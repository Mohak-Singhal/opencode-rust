//! xAI queued video generation (`protocols/xai-video.ts`).
use super::*;
use crate::route::media::MediaReference;
use serde_json::{Value, json};

const BASE: &str = "https://api.x.ai/v1";
static ROUTE: once_cell::sync::Lazy<Identity> = once_cell::sync::Lazy::new(|| Identity {
    id: "xai-video".into(),
    name: "xAI Video".into(),
    provider: "xai".into(),
});

pub struct XaiVideo;
impl VideoProtocol for XaiVideo {
    fn identity(&self) -> &Identity {
        &ROUTE
    }
    fn start_path(&self, request: &VideoRequest) -> String {
        match request
            .provider_options
            .as_ref()
            .and_then(|o| o.get("mode"))
            .and_then(Value::as_str)
        {
            Some("edit") => "/videos/edits".into(),
            Some("extend") => "/videos/extensions".into(),
            _ => "/videos/generations".into(),
        }
    }
    fn start_body(&self, req: &VideoRequest) -> Result<Value, AIError> {
        fn media(a: &MediaAsset, provider: &str) -> Result<Value, AIError> {
            match media::media_reference(a, Some(provider), "xAI Video")? {
                MediaReference::Ref(id) => Ok(json!({"file_id":id})),
                m => Ok(json!({"url":m.value()})),
            }
        }
        let mut body = json!({"model":req.model.id,"prompt":req.prompt});
        let obj = body.as_object_mut().expect("json! object literal");
        if let Some(a) = &req.start {
            obj.insert("image".into(), media(a, "xai")?);
        }
        if let Some(a) = &req.end {
            obj.insert("last_frame".into(), media(a, "xai")?);
        }
        if !req.references.is_empty() {
            let mut images = vec![];
            let mut audios = vec![];
            for a in &req.references {
                match a.kind() {
                    crate::media::MediaKind::Audio => {
                        let v = media(a, "xai")?;
                        let url = v
                            .get("url")
                            .or_else(|| v.get("file_id"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        audios.push(json!({"url": url}));
                    }
                    _ => images.push(media(a, "xai")?),
                }
            }
            if !images.is_empty() {
                obj.insert("reference_images".into(), json!(images));
            }
            if !audios.is_empty() {
                obj.insert("reference_audios".into(), json!(audios));
            }
        }
        if let Some(d) = req.duration {
            obj.insert("duration".into(), json!(d));
        }
        if let Some(a) = &req.aspect
            && !(a == "auto" && req.start.is_some())
        {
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
                if k != "mode" {
                    obj.insert(k.clone(), v.clone());
                }
            }
        }
        Ok(body)
    }
    fn decode_start(&self, r: &MediaResponse) -> Result<String, AIError> {
        let v = value(r, &ROUTE)?;
        v.get("request_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| ROUTE.invalid(r, "xAI response has no request_id"))
    }
    fn status_path(&self, id: &str) -> String {
        format!("/videos/{}", urlencoding(id))
    }
    fn decode_status(&self, r: &MediaResponse) -> Result<VideoStatus, AIError> {
        let v = value(r, &ROUTE)?;
        let mut s = super::status_unknown(v.get("status").and_then(Value::as_str).unwrap_or(""));
        s.progress = v
            .get("progress")
            .and_then(Value::as_f64)
            .filter(|p| (0.0..=100.0).contains(p))
            .map(|p| p / 100.0);
        super::reject_unknown_status(r, &ROUTE, s)
    }
    fn decode_result(&self, r: &MediaResponse) -> Result<VideoResult, AIError> {
        let v = value(r, &ROUTE)?;
        let state = v.get("status").and_then(Value::as_str).unwrap_or("");
        let s = super::status_unknown(state);
        if s.state == VideoState::Running {
            return Err(AIError::invalid_request(
                "Video generation is still running",
            ));
        }
        if s.state != VideoState::Completed {
            return Err(AIError::provider_internal(
                v.pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("xAI video generation failed"),
            ));
        }
        let Some(url) = v.pointer("/video/url").and_then(Value::as_str) else {
            return Err(ROUTE.invalid(r, "xAI completed without a video URL"));
        };
        let mut result = VideoResult {
            videos: vec![url_asset(
                url.into(),
                v.pointer("/video/duration").and_then(Value::as_f64),
            )],
            ..Default::default()
        };
        result.provider_metadata=Some(json!({"xai":{"requestId":v.get("request_id"),"model":v.get("model"),"respectModeration":v.pointer("/video/respect_moderation")}}).as_object().cloned().unwrap());
        Ok(result)
    }
    fn cancel_path(&self, id: &str) -> Option<String> {
        Some(format!("/videos/{}", urlencoding(id)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xai_video_supports_cancel_path() {
        assert_eq!(
            XaiVideo.cancel_path("req_abc/1").as_deref(),
            Some("/videos/req_abc%2F1")
        );
        assert_eq!(XaiVideo.cancel_method(), "DELETE");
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
    let protocol = Arc::new(XaiVideo);
    let mut d = deployment.clone();
    if d.base_url.is_none() {
        d.base_url = Some(BASE.into());
    }
    VideoModel::from_route(protocol, id, &d, provider_options)
}
