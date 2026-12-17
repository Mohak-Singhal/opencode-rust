//! `generate_image` (`core/src/tool/plugin/image-generate.ts`): generate or edit one image as a
//! background job. Core registers it only while an image model is available and `experimental.image_generate`
//! isn't `false`; the generation itself goes through the host (`Generate.image`).

use std::path::Path;
use std::time::Duration;

use base64::Engine;
use futures::StreamExt;
use oc_schema::Metadata;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::file_access;
use crate::host::ModelSummary;
use crate::tool::{ToolContext, ToolError};

mod tool_impl;

pub const NAME: &str = "generate_image";
pub const MAX_INPUT_BYTES: usize = 20 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
const GENERATE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const INPUT_TYPES: &[&str] = &["image/png", "image/jpeg", "image/webp", "image/gif"];

pub const DESCRIPTION: &str = "Generates a new image, or edits existing ones.\nOnly call this when the user asks you to create or edit an image. If you think an image would help but the user didn't ask for one, ask them first instead of generating it.\nImages you pass are used as the source to edit, or as references for style and subject.\nEach call makes one image. For several images, call it once per image.\nIt runs in the background: the call starts a job and returns right away, and you are notified automatically when the image is saved, with its path. Never poll, sleep, or check for the file while you wait.\nDon't repeat a request unless the user asks.";

const SCHEMA: &str = include_str!("../../schemas/experimental_image_generate.json");
/// A failure that is not a `ToolFailure` of the tool's own (`Unable to generate image`).
const LEAF: &str = "Unable to generate image";

fn extension(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some(".png"),
        "image/jpeg" => Some(".jpg"),
        "image/webp" => Some(".webp"),
        "image/gif" => Some(".gif"),
        _ => None,
    }
}

/// `ImageNotice.text`: the completion notice of a background image job, tagged with its job ID like
/// `<background-result kind="shell" id=…>` notices.
pub fn notice(id: &str, state: &str, body: &str) -> String {
    crate::background_result::render(
        &format!("kind=\"image\" id=\"{id}\" state=\"{state}\""),
        body,
    )
}

/// The preferred model from `experimental.image_generate.model`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfiguredModel {
    pub provider_id: String,
    pub model: String,
    pub variant: Option<String>,
}

#[derive(Deserialize)]
struct Input {
    prompt: String,
    images: Option<Vec<String>>,
    aspect: Option<String>,
    resolution: Option<String>,
    model: Option<String>,
    path: Option<String>,
}

struct Resolved {
    model: ModelSummary,
    variant: Option<String>,
    note: Option<String>,
}

fn accepts_images(model: &ModelSummary) -> bool {
    model.input.iter().any(|i| i.starts_with("image"))
}

/// The newest image model from the session's provider, otherwise the newest available one.
pub fn default_model<'a>(
    available: &'a [ModelSummary],
    provider_id: Option<&str>,
    images: bool,
) -> Option<&'a ModelSummary> {
    let candidates: Vec<&ModelSummary> = available
        .iter()
        .filter(|m| !images || accepts_images(m))
        .collect();
    candidates
        .iter()
        .find(|m| Some(m.provider_id.as_str()) == provider_id)
        .or(candidates.first())
        .copied()
}

/// `Model.Ref.parse`: `providerID/modelID[#variant]`.
fn parse_ref(input: &str) -> Option<(String, String, Option<String>)> {
    let provider_end = input.find('/').filter(|i| *i > 0)?;
    let provider = &input[..provider_end];
    let rest = &input[provider_end + 1..];
    let (id, variant) = match rest.find('#') {
        Some(i) => (&rest[..i], Some(&rest[i + 1..])),
        None => (rest, None),
    };
    if id.is_empty()
        || provider.contains('#')
        || variant.is_some_and(|v| v.is_empty() || v.contains('#'))
    {
        return None;
    }
    Some((
        provider.to_string(),
        id.to_string(),
        variant.map(String::from),
    ))
}

fn reference(model: &ModelSummary, variant: Option<&str>) -> String {
    format!(
        "{}/{}{}",
        model.provider_id,
        model.id,
        variant.map(|v| format!("#{v}")).unwrap_or_default()
    )
}

pub struct ImageGenerateTool {
    http: reqwest::Client,
}

impl ImageGenerateTool {
    pub fn new(http: reqwest::Client) -> Self {
        Self { http }
    }

    async fn resolve_model(
        &self,
        ctx: &ToolContext,
        input: Option<&str>,
        images: bool,
    ) -> Result<Resolved, ToolError> {
        let available = ctx
            .host
            .models_list(&["image".to_string()])
            .await
            .map_err(|m| ToolError::caused_by(LEAF, m))?;
        let Some(input) = input else {
            // A configured default is a preference: when it can't serve this call, pick automatically and say so.
            let configured = ctx.config.image_model.clone();
            let preferred = configured.as_ref().and_then(|c| {
                available
                    .iter()
                    .find(|m| m.provider_id == c.provider_id && m.id == c.model)
            });
            let variant_missing = match (&configured, preferred) {
                (Some(c), Some(p)) => c.variant.as_ref().is_some_and(|v| !p.variants.contains(v)),
                _ => false,
            };
            if let Some(p) = preferred
                && !variant_missing
                && (!images || accepts_images(p))
            {
                return Ok(Resolved {
                    model: p.clone(),
                    variant: configured.and_then(|c| c.variant),
                    note: None,
                });
            }
            let session = ctx
                .host
                .session_get(&ctx.session_id)
                .await
                .map_err(|m| ToolError::caused_by(LEAF, m))?;
            let provider_id = session.model.map(|m| m.provider_id);
            let Some(model) = default_model(&available, provider_id.as_deref(), images) else {
                return Err(ToolError::new(if images {
                    "None of the available image models accept input images."
                } else {
                    "No image model is available."
                }));
            };
            let Some(configured) = configured else {
                return Ok(Resolved {
                    model: model.clone(),
                    variant: None,
                    note: None,
                });
            };
            let wanted = format!(
                "{}/{}{}",
                configured.provider_id,
                configured.model,
                configured
                    .variant
                    .as_ref()
                    .map(|v| format!("#{v}"))
                    .unwrap_or_default()
            );
            let reason = if preferred.is_none() {
                "isn't available".to_string()
            } else if variant_missing {
                format!(
                    "has no variant \"{}\"",
                    configured.variant.unwrap_or_default()
                )
            } else {
                "doesn't accept input images".to_string()
            };
            let note = format!(
                " {wanted} {reason}; used {}/{}.",
                model.provider_id, model.id
            );
            return Ok(Resolved {
                model: model.clone(),
                variant: None,
                note: Some(note),
            });
        };
        let Some((provider_id, id, variant)) = parse_ref(input) else {
            return Err(ToolError::new(format!(
                "Invalid model \"{input}\". Use \"providerID/modelID\" or \"providerID/modelID#variant\"."
            )));
        };
        let Some(model) = available
            .iter()
            .find(|m| m.provider_id == provider_id && m.id == id)
        else {
            return Err(ToolError::new(format!(
                "Model \"{provider_id}/{id}\" is not an available image model. Use the models tool with type: \"image\" to see what is available."
            )));
        };
        if let Some(v) = &variant
            && !model.variants.contains(v)
        {
            return Err(ToolError::new(if model.variants.is_empty() {
                format!("Model \"{provider_id}/{id}\" has no variants. Omit the variant.")
            } else {
                format!(
                    "Variant \"{v}\" is not available for \"{provider_id}/{id}\". Available: {}.",
                    model.variants.join(", ")
                )
            }));
        }
        if images && !accepts_images(model) {
            let capable: Vec<String> = available
                .iter()
                .filter(|m| accepts_images(m))
                .take(3)
                .map(|m| format!("{}/{}", m.provider_id, m.id))
                .collect();
            return Err(ToolError::new(if capable.is_empty() {
                format!(
                    "Model \"{provider_id}/{id}\" does not accept input images, and no available image model does."
                )
            } else {
                format!(
                    "Model \"{provider_id}/{id}\" does not accept input images. Image models that do: {}.",
                    capable.join(", ")
                )
            }));
        }
        Ok(Resolved {
            model: model.clone(),
            variant,
            note: None,
        })
    }

    /// `readImage`: a local file or an http(s) URL as `{data, mime, name}`.
    async fn read_image(&self, ctx: &ToolContext, source: &str) -> Result<Value, ToolError> {
        let bytes = self.read_bytes(ctx, source).await?;
        let Some(mime) =
            crate::mime::detect_media(&bytes).filter(|mime| INPUT_TYPES.contains(mime))
        else {
            return Err(ToolError::new(format!(
                "{source} is not a PNG, JPEG, WebP or GIF image."
            )));
        };
        let name = Path::new(source)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(
            json!({ "data": base64::engine::general_purpose::STANDARD.encode(&bytes), "mime": mime, "name": name }),
        )
    }

    async fn read_bytes(&self, ctx: &ToolContext, source: &str) -> Result<Vec<u8>, ToolError> {
        let lower = source.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            // Downloads follow the same rule as the webfetch tool, so denying web access also covers image URLs.
            let mut metadata = Metadata::new();
            metadata.insert("url".into(), json!(source));
            ctx.host
                .ask_permission(ctx.permission(
                    "webfetch",
                    vec![source.to_string()],
                    Some(super::webfetch::permission_site(source)),
                    Some(metadata),
                ))
                .await
                .map_err(|e| e.into_tool_error(LEAF))?;
            let too_large = || ToolError::new(format!("{source} is larger than 20 MiB."));
            let download = async {
                let response = self
                    .http
                    .get(source)
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
                let status = response.status();
                if !status.is_success() {
                    return Err(format!(
                        "StatusCode: non 2xx status code ({} GET {source})",
                        status.as_u16()
                    ));
                }
                if response
                    .content_length()
                    .is_some_and(|l| l as usize > MAX_INPUT_BYTES)
                {
                    return Ok(Err(too_large()));
                }
                let mut body = Vec::new();
                let mut stream = response.bytes_stream();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(|e| e.to_string())?;
                    if body.len() + chunk.len() > MAX_INPUT_BYTES {
                        return Ok(Err(too_large()));
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(Ok(body))
            };
            return match tokio::time::timeout(DOWNLOAD_TIMEOUT, download).await {
                Err(_) => Err(ToolError::new(format!("Timed out downloading {source}."))),
                Ok(Err(cause)) => Err(ToolError::caused_by(
                    format!("Unable to download {source}"),
                    cause,
                )),
                Ok(Ok(result)) => result,
            };
        }
        let target = file_access::authorize_read(ctx, source, None)
            .await
            .map_err(|e| e.into_tool_error(LEAF))?;
        let Ok(info) = tokio::fs::metadata(&target.absolute).await else {
            return Err(ToolError::new(format!("File not found: {source}")));
        };
        if info.len() as usize > MAX_INPUT_BYTES {
            return Err(ToolError::new(format!("{source} is larger than 20 MiB.")));
        }
        tokio::fs::read(&target.absolute)
            .await
            .map_err(|e| ToolError::caused_by(LEAF, e.to_string()))
    }
}

#[cfg(test)]
mod tests;
