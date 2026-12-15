//! System One request encoding (split from `system_one` for size):
//! question/state/media placement and request-body assembly.

use serde_json::{Value, json};

use super::super::{DecisionPart, DecisionRequest};
use crate::error::AIError;
use crate::json::{Object, encode as json_encode, merge_records};
use crate::media::{MediaAsset, MediaKind};
use crate::route::media::{invalid_request, require_inline};

use super::{MediaInput, NAME};

pub(crate) fn encode_questions(questions: &[Object]) -> Result<Object, AIError> {
    let mut out = Object::new();
    for question in questions {
        let name = question
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let instructions = question.get("instructions").cloned().unwrap_or(Value::Null);
        let value = match question.get("type").and_then(Value::as_str) {
            Some("predicate") => match question.get("criteria") {
                Some(criteria) => {
                    json!({ "type": "noul", "instructions": instructions, "criteria": criteria })
                }
                None => json!({ "type": "noul", "instructions": instructions }),
            },
            Some("score") => {
                let criteria: Vec<Value> = question
                    .get("levels")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|level| {
                        let label = level
                            .get("label")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        match level.get("description").and_then(Value::as_str) {
                            Some(d) => json!(format!("{label}: {d}")),
                            None => json!(label),
                        }
                    })
                    .collect();
                json!({ "type": "score", "instructions": instructions, "criteria": criteria })
            }
            _ => {
                // Options are map keys, so `true` is sent as "true" and mapped back by the choice value.
                let choices = question
                    .get("choices")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let keys: Vec<String> = choices.iter().map(|c| key_of(c.get("value"))).collect();
                let unique: std::collections::HashSet<&String> = keys.iter().collect();
                if unique.len() != keys.len() {
                    return Err(invalid_request(format!(
                        "Decision choice options are sent as string keys; \"{name}\" has a boolean and a string with the same text"
                    )));
                }
                let mut criteria = Object::new();
                for (choice, key) in choices.iter().zip(keys) {
                    criteria.insert(
                        key,
                        // `choice.description ?? ""` (v2.4.6 `system-one.ts:105`, #68743).
                        choice
                            .get("description")
                            .filter(|d| !d.is_null())
                            .cloned()
                            .unwrap_or_else(|| json!("")),
                    );
                }
                json!({ "type": "choice", "instructions": instructions, "criteria": criteria })
            }
        };
        out.insert(name, value);
    }
    Ok(out)
}

/// `String(choice.value)`.
pub(super) fn key_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(other) => crate::json::js_string(other),
        None => "undefined".into(),
    }
}

/// A lone text or JSON part is the state itself; several are a list.
fn state(mut items: Vec<Value>) -> Value {
    if items.len() == 1 {
        items.remove(0)
    } else {
        Value::Array(items)
    }
}

/// `plain(part)`; media parts are `undefined`, which a JSON array encodes as `null`.
fn plain(part: &DecisionPart) -> Value {
    match part {
        DecisionPart::Text(t) => json!(t),
        DecisionPart::Json(v) => v.clone(),
        DecisionPart::Media { .. } => Value::Null,
    }
}

fn unsupported(request: &DecisionRequest, asset: &MediaAsset, accepted: &str) -> AIError {
    AIError::unsupported(
        "decision.media",
        format!("{NAME} takes {accepted} here; got {}", asset.media_type()),
        Some(&request.model.provider),
        Some(&request.model.route.id),
    )
}

/// A media part as a Chat Completions content part; `files` sends other media, such as PDFs, as `file` parts
/// (2.3.0, #63443).
fn state_item(
    request: &DecisionRequest,
    part: &DecisionPart,
    files: bool,
) -> Result<Value, AIError> {
    let DecisionPart::Media {
        media: asset,
        filename,
    } = part
    else {
        return Ok(plain(part));
    };
    let kind = asset.kind();
    if !files && !matches!(kind, MediaKind::Image | MediaKind::Audio | MediaKind::Video) {
        return Err(unsupported(request, asset, "images, audio and video"));
    }
    let inline = require_inline(NAME, asset)?;
    Ok(match kind {
        MediaKind::Image => json!({ "type": "image_url", "image_url": { "url": inline.data_url } }),
        MediaKind::Video => json!({ "type": "video_url", "video_url": { "url": inline.data_url } }),
        MediaKind::Audio => {
            let format = inline.mime["audio/".len().min(inline.mime.len())..].to_lowercase();
            let format = audio_format(&format).unwrap_or(&format).to_string();
            json!({ "type": "input_audio", "input_audio": { "data": inline.base64, "format": format } })
        }
        _ => {
            let mut file = Object::new();
            file.insert("file_data".into(), json!(inline.data_url));
            if let Some(name) = filename {
                file.insert("filename".into(), json!(name));
            }
            json!({ "type": "file", "file": file })
        }
    })
}

/// OpenRouter's `input_audio` format names for MIME subtypes that aren't one themselves.
fn audio_format(subtype: &str) -> Option<&'static str> {
    match subtype {
        "x-wav" | "wave" | "vnd.wave" => Some("wav"),
        "x-m4a" => Some("m4a"),
        "x-aiff" => Some("aiff"),
        "x-flac" => Some("flac"),
        _ => None,
    }
}

fn place_media(request: &DecisionRequest, media_input: MediaInput) -> Result<Object, AIError> {
    let parts = &request.input;
    let media: Vec<&MediaAsset> = parts
        .iter()
        .filter_map(|p| match p {
            DecisionPart::Media { media, .. } => Some(&**media),
            _ => None,
        })
        .collect();
    let mut out = Object::new();
    if media.is_empty() {
        out.insert("state".into(), state(parts.iter().map(plain).collect()));
        return Ok(out);
    }
    match media_input {
        MediaInput::State => {
            let mut items = vec![];
            for part in parts {
                items.push(state_item(request, part, true)?);
            }
            out.insert("state".into(), Value::Array(items));
        }
        // Chat-style content in one user message: text and JSON as text parts, media as in `state`.
        MediaInput::StateMessages => {
            let mut content = vec![];
            for part in parts {
                content.push(match part {
                    DecisionPart::Media { .. } => state_item(request, part, false)?,
                    DecisionPart::Text(t) => json!({ "type": "text", "text": t }),
                    DecisionPart::Json(v) => json!({ "type": "text", "text": json_encode(v) }),
                });
            }
            out.insert(
                "state".into(),
                json!({ "messages": [{ "role": "user", "content": content }] }),
            );
        }
        MediaInput::Root => {
            let lists = [
                (MediaKind::Image, "images"),
                (MediaKind::Audio, "audio"),
                (MediaKind::Video, "videos"),
            ];
            if let Some(unplaced) = media
                .iter()
                .find(|a| !lists.iter().any(|(k, _)| *k == a.kind()))
            {
                return Err(unsupported(request, unplaced, "images, audio and video"));
            }
            let mut inline = vec![];
            for asset in &media {
                inline.push(require_inline(NAME, asset)?);
            }
            out.insert(
                "state".into(),
                state(
                    parts
                        .iter()
                        .filter(|p| !matches!(p, DecisionPart::Media { .. }))
                        .map(plain)
                        .collect(),
                ),
            );
            for (kind, field) in lists {
                let items: Vec<Value> = inline
                    .iter()
                    .zip(&media)
                    .filter(|(_, a)| a.kind() == kind)
                    .map(|(i, _)| json!(i.data_url))
                    .collect();
                if !items.is_empty() {
                    out.insert(field.into(), Value::Array(items));
                }
            }
        }
        MediaInput::Assets => {
            if let Some(unplaced) = media.iter().find(|a| a.kind() != MediaKind::Image) {
                return Err(unsupported(request, unplaced, "images"));
            }
            let mut inline = vec![];
            for asset in &media {
                inline.push(require_inline(NAME, asset)?);
            }
            // Every occurrence of a reference string in the body is replaced with its image, so it must not be
            // ordinary text.
            let mut next = 0;
            let mut items = vec![];
            for part in parts {
                if matches!(part, DecisionPart::Media { .. }) {
                    next += 1;
                    items.push(json!(format!("<image-{next}>")));
                } else {
                    items.push(plain(part));
                }
            }
            out.insert("state".into(), Value::Array(items));
            let mut assets = Object::new();
            for (index, item) in inline.iter().enumerate() {
                assets.insert(
                    format!("<image-{}>", index + 1),
                    json!({ "type": "image", "format": &item.mime["image/".len().min(item.mime.len())..], "data_base64": item.base64 }),
                );
            }
            out.insert("assets".into(), Value::Object(assets));
        }
    }
    Ok(out)
}

/// `SystemOne.encodeBody(request, fallback)`: the body without `model`; media goes where the model's
/// `media_input` says, else `fallback`.
pub fn encode_body(request: &DecisionRequest, fallback: MediaInput) -> Result<Object, AIError> {
    let questions = encode_questions(&request.questions)?;
    let media_input = request
        .model
        .media_input
        .as_deref()
        .and_then(MediaInput::parse)
        .unwrap_or(fallback);
    let placed = place_media(request, media_input)?;
    let mut out = merge_records(&[
        request.provider_options.as_ref(),
        request.http.as_ref().and_then(|h| h.body.as_ref()),
    ])
    .unwrap_or_default();
    for (k, v) in placed {
        out.insert(k, v);
    }
    out.insert("questions".into(), Value::Object(questions));
    Ok(out)
}
