//! Stored media references (`experimental.media_blob`, #60116): `util/media.ts` (`createMediaCache`,
//! `isMissingMedia`), `prompt/codec.ts` (`restoredPromptInput`) and `prompt/restore.ts` (`usePromptRestore`).
//!
//! The transcript store reads messages and the inbox with `X-OpenCode-Capabilities: experimental-media-uri`, so a
//! server that keeps media in blobs sends `media:<hash>` refs instead of inline bytes. A ref's bytes are read once
//! (`GET /api/experimental/media/<hash>`) and cached by hash; restoring a sent prompt reads them back into `data:`
//! URIs first.

use std::sync::Arc;

use super::{App, Toast};
use crate::api::Client;
use crate::api::types::{Content, Message};

/// Kind of media exposed by a session message or prompt attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaViewMode {
    #[default]
    Fit,
    Fill,
    Actual,
}

/// A stable, user-facing image or video attachment collected from TUI data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaItem {
    pub id: String,
    pub kind: MediaKind,
    pub mime: String,
    pub uri: String,
    pub name: Option<String>,
    /// An absolute path on this terminal's machine, such as a composer draft's file.
    pub path: Option<String>,
    /// The `file://` URL of the server file that a sent attachment's `uri` holds a copy of.
    pub source: Option<String>,
    /// Server location used when a remote TUI must read a file-backed source.
    pub directory: Option<String>,
}

/// `mediaMime`: the type of a name's extension (upstream `MEDIA_EXTENSIONS`).
pub fn media_mime_of(name: &str) -> Option<&'static str> {
    let base = native_basename(name);
    let dot = base.rfind('.').filter(|d| *d > 0)?;
    match base[dot..].to_ascii_lowercase().as_str() {
        ".gif" => Some("image/gif"),
        ".jpeg" | ".jpg" => Some("image/jpeg"),
        ".png" => Some("image/png"),
        ".webp" => Some("image/webp"),
        ".mp4" => Some("video/mp4"),
        ".mov" => Some("video/quicktime"),
        ".m4v" => Some("video/x-m4v"),
        _ => None,
    }
}

fn native_basename(name: &str) -> &str {
    if cfg!(windows) {
        name.rsplit(['/', '\\']).next().unwrap_or(name)
    } else {
        name.rsplit('/').next().unwrap_or(name)
    }
}

/// Media classification (upstream `mediaKind`): a non-generic MIME type decides alone;
/// the name's extension is consulted only for a missing or generic (`application/octet-stream`) one.
pub fn media_kind(mime: Option<&str>, name: Option<&str>) -> Option<MediaKind> {
    let mime = mime.unwrap_or_default().to_ascii_lowercase();
    if mime.starts_with("image/") {
        return Some(MediaKind::Image);
    }
    if mime.starts_with("video/") {
        return Some(MediaKind::Video);
    }
    if !mime.is_empty() && mime != "application/octet-stream" {
        return None;
    }
    match name.and_then(media_mime_of) {
        Some(m) if m.starts_with("image/") => Some(MediaKind::Image),
        Some(m) if m.starts_with("video/") => Some(MediaKind::Video),
        _ => None,
    }
}

/// `isPlayableVideo`: a video whose MIME or extension is MP4/MOV/M4V.
pub fn is_playable_video(item: &MediaItem) -> bool {
    item.kind == MediaKind::Video
        && (PLAYABLE_MIMES.contains(&item.mime.to_ascii_lowercase().as_str())
            || item
                .path
                .as_deref()
                .or(item.name.as_deref())
                .and_then(media_mime_of)
                .is_some_and(|mime| PLAYABLE_MIMES.contains(&mime)))
}

/// `mediaName`: the file name without the path a pasted file carries as its name, or the kind label.
pub fn media_name(item: &MediaItem) -> String {
    if let Some(name) = item.name.as_deref() {
        let base = Flavor::of(name).basename(name);
        if !base.is_empty() {
            return base.to_owned();
        }
    }
    match item.kind {
        MediaKind::Image => "Image".to_owned(),
        MediaKind::Video => "Video".to_owned(),
        MediaKind::Other => "File".to_owned(),
    }
}

/// Decode a `file:` URL using WHATWG rules (matching upstream `mediaPath`): preserves UNC
/// hosts, turns `/c:/...` into `c:\...`, and falls back to the raw pathname on bad escapes.
fn media_url_path(raw: &str) -> Option<String> {
    if !has_file_scheme(raw) {
        return None;
    }
    let rest = raw[5..]
        .split(['#', '?'])
        .next()
        .unwrap_or("")
        .replace('\\', "/");
    let (host, raw_path) = if let Some(after) = rest.strip_prefix("//") {
        match after.find('/') {
            Some(pos) => {
                let h = &after[..pos];
                let h = if h.is_empty() || h.eq_ignore_ascii_case("localhost") {
                    None
                } else {
                    Some(h)
                };
                (h, &after[pos..])
            }
            None => (None, "/"),
        }
    } else {
        (None, rest.as_str())
    };
    let pathname = percent_decode(raw_path).unwrap_or_else(|| raw_path.to_owned());
    if let Some(host) = host {
        return Some(format!("\\\\{host}{}", pathname.replace('/', "\\")));
    }
    let bytes = pathname.as_bytes();
    if bytes.len() >= 4
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && bytes[3] == b'/'
    {
        return Some(pathname[1..].replace('/', "\\"));
    }
    Some(pathname)
}

/// `mediaPath`: the file `item` shows — its local `path`, or a `file:` URL's decoded path
/// from `uri` or `source`.
pub fn media_path(item: &MediaItem) -> Option<String> {
    if let Some(path) = item.path.as_deref().filter(|p| !p.is_empty()) {
        return Some(path.to_owned());
    }
    let raw = if has_file_scheme(&item.uri) {
        item.uri.as_str()
    } else {
        item.source.as_deref()?
    };
    media_url_path(raw)
}

/// `mediaFileKey`: `media_path` with any Windows drive letter uppercased.
pub fn media_file_key(item: &MediaItem) -> Option<String> {
    let path = media_path(item)?;
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_lowercase() && bytes[1] == b':' {
        return Some(format!("{}{}", path[..1].to_ascii_uppercase(), &path[1..]));
    }
    Some(path)
}

/// The dedupe key of `mediaPath`/`mediaFileKey` for a port item: the decoded file path
/// (Windows drive letter uppercased) when `uri` or `source` is a `file:` URL, else `uri`.
fn media_source_key(item: &MediaItem) -> String {
    let raw = if has_file_scheme(&item.uri) {
        Some(item.uri.as_str())
    } else {
        item.source.as_deref()
    };
    if let Some(path) = raw.and_then(media_url_path) {
        let bytes = path.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_lowercase() && bytes[1] == b':' {
            return format!("{}{}", path[..1].to_ascii_uppercase(), &path[1..]);
        }
        return path;
    }
    item.uri.clone()
}

/// `viewerMedia`: each file once, at its first appearance, and where `item`'s file sits,
/// or the last item when there is no item.
pub fn viewer_media(items: &[MediaItem], item: Option<&MediaItem>) -> (Vec<MediaItem>, usize) {
    let mut seen: Vec<String> = Vec::new();
    let mut unique: Vec<MediaItem> = Vec::new();
    for entry in items {
        let key = media_source_key(entry);
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        unique.push(entry.clone());
    }
    let index = match item {
        Some(item) => seen
            .iter()
            .position(|key| *key == media_source_key(item))
            .unwrap_or(0),
        None => unique.len().saturating_sub(1),
    };
    (unique, index)
}

/// Collect playable media from the current prompt and the session's messages.
/// Tool outputs are included alongside user attachments, matching the upstream gallery model.
pub fn collect_media(messages: &[Message]) -> Vec<MediaItem> {
    collect_media_at(messages, None, false)
}

pub fn collect_media_at(
    messages: &[Message],
    directory: Option<&str>,
    local: bool,
) -> Vec<MediaItem> {
    collect_media_inner(messages, directory, None, local, None)
}

/// Like [`collect_media_at`], plus reply-mentioned videos when a directory and an
/// existence check are supplied (upstream gallery `message_media` + `replyMedia`).
pub fn collect_media_with_reply(
    messages: &[Message],
    directory: Option<&str>,
    home: Option<&str>,
    exists: &dyn Fn(&str) -> bool,
    local: bool,
) -> Vec<MediaItem> {
    collect_media_inner(messages, directory, home, local, Some(exists))
}

fn collect_media_inner(
    messages: &[Message],
    directory: Option<&str>,
    home: Option<&str>,
    local: bool,
    exists: Option<&dyn Fn(&str) -> bool>,
) -> Vec<MediaItem> {
    let mut items = Vec::new();
    for message in messages {
        if let Some(files) = &message.files {
            for (index, file) in files.iter().enumerate() {
                let uri = file.source_uri().or_else(|| {
                    file.data.as_ref().map(|data| {
                        format!(
                            "data:{};base64,{data}",
                            file.mime.as_deref().unwrap_or("application/octet-stream")
                        )
                    })
                });
                let Some(uri) = uri else { continue };
                let Some(kind) = media_kind(file.mime.as_deref(), file.name.as_deref()) else {
                    continue;
                };
                let source = file
                    .source
                    .as_ref()
                    .filter(|s| s.get("type").and_then(serde_json::Value::as_str) == Some("uri"))
                    .and_then(|s| s.get("uri").and_then(serde_json::Value::as_str))
                    .filter(|u| has_file_scheme(u))
                    .map(str::to_string);
                items.push(MediaItem {
                    id: format!("{}:file:{index}", message.id),
                    kind,
                    mime: file.mime.clone().unwrap_or_default(),
                    uri,
                    name: file.name.clone(),
                    path: None,
                    source,
                    directory: directory.map(str::to_string),
                });
            }
        }
        for content in &message.content {
            let Content::Tool(tool) = content else {
                continue;
            };
            for (index, output) in tool
                .state
                .content
                .as_deref()
                .unwrap_or_default()
                .iter()
                .enumerate()
            {
                let Some(uri) = output.uri.as_ref().filter(|u| {
                    // An emptied `data:` URI is a payload the store dropped (upstream tool_media).
                    (u.starts_with("data:") && !u.ends_with(',')) || media_hash(u).is_some()
                }) else {
                    continue;
                };
                let Some(kind) = media_kind(output.mime.as_deref(), output.name.as_deref()) else {
                    continue;
                };
                items.push(MediaItem {
                    id: format!("{}:tool:{}:{index}", message.id, tool.id),
                    kind,
                    mime: output.mime.clone().unwrap_or_default(),
                    uri: uri.clone(),
                    name: output.name.clone(),
                    path: None,
                    source: None,
                    directory: directory.map(str::to_string),
                });
            }
        }
        if let (Some(dir), Some(exists)) = (directory, exists) {
            items.extend(reply_media(message, dir, home, exists));
        }
        if let Some(item) = generated_item(message, directory, local) {
            items.push(item);
        }
    }
    items
}

/// The image of a finished image-generation notice (upstream `generated`): the saved file
/// named in the synthetic text, reachable when local or inside the session location.
fn generated_item(message: &Message, directory: Option<&str>, local: bool) -> Option<MediaItem> {
    let metadata = message.metadata.as_ref()?;
    if !matches!(
        metadata.get("source")?.as_str()?,
        "generate_image" | "experimental_image_generate"
    ) || metadata.get("state")?.as_str()? != "completed"
    {
        return None;
    }
    let file = saved_image(message.text_str())?;
    let flavor = Flavor::of(file);
    if !(file.starts_with('/') || (flavor == Flavor::Windows && !file.starts_with("\\\\"))) {
        return None;
    }
    if !local && directory.is_none_or(|dir| location_path(file, dir).is_none()) {
        return None;
    }
    Some(MediaItem {
        id: format!("{}:generated", message.id),
        kind: MediaKind::Image,
        mime: media_mime_of(file).unwrap_or("image/png").to_owned(),
        uri: if flavor == Flavor::Windows {
            // Upstream `file_url`: a Windows server path keeps its drive as `file:///C:/...`.
            let path = file.replace('\\', "/");
            let path = if path.starts_with('/') {
                path
            } else {
                format!("/{path}")
            };
            format!("file://{path}")
        } else {
            crate::util::paths::path_to_file_url(file)
        },
        name: Some(flavor.basename(file).to_owned()),
        path: None,
        source: None,
        directory: directory.map(str::to_string),
    })
}

/// `savedImage`: the file a generation notice names, before its trailing ` (size)` detail.
fn saved_image(text: &str) -> Option<&str> {
    let start = text.find("Saved image: ")? + "Saved image: ".len();
    let line = text[start..].split(['\r', '\n']).next()?;
    line.rmatch_indices(" (").find_map(|(open, _)| {
        let rest = &line[open + 2..];
        let close = rest.find(['(', ')'])?;
        (open > 0 && close > 0 && rest[close..].starts_with(").")).then_some(&line[..open])
    })
}

/// `locationPath`: a server file's path relative to `directory`, or `None` outside it.
fn location_path(file: &str, directory: &str) -> Option<String> {
    let flavor = Flavor::of(directory);
    if !flavor.is_absolute(file) {
        return None;
    }
    let dir = flavor.normalize(directory);
    let normalized = flavor.normalize(file);
    let rel = normalized.strip_prefix(&format!(
        "{}{}",
        dir.trim_end_matches(flavor.sep()),
        flavor.sep()
    ))?;
    if rel.is_empty() {
        return None;
    }
    Some(rel.replace(flavor.sep(), "/"))
}

// ---------------------------------------------------------------------------
// Reply-mentioned media (upstream `media/model.ts` `replyMedia`/`mentionedVideos`,
// cli-rs `media/model.rs`): the playable videos a finished reply's text parts name.
// ---------------------------------------------------------------------------

mod audio;
mod cache;
mod scan;
pub mod stills;

pub(super) use scan::Scan;

use audio::AudioDesired;
#[cfg(all(test, unix))]
use audio::play_audio;
pub use audio::{MediaAudio, MediaViewer};
use cache::frame_interval_at;
pub use cache::{MediaCache, MediaCell, is_missing_media, media_hash};

mod flavor;
mod mentions;
mod seek;
mod video;
mod viewer;

use flavor::Flavor;
use mentions::*;
pub use mentions::{mentioned_videos, reply_media};
pub use seek::{
    SeekThrottle, format_duration, poster_time, seek_bar_layout, seek_head, seek_time_at,
};
pub(in crate::app) use seek::{frame_interval, inline_frame_uri};
pub(in crate::app) use video::{decode_video_frame, pip_place, pip_size};
#[cfg(test)]
mod tests;
