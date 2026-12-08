//! MiniMax H3 (v2) and Hailuo (v1) queued video protocols (`protocols/minimax-video.ts`).
use super::*;
use crate::media::MediaKind;
use crate::route::media::MediaReference;
use serde_json::{Value, json};

const BASE: &str = "https://api.minimax.io";
static H3: once_cell::sync::Lazy<Identity> = once_cell::sync::Lazy::new(|| Identity {
    id: "minimax-video".into(),
    name: "MiniMax Video".into(),
    provider: "minimax".into(),
});
static HAILUO: once_cell::sync::Lazy<Identity> = once_cell::sync::Lazy::new(|| Identity {
    id: "minimax-hailuo-video".into(),
    name: "MiniMax Hailuo Video".into(),
    provider: "minimax".into(),
});

fn ref_url(asset: &MediaAsset, label: &str) -> Result<String, AIError> {
    match media::media_reference(asset, Some("minimax"), label)? {
        MediaReference::Ref(id) => Ok(format!("mm_file://{id}")),
        other => Ok(other.value().into()),
    }
}
fn item(asset: &MediaAsset, role: &str) -> Result<Value, AIError> {
    let key = match asset.kind() {
        MediaKind::Video => "video_url",
        MediaKind::Audio => "audio_url",
        _ => "image_url",
    };
    Ok(json!({"type":key,key:{"url":ref_url(asset,"MiniMax Video")?},"role":role}))
}
fn options_overlay(body: &mut Value, req: &VideoRequest) {
    if let Some(po) = &req.provider_options {
        for (k, v) in po {
            body.as_object_mut().unwrap().insert(k.clone(), v.clone());
        }
    }
}

pub struct H3Video;
impl VideoProtocol for H3Video {
    fn identity(&self) -> &Identity {
        &H3
    }
    fn start_path(&self, _: &VideoRequest) -> String {
        "/v2/video_generation".into()
    }
    fn start_body(&self, r: &VideoRequest) -> Result<Value, AIError> {
        let mut content = vec![json!({"type":"text","text":r.prompt})];
        if let Some(a) = &r.start {
            content.push(item(a, "first_frame")?)
        }
        if let Some(a) = &r.end {
            content.push(item(a, "last_frame")?)
        }
        for a in &r.references {
            content.push(item(
                a,
                match a.kind() {
                    MediaKind::Video => "reference_video",
                    MediaKind::Audio => "reference_audio",
                    _ => "reference_image",
                },
            )?)
        }
        let ratio = match r.aspect.as_deref() {
            None if content.len() == 1 => Some("16:9"),
            None => None,
            Some("auto") if content.len() == 1 => Some("16:9"),
            Some("auto") => Some("adaptive"),
            Some(a) => Some(a),
        };
        let mut body = json!({"model":r.model.id,"content":content});
        let obj = body.as_object_mut().unwrap();
        if let Some(x) = r.duration {
            obj.insert("duration".into(), json!(x));
        }
        if let Some(x) = &r.resolution {
            obj.insert("resolution".into(), json!(x.to_uppercase()));
        }
        if let Some(x) = ratio {
            obj.insert("ratio".into(), json!(x));
        }
        if let Some(po) = &r.provider_options {
            for (k, v) in po {
                obj.insert(k.clone(), v.clone());
            }
        }
        Ok(body)
    }
    fn decode_start(&self, r: &MediaResponse) -> Result<String, AIError> {
        let v = value(r, &H3)?;
        v.get("task_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| H3.invalid(r, "MiniMax response has no task_id"))
    }
    fn status_path(&self, id: &str) -> String {
        format!("/v2/query/video_generation/{}", encode_path(id))
    }
    fn decode_status(&self, r: &MediaResponse) -> Result<VideoStatus, AIError> {
        let v = value(r, &H3)?;
        let task = v.get("task").unwrap_or(&v);
        let mut s = super::status_unknown(task.get("status").and_then(Value::as_str).unwrap_or(""));
        s.error = task
            .pointer("/error/message")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Ok(s)
    }
    fn decode_result(&self, r: &MediaResponse) -> Result<VideoResult, AIError> {
        let v = value(r, &H3)?;
        let t = v.get("task").unwrap_or(&v);
        let state = super::status_unknown(t.get("status").and_then(Value::as_str).unwrap_or(""));
        if state.state == VideoState::Running {
            return Err(AIError::invalid_request(
                "Video generation is still running",
            ));
        }
        if state.state != VideoState::Completed {
            return Err(AIError::provider_internal(
                t.pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("MiniMax generation failed"),
            ));
        }
        let Some(url) = t.pointer("/content/url").and_then(Value::as_str) else {
            return Err(H3.invalid(r, "MiniMax completed without a video URL"));
        };
        let mut out = VideoResult {
            videos: vec![url_asset(
                url.into(),
                t.get("duration").and_then(Value::as_f64),
            )],
            usage: t.get("usage").cloned(),
            ..Default::default()
        };
        out.provider_metadata=Some(json!({"minimax":{"taskId":t.get("id"),"model":t.get("model"),"resolution":t.get("resolution"),"ratio":t.get("ratio"),"usage":t.get("usage")}}).as_object().cloned().unwrap());
        Ok(out)
    }
    fn cancel_path(&self, id: &str) -> Option<String> {
        Some(format!("/v2/video_generation/{}", encode_path(id)))
    }
}

pub struct HailuoVideo;
impl VideoProtocol for HailuoVideo {
    fn identity(&self) -> &Identity {
        &HAILUO
    }
    fn start_path(&self, _: &VideoRequest) -> String {
        "/v1/video_generation".into()
    }
    fn start_body(&self, r: &VideoRequest) -> Result<Value, AIError> {
        if r.references.iter().any(|a| a.kind() != MediaKind::Image) {
            return Err(AIError::unsupported(
                "video.references",
                "MiniMax Hailuo only accepts image subject references",
                Some("minimax"),
                Some(HAILUO.id.as_str()),
            ));
        }
        if r.aspect.as_deref().is_some_and(|a| a != "auto") {
            return Err(AIError::unsupported(
                "video.aspect",
                "MiniMax Hailuo has no aspect input",
                Some("minimax"),
                Some(HAILUO.id.as_str()),
            ));
        }
        let subjects:Vec<Value>=r.references.iter().map(|a|Ok(json!({"type":"character","image":[media::media_reference(a,None,"MiniMax Hailuo Video")?.value()]}))).collect::<Result<_,AIError>>()?;
        let mut b = json!({"model":r.model.id,"prompt":r.prompt});
        let o = b.as_object_mut().unwrap();
        if let Some(a) = &r.start {
            o.insert(
                "first_frame_image".into(),
                json!(media::media_reference(a, None, "MiniMax Hailuo Video")?.value()),
            );
        }
        if let Some(a) = &r.end {
            o.insert(
                "last_frame_image".into(),
                json!(media::media_reference(a, None, "MiniMax Hailuo Video")?.value()),
            );
        }
        if !subjects.is_empty() {
            o.insert("subject_reference".into(), json!(subjects));
        }
        if let Some(d) = r.duration {
            o.insert("duration".into(), json!(d));
        }
        if let Some(x) = &r.resolution {
            o.insert("resolution".into(), json!(x.to_uppercase()));
        }
        if let Some(po) = &r.provider_options {
            for (k, v) in po {
                o.insert(k.clone(), v.clone());
            }
        }
        Ok(b)
    }
    fn decode_start(&self, r: &MediaResponse) -> Result<String, AIError> {
        let v = value(r, &HAILUO)?;
        let code = v
            .pointer("/base_resp/status_code")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if code != 0 {
            return Err(AIError::provider_internal(
                v.pointer("/base_resp/status_msg")
                    .and_then(Value::as_str)
                    .unwrap_or("MiniMax Hailuo error"),
            ));
        }
        v.get("task_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| HAILUO.invalid(r, "MiniMax Hailuo response has no task_id"))
    }
    fn status_path(&self, id: &str) -> String {
        format!("/v1/query/video_generation?task_id={}", encode_path(id))
    }
    fn decode_status(&self, r: &MediaResponse) -> Result<VideoStatus, AIError> {
        let v = value(r, &HAILUO)?;
        let mut s = super::status_unknown(v.get("status").and_then(Value::as_str).unwrap_or(""));
        s.error = v
            .pointer("/base_resp/status_msg")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Ok(s)
    }
    fn decode_result(&self, r: &MediaResponse) -> Result<VideoResult, AIError> {
        let v = value(r, &HAILUO)?;
        let s = super::status_unknown(v.get("status").and_then(Value::as_str).unwrap_or(""));
        if s.state != VideoState::Completed {
            return Err(AIError::invalid_request(
                "MiniMax Hailuo video result is not complete",
            ));
        }
        let id = v.get("file_id").and_then(Value::as_str).unwrap_or("");
        if id.is_empty() {
            return Err(HAILUO.invalid(r, "MiniMax Hailuo completed without file_id"));
        }
        Err(AIError::unsupported(
            "video.result.file",
            "Hailuo results require the follow-up file retrieve request",
            Some("minimax"),
            Some(HAILUO.id.as_str()),
        ))
    }
}
fn encode_path(id: &str) -> String {
    id.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
fn build(
    id: &str,
    d: &Deployment,
    po: Option<crate::json::Object>,
    p: Arc<dyn VideoProtocol>,
) -> VideoModel {
    let mut d = d.clone();
    if d.base_url.is_none() {
        d.base_url = Some(BASE.into())
    }
    VideoModel::from_route(p, id, &d, po)
}
pub fn h3_model(id: &str, d: &Deployment, po: Option<crate::json::Object>) -> VideoModel {
    build(id, d, po, Arc::new(H3Video))
}
pub fn hailuo_model(id: &str, d: &Deployment, po: Option<crate::json::Object>) -> VideoModel {
    build(id, d, po, Arc::new(HailuoVideo))
}
pub fn model(id: &str, d: &Deployment, po: Option<crate::json::Object>) -> VideoModel {
    if id.to_ascii_lowercase().starts_with("minimax-hailuo-")
        || id.to_ascii_lowercase().starts_with("i2v-01")
        || id.to_ascii_lowercase().starts_with("s2v-01")
        || id.to_ascii_lowercase().starts_with("t2v-01")
        || id.to_ascii_lowercase().starts_with("video-01")
    {
        hailuo_model(id, d, po)
    } else {
        h3_model(id, d, po)
    }
}
