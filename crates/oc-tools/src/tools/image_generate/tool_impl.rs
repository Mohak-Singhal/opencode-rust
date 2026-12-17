//! `Tool` implementation for `generate_image`, permission messaging and
//! done-notifications (extracted from `image_generate.rs`).

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine;
use oc_schema::Metadata;
use serde_json::{Value, json};

use super::{
    DESCRIPTION, GENERATE_TIMEOUT, ImageGenerateTool, Input, LEAF, NAME, SCHEMA, extension, notice,
    reference,
};
use crate::file_access::{self, Kind, Target};
use crate::host::{JobRecovery, JobStart, JobStatus, PermissionError, SyntheticMessage, ToolHost};
use crate::tool::{
    DefinitionContext, ErrorCause, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions,
    ToolResult, decode, meta,
};

fn permission_message(error: PermissionError) -> String {
    match error {
        PermissionError::Declined | PermissionError::LocationClosed => String::new(),
        PermissionError::Corrected { feedback } => feedback,
        PermissionError::Blocked { message } | PermissionError::Other { message } => message,
    }
}

/// The background generation: call the image model, then save the image with the extension of its real format.
async fn run(
    host: Arc<dyn ToolHost>,
    ctx: ToolContext,
    request: Value,
    reference: String,
    stem: PathBuf,
    target: Option<Target>,
) -> Result<String, String> {
    let generated = tokio::time::timeout(GENERATE_TIMEOUT, host.generate_image(request))
        .await
        .map_err(|_| "Image generation timed out after 30 minutes.".to_string())??;
    let Some(all_images) = generated
        .get("images")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    else {
        return Err(format!("{reference} returned no image."));
    };
    // v2.6.0: save every returned image with its detected MIME extension.
    let mut saved: Vec<String> = Vec::with_capacity(all_images.len());
    for (idx, image) in all_images.iter().enumerate() {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(image["data"].as_str().unwrap_or_default())
            .unwrap_or_default();
        let ext =
            extension(crate::mime::detect_media(&bytes).unwrap_or("image/png")).unwrap_or(".png");
        let file = if all_images.len() == 1 {
            PathBuf::from(format!("{}{ext}", stem.display()))
        } else {
            PathBuf::from(format!("{}-{}{ext}", stem.display(), idx + 1))
        };
        // The edit prompt covered the requested path. Replacing a different existing file needs its own approval; a new
        // file only has to pass the deny rules.
        if let Some(target) = &target
            && file != target.absolute
        {
            let actual = file_access::resolve(&ctx, &file.to_string_lossy(), Some(Kind::File));
            let replaces = tokio::fs::metadata(&file).await.is_ok();
            let request = ctx.permission("edit", vec![actual.resource], None, None);
            let result = if replaces {
                host.ask_permission(crate::host::PermissionRequest {
                    save: Some(vec!["*".into()]),
                    ..request
                })
                .await
            } else {
                host.check_permission(request).await
            };
            result.map_err(permission_message)?;
        }
        if let Some(parent) = file.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| e.to_string())?;
        }
        tokio::fs::write(&file, &bytes)
            .await
            .map_err(|e| e.to_string())?;
        saved.push(file.display().to_string());
    }
    if saved.len() == 1 {
        Ok(format!(
            "Image request finished. Saved image: {} ({reference}).\nUse the read tool on this path to view the image.",
            saved[0]
        ))
    } else {
        Ok(format!(
            "Image request finished. Saved {} images: {} ({reference}).\nUse the read tool on these paths to view the images.",
            saved.len(),
            saved.join(", ")
        ))
    }
}

/// `notifyWhenDone`: the job's outcome as an `<image>` notice in the session, then the background record settles.
fn notify_when_done(host: Arc<dyn ToolHost>, session_id: String, id: String, file: String) {
    tokio::spawn(async move {
        let Ok(Some(info)) = host.job_wait(&id).await else {
            return;
        };
        if info.status == JobStatus::Running {
            return;
        }
        let body = match info.status {
            JobStatus::Completed => info.output.clone().unwrap_or_default(),
            JobStatus::Error => info
                .error
                .clone()
                .unwrap_or_else(|| format!("Image request failed for {file}.")),
            _ => format!("Image request for {file} was cancelled."),
        };
        let state = info.status.as_str();
        let _ = host
            .session_synthetic(SyntheticMessage {
                id: info.notification_id.clone(),
                session_id,
                description: "Image generation".into(),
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

#[async_trait]
impl Tool for ImageGenerateTool {
    fn name(&self) -> &str {
        NAME
    }

    fn options(&self) -> ToolOptions {
        // Upstream ImageGenerateTool.Plugin registers only as a Code Mode tool.
        ToolOptions {
            codemode: true,
            pinned: true,
            ..ToolOptions::default()
        }
    }

    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        crate::tools::definition(NAME, DESCRIPTION, SCHEMA)
    }

    async fn execute(&self, raw: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let input: Input = decode(raw)?;
        let resolved = self
            .resolve_model(&ctx, input.model.as_deref(), input.images.is_some())
            .await?;
        let model = &resolved.model;
        let variant = resolved.variant.clone();
        let reference = reference(model, variant.as_deref());
        let target = input
            .path
            .as_deref()
            .map(|p| file_access::resolve(&ctx, p, Some(Kind::File)));
        // The extension the image is saved with follows its real format, whatever the requested path ends in.
        let stem = match &target {
            Some(t) => {
                let absolute = t.absolute.to_string_lossy().into_owned();
                let ext = t.absolute.extension().map(|e| e.len() + 1).unwrap_or(0);
                // `path.extname` ignores a leading dot (`.env` has no extension).
                let ext = if t.absolute.file_name().is_some_and(|n| n.len() == ext) {
                    0
                } else {
                    ext
                };
                PathBuf::from(&absolute[..absolute.len() - ext])
            }
            None => ctx
                .global
                .tmp
                .join("images")
                .join(&ctx.session_id)
                .join(format!("image_{}", oc_schema::id::create(false, None))),
        };

        let mut metadata = Metadata::new();
        metadata.insert("prompt".into(), json!(input.prompt));
        if let Some(images) = &input.images {
            metadata.insert("images".into(), json!(images));
        }
        if input.model.is_some() {
            metadata.insert("model".into(), json!(reference));
        }
        if let Some(path) = &input.path {
            metadata.insert("path".into(), json!(path));
        }
        metadata.insert("model".into(), json!(reference));
        ctx.host
            .ask_permission(ctx.permission(
                NAME,
                vec![reference.clone()],
                Some(vec!["*".into()]),
                Some(metadata),
            ))
            .await
            .map_err(|e| e.into_tool_error(LEAF))?;
        if let Some(target) = &target {
            file_access::authorize_external(&ctx, &[target], None)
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
        let mut images = vec![];
        for source in input.images.iter().flatten() {
            images.push(self.read_image(&ctx, source).await?);
        }

        // Everything that needs the user or can fail fast happened above; the paid call runs as a background job.
        let mut model_ref = serde_json::Map::new();
        model_ref.insert("providerID".into(), json!(model.provider_id));
        model_ref.insert("id".into(), json!(model.id));
        if let Some(v) = &variant {
            model_ref.insert("variant".into(), json!(v));
        }
        let mut request = serde_json::Map::new();
        request.insert("model".into(), Value::Object(model_ref));
        request.insert("prompt".into(), json!(input.prompt));
        request.insert("n".into(), json!(1));
        if let Some(aspect) = &input.aspect {
            request.insert("aspect".into(), json!(aspect));
        }
        if let Some(resolution) = &input.resolution {
            request.insert("resolution".into(), json!(resolution));
        }
        if !images.is_empty() || input.images.is_some() {
            request.insert("images".into(), Value::Array(images));
        }
        let stem_text = stem.display().to_string();
        let host = ctx.host.clone();
        let failed = stem_text.clone();
        let job_run = run(
            host.clone(),
            ctx.clone(),
            Value::Object(request),
            reference.clone(),
            stem.clone(),
            target.clone(),
        );
        // The job keeps this text, so a restart can still deliver the outcome.
        let job_run = async move {
            job_run
                .await
                .map_err(|message| format!("Image request failed for {failed}: {message}"))
        };
        let id = format!("image_{}", oc_schema::id::create(false, None));
        let job = host
            .job_start(JobStart {
                id: id.clone(),
                kind: NAME.into(),
                title: Some(input.prompt.clone()),
                metadata: meta(vec![
                    ("sessionID", json!(ctx.session_id)),
                    ("path", json!(stem_text)),
                    ("model", json!(reference)),
                ]),
                recovery: Some(JobRecovery::Image {
                    session_id: ctx.session_id.clone(),
                    path: stem_text.clone(),
                    model: reference.clone(),
                }),
                run: Box::pin(job_run),
            })
            .await
            .map_err(|m| ToolError::with_cause(LEAF, ErrorCause::Error(m)))?;
        let _ = host.job_background(&job.id).await;
        notify_when_done(host, ctx.session_id.clone(), id.clone(), stem_text.clone());
        let content = [
            format!(
                "Image job {id} started in the background with {reference}. It will be saved as {stem_text} with the extension of its real format (.png, .jpg, .webp or .gif); the notice gives the exact path.{}",
                resolved.note.unwrap_or_default()
            ),
            "You will be notified automatically when it finishes or fails.".to_string(),
            "DO NOT sleep, poll, check whether the file exists, or request the same image again while it runs.".to_string(),
            "Work on other tasks, or briefly tell the user what you started and end your response.".to_string(),
        ]
        .join("\n");
        Ok(ToolResult::text(content.clone())
            .with_output(json!(content))
            .with_metadata(meta(vec![
                ("path", json!(stem_text)),
                ("model", json!(reference)),
                ("jobID", json!(id)),
            ])))
    }
}
