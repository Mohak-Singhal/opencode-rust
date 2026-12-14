//! `unsupportedParts` / `unsupportedMedia` from `session/model-request.ts` (v2.4.6): media the model cannot read is
//! replaced with a note before the request is sent, and a mislabeled inline image gets its sniffed type.
//!
//! - Stored media can carry any case or parameters (MCP servers report them as-is), so the bare type is classified.
//! - An inline image must be non-empty, valid base64 whose magic bytes, when recognized, name an image (#69008).
//! - Only Gemini's protocols carry audio and video, even for a model that lists the modality (#68388).
//! - xAI rejects image types other than PNG, JPEG and WebP.
//! - A PDF that needs a password is replaced, since providers reject it and a stored one would fail every later
//!   turn (#68911).

use oc_ai::media::{MediaAsset, MediaSource};
use oc_ai::types::{ContentPart, Message, ToolContent, ToolResultValue};
use oc_tools::mime_inline::{decode_lenient, detect_media_from_base64, essence, is_valid_base64};

/// xAI rejects any other image type (e.g. GIF) with invalid_image, and the stored image would fail every later turn.
const XAI_IMAGE_MIMES: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];

/// What `unsupportedMedia` decides for one media item.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MediaUpdate {
    /// Replace the item with this text.
    Text(String),
    /// Keep the item under a repaired MIME type.
    Mime(String),
}

/// An inline payload, as stored.
#[derive(Clone, Copy)]
enum Inline<'a> {
    Base64(&'a str),
    Bytes(&'a [u8]),
}

/// One media item as `replaceMedia` hands it to `unsupportedMedia`.
struct Item<'a> {
    mime: &'a str,
    name: Option<&'a str>,
    inline: Option<Inline<'a>>,
}

impl Item<'_> {
    fn data(&self) -> Option<Vec<u8>> {
        match self.inline? {
            Inline::Base64(data) => Some(decode_lenient(data)),
            Inline::Bytes(data) => Some(data.to_vec()),
        }
    }
}

/// The model facts `unsupportedMedia` reads.
pub struct MediaRules<'a> {
    pub input: &'a [String],
    pub provider: &'a str,
    /// The route's protocol id, or `None` where upstream passes no API (then audio and video are not refused for the
    /// protocol).
    pub protocol: Option<&'a str>,
}

/// `AUDIO_VIDEO_APIS` (`generate-content`, `interactions`): the port's protocol ids for those APIs.
fn carries_audio_video(protocol: &str) -> bool {
    protocol == oc_ai::protocols::gemini::ADAPTER
        || protocol == oc_ai::protocols::google_interactions::ADAPTER
}

fn modality(mime: &str) -> Option<&'static str> {
    if mime.starts_with("image/") {
        Some("image")
    } else if mime.starts_with("audio/") {
        Some("audio")
    } else if mime.starts_with("video/") {
        Some("video")
    } else if mime == "application/pdf" {
        Some("pdf")
    } else {
        None
    }
}

fn error(label: &str, reason: &str) -> MediaUpdate {
    MediaUpdate::Text(format!(
        "ERROR: Cannot read {label} ({reason}). Inform the user."
    ))
}

/// The inline image check: `Err` replaces the item, `Ok` is the (possibly sniffed) type.
fn check_image(inline: Inline, declared: &str, label: &str) -> Result<String, MediaUpdate> {
    let valid = match inline {
        Inline::Base64(data) => is_valid_base64(data),
        Inline::Bytes(data) => !data.is_empty(),
    };
    if !valid {
        return Err(error(label, "the image data is empty or not valid base64"));
    }
    let detected = match inline {
        Inline::Base64(data) => detect_media_from_base64(data),
        Inline::Bytes(data) => oc_tools::mime::detect_media(&data[..data.len().min(64)]),
    };
    match detected {
        Some(found) if !found.starts_with("image/") => {
            Err(error(label, &format!("unsupported image format: {found}")))
        }
        Some(found) => Ok(found.to_string()),
        None => Ok(declared.to_string()),
    }
}

/// The modality or type the model cannot take, if any.
fn unsupported_input(md: &str, mime: &str, rules: &MediaRules) -> Option<String> {
    let audio_video = md == "audio" || md == "video";
    if !rules.input.iter().any(|c| c.starts_with(md))
        || (audio_video && rules.protocol.is_some_and(|p| !carries_audio_video(p)))
    {
        return Some(md.to_string());
    }
    (rules.provider == "xai" && md == "image" && !XAI_IMAGE_MIMES.contains(&mime))
        .then(|| mime.to_string())
}

/// `unsupportedMedia`.
fn unsupported_media(item: &Item, rules: &MediaRules) -> Option<MediaUpdate> {
    let declared = essence(item.mime);
    let md = modality(&declared)?;
    let label = item
        .name
        .map_or_else(|| md.to_string(), |n| format!("\"{n}\""));
    let mut mime = declared.clone();
    if md == "image"
        && let Some(inline) = item.inline
    {
        mime = match check_image(inline, &declared, &label) {
            Ok(mime) => mime,
            Err(update) => return Some(update),
        };
    }
    if let Some(input) = unsupported_input(md, &mime, rules) {
        return Some(error(
            &label,
            &format!("this model does not support {input} input"),
        ));
    }
    if md == "pdf"
        && item
            .data()
            .is_some_and(|bytes| oc_util::pdf::needs_password(&bytes))
    {
        let what = item
            .name
            .map_or_else(|| "pdf".to_string(), |n| format!("\"{n}\""));
        return Some(MediaUpdate::Text(format!(
            "ERROR: Cannot read {what} (the PDF is password protected). Inform the user and ask for a copy without a password."
        )));
    }
    (mime != declared).then_some(MediaUpdate::Mime(mime))
}

/// `unsupportedParts(messages, capabilities, provider, api)`.
pub fn unsupported_parts(messages: &mut [Message], rules: &MediaRules) {
    for part in messages.iter_mut().flat_map(|m| m.content.iter_mut()) {
        match part {
            ContentPart::Media(m) => {
                if let Some(text) = update_asset(&mut m.media, m.filename.as_deref(), rules) {
                    *part = ContentPart::text(text);
                }
            }
            ContentPart::ToolResult(r) => {
                if let ToolResultValue::Content(items) = &mut r.result {
                    items
                        .iter_mut()
                        .for_each(|item| update_tool_file(item, rules));
                }
            }
            _ => {}
        }
    }
}

/// Applies the decision to a media part; returns the replacement text, if any.
fn update_asset(asset: &mut MediaAsset, name: Option<&str>, rules: &MediaRules) -> Option<String> {
    let mime = asset.media_type();
    let inline = match &asset.source {
        MediaSource::Base64 { data, .. } => Some(Inline::Base64(data)),
        MediaSource::Bytes { data, .. } => Some(Inline::Bytes(data)),
        _ => None,
    };
    let item = Item {
        mime: &mime,
        name,
        inline,
    };
    match unsupported_media(&item, rules)? {
        MediaUpdate::Text(text) => Some(text),
        MediaUpdate::Mime(repaired) => {
            if let MediaSource::Base64 { media_type, .. } | MediaSource::Bytes { media_type, .. } =
                &mut asset.source
            {
                *media_type = repaired;
            }
            None
        }
    }
}

/// Applies the decision to a tool-result file; a base64 data URI is rewritten under a repaired type.
fn update_tool_file(item: &mut ToolContent, rules: &MediaRules) {
    let ToolContent::File { uri, mime, name } = item else {
        return;
    };
    let base64 = data_uri_base64(uri).map(str::to_string);
    let media = Item {
        mime,
        name: name.as_deref(),
        inline: base64.as_deref().map(Inline::Base64),
    };
    match unsupported_media(&media, rules) {
        None => {}
        Some(MediaUpdate::Text(text)) => *item = ToolContent::Text { text },
        Some(MediaUpdate::Mime(repaired)) => {
            if let Some(data) = base64 {
                *uri = format!("data:{repaired};base64,{data}");
            }
            *mime = repaired;
        }
    }
}

/// The payload of a `data:...;base64,` URI (`/^data:[^,]*;base64,/i`).
fn data_uri_base64(uri: &str) -> Option<&str> {
    let comma = uri.find(',')?;
    let head = &uri.as_bytes()[..comma];
    let is_base64 = head.len() >= 12
        && head[..5].eq_ignore_ascii_case(b"data:")
        && head[head.len() - 7..].eq_ignore_ascii_case(b";base64");
    is_base64.then(|| &uri[comma + 1..])
}

#[cfg(test)]
mod tests;
