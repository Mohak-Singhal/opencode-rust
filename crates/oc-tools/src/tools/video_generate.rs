//! `generate_video` (`core/src/tool/plugin/video-generate.ts`): generate a video as a background
//! job backed by `VideoGeneration` and `BlobStore`. Registered by default while at least one video
//! model is available and `experimental.video_generate` isn't `false`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::file_access::{self, Kind};
use crate::host::{JobRecovery, JobStart, JobStatus, ModelSummary, SyntheticMessage, ToolHost};
use crate::tool::{
    DefinitionContext, ErrorCause, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions,
    ToolResult, decode, meta,
};

pub const NAME: &str = "generate_video";
pub const MAX_INPUT_BYTES: usize = 100 * 1024 * 1024;
const CHUNK: usize = 4 * 1024 * 1024;
const GENERATE_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60 + 5 * 60);

pub const DESCRIPTION: &str = "Generates a video from a prompt, optionally starting or ending on given images and guided by reference images, videos or audio.\nOnly call this when the user asks for a video: videos are slow and expensive.\nIt runs in the background, and you are notified with every saved file when it finishes. Never poll, sleep, or check for the file while you wait.";

const SCHEMA: &str = include_str!("../../schemas/generate_video.json");
const LEAF: &str = "Unable to generate video";

static ASPECT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d+(?:\.\d+)?:\d+(?:\.\d+)?$").unwrap());
static URL_EXT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.([a-z0-9]+)(?:[?#]|$)").unwrap());

fn url_type(url: &str) -> Option<&'static str> {
    let ext = URL_EXT_RE
        .captures(url)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_ascii_lowercase())?;
    Some(match ext.as_str() {
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        _ => return None,
    })
}

/// The completion notice for a background video job (`<background-result kind="video" ...>`).
pub fn notice(id: &str, state: &str, body: &str) -> String {
    crate::background_result::render(
        &format!("kind=\"video\" id=\"{id}\" state=\"{state}\""),
        body,
    )
}

/// Where the job's `index`th video is saved: `file` for `0`, then `stem-1.ext`, `stem-2.ext`, ...
pub fn video_path(file: &Path, index: usize) -> PathBuf {
    if index == 0 {
        return file.to_path_buf();
    }
    let s = file.to_string_lossy();
    let ext_len = file
        .extension()
        .map(|e| e.len() + 1)
        .filter(|len| file.file_name().is_some_and(|n| n.len() > *len))
        .unwrap_or(0);
    if ext_len == 0 {
        return PathBuf::from(format!("{s}-{index}"));
    }
    let split = s.len() - ext_len;
    PathBuf::from(format!("{}-{index}{}", &s[..split], &s[split..]))
}

#[derive(Deserialize)]
struct Input {
    prompt: String,
    start: Option<String>,
    end: Option<String>,
    references: Option<Vec<String>>,
    duration: Option<i64>,
    aspect: Option<String>,
    resolution: Option<String>,
    sound: Option<bool>,
    model: Option<String>,
    path: Option<String>,
}

fn parse_ref(input: &str) -> Option<(String, String)> {
    let slash = input.find('/').filter(|i| *i > 0)?;
    let provider = &input[..slash];
    let rest = &input[slash + 1..];
    let id = rest.split('#').next().unwrap_or("");
    if id.is_empty() || provider.contains('#') {
        return None;
    }
    Some((provider.to_string(), id.to_string()))
}

fn media_kind(mime: &str) -> &'static str {
    let lower = mime.to_ascii_lowercase();
    if lower.starts_with("image/") {
        "image"
    } else if lower.starts_with("video/") {
        "video"
    } else if lower.starts_with("audio/") {
        "audio"
    } else {
        "other"
    }
}

fn join_or(kinds: &[&str]) -> String {
    match kinds {
        [] => String::new(),
        [only] => (*only).to_string(),
        [head @ .., last] => format!("{} or {last}", head.join(", ")),
    }
}

#[derive(Default)]
pub struct VideoGenerateTool;

impl VideoGenerateTool {
    pub fn new() -> Self {
        Self
    }

    async fn resolve_model(
        &self,
        ctx: &ToolContext,
        input: Option<&str>,
    ) -> Result<ModelSummary, ToolError> {
        let available = ctx
            .host
            .models_list(&["video".to_string()])
            .await
            .map_err(|m| ToolError::caused_by(LEAF, m))?;
        let Some(input) = input else {
            let configured = ctx.config.video_model.as_ref().and_then(|c| {
                available
                    .iter()
                    .find(|m| m.provider_id == c.provider_id && m.id == c.model)
            });
            if let Some(model) = configured {
                return Ok(model.clone());
            }
            let session = ctx
                .host
                .session_get(&ctx.session_id)
                .await
                .map_err(|m| ToolError::caused_by(LEAF, m))?;
            let provider_id = session.model.map(|m| m.provider_id);
            let picked = available
                .iter()
                .find(|m| provider_id.as_deref() == Some(m.provider_id.as_str()))
                .or_else(|| available.first());
            return picked
                .cloned()
                .ok_or_else(|| ToolError::new("No video model is available."));
        };
        let Some((provider_id, id)) = parse_ref(input) else {
            return Err(ToolError::new(format!(
                "Invalid model \"{input}\". Use \"providerID/modelID\"."
            )));
        };
        available
            .into_iter()
            .find(|m| m.provider_id == provider_id && m.id == id)
            .ok_or_else(|| {
                ToolError::new(format!(
                    "Model \"{provider_id}/{id}\" is not an available video model. Use the models tool with type: \"video\" to see what is available."
                ))
            })
    }

    async fn read_media(
        &self,
        ctx: &ToolContext,
        value: &str,
        kinds: &[&str],
    ) -> Result<Value, ToolError> {
        let lower = value.to_ascii_lowercase();
        let asset = if lower.starts_with("http://") || lower.starts_with("https://") {
            let mut metadata = oc_schema::Metadata::new();
            metadata.insert("url".into(), json!(value));
            ctx.host
                .ask_permission(ctx.permission(
                    "webfetch",
                    vec![value.to_string()],
                    Some(super::webfetch::permission_site(value)),
                    Some(metadata),
                ))
                .await
                .map_err(|e| e.into_tool_error(LEAF))?;
            let mime = url_type(value);
            let mut src = serde_json::Map::new();
            src.insert("type".into(), json!("url"));
            src.insert("url".into(), json!(value));
            if let Some(m) = mime {
                src.insert("mediaType".into(), json!(m));
            }
            json!({ "source": Value::Object(src) })
        } else {
            let target = file_access::authorize_read(ctx, value, None)
                .await
                .map_err(|e| e.into_tool_error(LEAF))?;
            let Ok(info) = tokio::fs::metadata(&target.absolute).await else {
                return Err(ToolError::new(format!("File not found: {value}")));
            };
            if info.len() as usize > MAX_INPUT_BYTES {
                return Err(ToolError::new(format!("{value} is larger than 100 MiB.")));
            }
            let bytes = tokio::fs::read(&target.absolute)
                .await
                .map_err(|e| ToolError::caused_by(LEAF, e.to_string()))?;
            let Some(mime) = crate::mime::detect_media(&bytes) else {
                return Err(ToolError::new(format!(
                    "{value} is not a supported image, video or audio file."
                )));
            };
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            json!({
                "source": {
                    "type": "bytes",
                    "data": encoded,
                    "mediaType": mime,
                }
            })
        };
        if let Some(mime) = asset.pointer("/source/mediaType").and_then(Value::as_str) {
            let kind = media_kind(mime);
            if kind != "other" && !kinds.contains(&kind) {
                return Err(ToolError::new(format!(
                    "{value} must be {}.",
                    join_or(kinds)
                )));
            }
        }
        Ok(asset)
    }

    /// Reads the frame and reference media inputs and assembles the start request.
    async fn build_request(
        &self,
        ctx: &ToolContext,
        input: &Input,
        model: &ModelSummary,
    ) -> Result<serde_json::Map<String, Value>, ToolError> {
        let start = match input.start.as_deref() {
            Some(s) => Some(self.read_frame(ctx, s).await?),
            None => None,
        };
        let end = match input.end.as_deref() {
            Some(e) => Some(self.read_frame(ctx, e).await?),
            None => None,
        };
        let references = match input.references.as_ref() {
            Some(refs) => {
                let mut out = Vec::with_capacity(refs.len());
                for item in refs {
                    out.push(
                        self.read_media(ctx, item, &["image", "video", "audio"])
                            .await?,
                    );
                }
                Some(out)
            }
            None => None,
        };

        let mut request = serde_json::Map::new();
        request.insert(
            "model".into(),
            json!({ "providerID": model.provider_id, "id": model.id }),
        );
        request.insert("prompt".into(), json!(input.prompt));
        if let Some(v) = start {
            request.insert("start".into(), v);
        }
        if let Some(v) = end {
            request.insert("end".into(), v);
        }
        if let Some(v) = references {
            request.insert("references".into(), Value::Array(v));
        }
        if let Some(v) = input.duration {
            request.insert("duration".into(), json!(v));
        }
        if let Some(v) = &input.aspect {
            request.insert("aspect".into(), json!(v));
        }
        if let Some(v) = &input.resolution {
            request.insert("resolution".into(), json!(v));
        }
        if let Some(v) = input.sound {
            request.insert("sound".into(), json!(v));
        }
        Ok(request)
    }

    async fn read_frame(&self, ctx: &ToolContext, value: &str) -> Result<Value, ToolError> {
        self.read_media(ctx, value, &["image"]).await
    }
}

pub async fn copy_blobs(blobs_dir: &Path, result: &Value, dest: &Path) -> Result<String, String> {
    if result.get("status").and_then(Value::as_str) == Some("error") {
        let msg = result
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Video generation failed");
        return Err(msg.to_string());
    }
    let blobs = result
        .get("blobs")
        .and_then(Value::as_array)
        .ok_or_else(|| "Video generation completed without output blobs".to_string())?;
    let mut files = Vec::with_capacity(blobs.len());
    for (index, blob) in blobs.iter().enumerate() {
        let blob_id = blob
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| "Missing blob ID in video job result".to_string())?;
        let src_path = blobs_dir.join(blob_id);
        let target_path = video_path(dest, index);
        if let Some(parent) = target_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| e.to_string())?;
        }
        let mut src = tokio::fs::File::open(&src_path)
            .await
            .map_err(|e| format!("Unable to open video blob {blob_id}: {e}"))?;
        let mut dst = tokio::fs::File::create(&target_path)
            .await
            .map_err(|e| format!("Unable to write {}: {e}", target_path.display()))?;
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = src
                .read(&mut buf)
                .await
                .map_err(|e| format!("Failed reading video blob {blob_id}: {e}"))?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])
                .await
                .map_err(|e| format!("Failed writing {}: {e}", target_path.display()))?;
        }
        dst.flush().await.map_err(|e| e.to_string())?;
        files.push(target_path.to_string_lossy().into_owned());
    }
    Ok(if files.len() == 1 {
        format!("Video request finished. Saved video: {}.", files[0])
    } else {
        format!(
            "Video request finished. Saved {} videos: {}.",
            files.len(),
            files.join(", ")
        )
    })
}

async fn run(
    host: Arc<dyn ToolHost>,
    blobs_dir: PathBuf,
    video_id: String,
    dest: PathBuf,
) -> Result<String, String> {
    let result = tokio::time::timeout(GENERATE_TIMEOUT, host.generate_video_wait(&video_id))
        .await
        .map_err(|_| "Video generation timed out.".to_string())??;
    copy_blobs(&blobs_dir, &result, &dest).await
}

fn notify_when_done(host: Arc<dyn ToolHost>, session_id: String, id: String, file: String) {
    tokio::spawn(async move {
        let Ok(Some(info)) = host.job_wait(&id).await else {
            return;
        };
        if info.status == JobStatus::Running {
            return;
        }
        if info.status == JobStatus::Cancelled {
            let _ = host.generate_video_cancel(&id).await;
        }
        let body = match info.status {
            JobStatus::Completed => info.output.clone().unwrap_or_default(),
            JobStatus::Error => info
                .error
                .clone()
                .unwrap_or_else(|| format!("Video request failed for {file}.")),
            _ => format!("Video request for {file} was cancelled."),
        };
        let state = info.status.as_str();
        let _ = host
            .session_synthetic(SyntheticMessage {
                id: info.notification_id.clone(),
                session_id,
                description: "Video generation".into(),
                text: notice(&id, state, &body),
                metadata: meta(vec![
                    ("source", json!(NAME)),
                    ("jobID", json!(id)),
                    ("state", json!(state)),
                    ("path", json!(file)),
                ]),
                unlocated: false,
            })
            .await;
        if let Some(n) = &info.notification_id {
            let _ = host.job_complete_background(n).await;
        }
    });
}

/// Asks for the tool permission, then external-directory and edit permission for the output path.
async fn ask_generate_permissions(
    ctx: &ToolContext,
    raw: &Value,
    reference: &str,
    target: Option<&file_access::Target>,
) -> Result<(), ToolError> {
    let mut perm_meta = raw.as_object().cloned().unwrap_or_default();
    perm_meta.insert("model".into(), json!(reference));
    ctx.host
        .ask_permission(ctx.permission(
            NAME,
            vec![reference.to_string()],
            Some(vec!["*".into()]),
            Some(perm_meta),
        ))
        .await
        .map_err(|e| e.into_tool_error(LEAF))?;
    if let Some(target) = target {
        file_access::authorize_external(ctx, &[target], None)
            .await
            .map_err(|e| e.into_tool_error(LEAF))?;
        ctx.host
            .ask_permission(ctx.permission(
                "edit",
                vec![target.resource.clone()],
                Some(vec!["*".into()]),
                None,
            ))
            .await
            .map_err(|e| e.into_tool_error(LEAF))?;
    }
    Ok(())
}

/// Registers the video job, moves it to the background, and arranges the completion notice.
async fn start_background_job(
    ctx: &ToolContext,
    id: &str,
    dest: PathBuf,
    dest_text: &str,
    prompt: String,
) -> Result<(), ToolError> {
    let host = ctx.host.clone();
    let blobs_dir = ctx.global.data.join("blobs");
    let failed = dest_text.to_string();
    let job_run = run(host.clone(), blobs_dir, id.to_string(), dest);
    let job_run = async move {
        job_run
            .await
            .map_err(|msg| format!("Video request failed for {failed}: {msg}"))
    };

    let job = host
        .job_start(JobStart {
            id: id.to_string(),
            kind: NAME.into(),
            title: Some(prompt),
            metadata: meta(vec![
                ("sessionID", json!(ctx.session_id)),
                ("path", json!(dest_text)),
            ]),
            recovery: Some(JobRecovery::Video {
                session_id: ctx.session_id.clone(),
                path: dest_text.to_string(),
                video_id: id.to_string(),
            }),
            run: Box::pin(job_run),
        })
        .await
        .map_err(|m| ToolError::with_cause(LEAF, ErrorCause::Error(m)))?;
    let _ = host.job_background(&job.id).await;
    notify_when_done(
        host,
        ctx.session_id.clone(),
        id.to_string(),
        dest_text.to_string(),
    );
    Ok(())
}

#[async_trait]
impl Tool for VideoGenerateTool {
    fn name(&self) -> &str {
        NAME
    }

    fn options(&self) -> ToolOptions {
        ToolOptions {
            codemode: true,
            ..ToolOptions::default()
        }
    }

    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        super::definition(NAME, DESCRIPTION, SCHEMA)
    }

    async fn execute(&self, raw: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let input: Input = decode(raw.clone())?;
        let model = self.resolve_model(&ctx, input.model.as_deref()).await?;
        let reference = format!("{}/{}", model.provider_id, model.id);
        if let Some(aspect) = &input.aspect
            && aspect != "auto"
            && !ASPECT_RE.is_match(aspect)
        {
            return Err(ToolError::new(format!(
                "Invalid aspect \"{aspect}\". Use \"width:height\", such as \"16:9\", or \"auto\"."
            )));
        }
        let target = input
            .path
            .as_deref()
            .map(|p| file_access::resolve(&ctx, p, Some(Kind::File)));

        ask_generate_permissions(&ctx, &raw, &reference, target.as_ref()).await?;

        let request = self.build_request(&ctx, &input, &model).await?;

        // Submit in the foreground so rejected requests fail the tool call immediately.
        let started = ctx
            .host
            .generate_video_start(Value::Object(request))
            .await
            .map_err(|m| ToolError::caused_by(LEAF, m))?;
        let id = started
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| ToolError::new(format!("{LEAF}: missing video job ID")))?;
        let dest = target
            .as_ref()
            .map(|t| t.absolute.clone())
            .unwrap_or_else(|| {
                ctx.global
                    .tmp
                    .join("videos")
                    .join(&ctx.session_id)
                    .join(format!("{id}.mp4"))
            });
        let dest_text = dest.display().to_string();

        start_background_job(&ctx, &id, dest, &dest_text, input.prompt).await?;

        let content = [
            format!(
                "Video job {id} started in the background{}. It will be saved to {dest_text}; if the model returns more than one video, the others are saved next to it with -1, -2, … added to the name.",
                if input.model.is_some() {
                    String::new()
                } else {
                    format!(" with {reference}")
                }
            ),
            "You will be notified automatically when it finishes or fails. Videos usually take a few minutes.".to_string(),
            "DO NOT sleep, poll, check whether the file exists, or request the same video again while it runs.".to_string(),
            "Work on other tasks, or briefly tell the user what you started and end your response.".to_string(),
        ]
        .join("\n");

        Ok(ToolResult::text(content.clone())
            .with_output(json!(content))
            .with_metadata(meta(vec![
                ("path", json!(dest_text)),
                ("model", json!(reference)),
                ("jobID", json!(id)),
            ])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{
        JobInfo, ModelSummary, PermissionError, PermissionRequest, SessionSummary, SyntheticMessage,
    };
    use crate::tool::ToolConfig;
    use oc_schema::types::ModelRef;
    use parking_lot::Mutex;
    use tokio::sync::Notify;

    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    const MP4: &[u8] = b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00";

    #[test]
    fn duration_schema_uses_exclusive_minimum() {
        let schema: Value = serde_json::from_str(SCHEMA).unwrap();
        assert_eq!(
            schema["inputSchema"]["properties"]["duration"],
            json!({"type":"integer","exclusiveMinimum":0,"description":"Length in seconds."})
        );
    }

    #[derive(Default)]
    struct FakeHost {
        models: Mutex<Vec<ModelSummary>>,
        starts: Mutex<Vec<Value>>,
        permissions: Mutex<Vec<(String, Vec<String>)>>,
        notices: Mutex<Vec<SyntheticMessage>>,
        job: Mutex<Option<JobInfo>>,
        done: Notify,
        blobs_dir: PathBuf,
        videos: Mutex<usize>,
    }

    #[async_trait]
    impl ToolHost for FakeHost {
        async fn session_get(&self, id: &str) -> Result<SessionSummary, String> {
            Ok(SessionSummary {
                id: id.into(),
                parent_id: None,
                agent: None,
                model: Some(ModelRef {
                    provider_id: "test".into(),
                    id: "chat".into(),
                    variant: None,
                }),
                directory: String::new(),
            })
        }

        async fn models_list(&self, _types: &[String]) -> Result<Vec<ModelSummary>, String> {
            Ok(self.models.lock().clone())
        }

        async fn ask_permission(&self, req: PermissionRequest) -> Result<(), PermissionError> {
            self.permissions.lock().push((req.action, req.resources));
            Ok(())
        }

        async fn generate_video_start(&self, request: Value) -> Result<Value, String> {
            self.starts.lock().push(request);
            let vid = "video_0123456789abABCDEFGHIJKLMN".to_string();
            let count = (*self.videos.lock()).max(1);
            std::fs::create_dir_all(&self.blobs_dir).unwrap();
            for i in 0..count {
                let mut payload = MP4.to_vec();
                payload.push(i as u8);
                std::fs::write(self.blobs_dir.join(format!("blob_{i}")), payload).unwrap();
            }
            Ok(json!({ "id": vid, "status": "running" }))
        }

        async fn generate_video_wait(&self, _id: &str) -> Result<Value, String> {
            let count = (*self.videos.lock()).max(1);
            let blobs: Vec<Value> = (0..count)
                .map(|i| json!({ "id": format!("blob_{i}"), "mime": "video/mp4", "bytes": MP4.len() + 1 }))
                .collect();
            Ok(json!({ "status": "completed", "blobs": blobs }))
        }

        async fn job_start(&self, start: JobStart) -> Result<JobInfo, String> {
            let mut info = JobInfo {
                id: start.id.clone(),
                kind: start.kind,
                title: start.title,
                status: JobStatus::Running,
                started_at: 1,
                completed_at: None,
                output: None,
                error: None,
                notification_id: Some("msg_notice_1".into()),
            };
            *self.job.lock() = Some(info.clone());
            let host_res = start.run.await;
            match host_res {
                Ok(out) => {
                    info.status = JobStatus::Completed;
                    info.output = Some(out);
                }
                Err(err) => {
                    info.status = JobStatus::Error;
                    info.error = Some(err);
                }
            }
            info.completed_at = Some(2);
            *self.job.lock() = Some(info.clone());
            self.done.notify_waiters();
            Ok(info)
        }

        async fn job_wait(&self, _id: &str) -> Result<Option<JobInfo>, String> {
            loop {
                if let Some(info) = self.job.lock().clone()
                    && info.status != JobStatus::Running
                {
                    return Ok(Some(info));
                }
                self.done.notified().await;
            }
        }

        async fn session_synthetic(&self, message: SyntheticMessage) -> Result<(), String> {
            self.notices.lock().push(message);
            self.done.notify_waiters();
            Ok(())
        }
    }

    fn video_model(provider: &str, id: &str) -> ModelSummary {
        ModelSummary {
            provider_id: provider.into(),
            id: id.into(),
            name: id.into(),
            family: None,
            released: 0.0,
            variants: vec![],
            cost: json!({}),
            status: "active".into(),
            input: vec!["text".into()],
        }
    }

    #[test]
    fn video_path_inserts_index_before_extension() {
        assert_eq!(
            video_path(Path::new("/a/kite.mp4"), 0),
            Path::new("/a/kite.mp4")
        );
        assert_eq!(
            video_path(Path::new("/a/kite.mp4"), 1),
            Path::new("/a/kite-1.mp4")
        );
        assert_eq!(video_path(Path::new("/a/.env"), 1), Path::new("/a/.env-1"));
    }

    #[tokio::test]
    async fn generate_video_runs_permissions_frames_references_and_saves_multiple_files() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("first.png"), PNG).unwrap();

        let host = Arc::new(FakeHost {
            blobs_dir: data.join("blobs"),
            models: Mutex::new(vec![video_model("test", "director")]),
            videos: Mutex::new(2),
            ..Default::default()
        });
        let mut global = oc_util::Global::resolve();
        global.data = data.clone();
        global.tmp = tmp.path().join("tmp");
        global.home = tmp.path().join("home");
        let ctx = ToolContext {
            codemode: false,
            automation_id: None,
            session_id: "ses_test".into(),
            message_id: "msg_test".into(),
            call_id: "call_1".into(),
            agent: "build".into(),
            directory: work.clone(),
            worktree: work.clone(),
            project_id: "prj".into(),
            workspace_id: None,
            global: Arc::new(global),
            cancel: tokio_util::sync::CancellationToken::new(),
            stop: Default::default(),
            progress: Arc::new(|_| {}),
            config: Arc::new(ToolConfig::default()),
            host: host.clone(),
        };

        let tool = VideoGenerateTool::new();
        assert!(tool.options().codemode);

        let result = tool
            .execute(
                json!({
                    "prompt": "the kite takes off",
                    "start": "first.png",
                    "end": "https://example.test/last.png",
                    "references": ["https://example.test/voice.mp3?sig=1", "https://example.test/motion.mp4"],
                    "duration": 6,
                    "aspect": "16:9",
                    "resolution": "720p",
                    "sound": true,
                    "path": "kite.mp4"
                }),
                ctx,
            )
            .await
            .unwrap();

        let meta = result.metadata.as_ref().unwrap();
        let id = meta["jobID"].as_str().unwrap().to_string();
        assert!(id.starts_with("video_"));
        let first = work.join("kite.mp4");
        let second = work.join("kite-1.mp4");
        assert_eq!(meta["path"], first.display().to_string());
        assert_eq!(meta["model"], "test/director");

        // Wait for notify_when_done to emit synthetic notice.
        for _ in 0..50 {
            if !host.notices.lock().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let notices = host.notices.lock();
        assert_eq!(notices.len(), 1);
        assert_eq!(
            notices[0].text,
            format!(
                "<background-result kind=\"video\" id=\"{id}\" state=\"completed\">\nVideo request finished. Saved 2 videos: {}, {}.\n</background-result>",
                first.display(),
                second.display()
            )
        );
        assert_eq!(std::fs::read(&first).unwrap(), [MP4, &[0]].concat());
        assert_eq!(std::fs::read(&second).unwrap(), [MP4, &[1]].concat());

        let start = &host.starts.lock()[0];
        assert_eq!(start["duration"], 6);
        assert_eq!(start["aspect"], "16:9");
        assert_eq!(start["resolution"], "720p");
        assert_eq!(start["sound"], true);
        assert_eq!(start["start"]["source"]["mediaType"], "image/png");
        assert_eq!(
            start["end"]["source"]["url"],
            "https://example.test/last.png"
        );
        assert_eq!(start["references"][0]["source"]["mediaType"], "audio/mpeg");
        assert_eq!(start["references"][1]["source"]["mediaType"], "video/mp4");

        let perms = host.permissions.lock();
        let pairs: Vec<(&str, Vec<&str>)> = perms
            .iter()
            .map(|(a, r)| (a.as_str(), r.iter().map(String::as_str).collect()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("generate_video", vec!["test/director"]),
                ("edit", vec!["kite.mp4"]),
                ("read", vec!["first.png"]),
                ("webfetch", vec!["https://example.test/last.png"]),
                ("webfetch", vec!["https://example.test/voice.mp3?sig=1"]),
                ("webfetch", vec!["https://example.test/motion.mp4"]),
            ]
        );
    }
}
