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
                .name
                .as_deref()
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
    }
}

/// The dedupe key of `mediaPath`/`mediaFileKey` for a port item: the decoded file path
/// (Windows drive letter uppercased) when the URI is a `file:` URL, else the URI itself.
fn media_source_key(item: &MediaItem) -> String {
    if has_file_scheme(&item.uri)
        && let Some(path) = reply_file_url_path(&item.uri)
    {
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
                items.push(MediaItem {
                    id: format!("{}:file:{index}", message.id),
                    kind,
                    mime: file.mime.clone().unwrap_or_default(),
                    uri,
                    name: file.name.clone(),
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

/// Path flavor of a server directory: Windows for a drive (`C:/`, `C:\`) or UNC (`\\`) root.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Flavor {
    Posix,
    Windows,
}

impl Flavor {
    fn of(path: &str) -> Self {
        let bytes = path.as_bytes();
        let drive = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/');
        if drive || path.starts_with("\\\\") {
            Self::Windows
        } else {
            Self::Posix
        }
    }

    fn sep(self) -> char {
        match self {
            Self::Posix => '/',
            Self::Windows => '\\',
        }
    }

    fn is_sep(self, c: char) -> bool {
        c == '/' || (self == Self::Windows && c == '\\')
    }

    fn is_absolute(self, path: &str) -> bool {
        match self {
            Self::Posix => path.starts_with('/'),
            Self::Windows => {
                let bytes = path.as_bytes();
                matches!(bytes.first(), Some(b'/' | b'\\'))
                    || (bytes.len() >= 3
                        && bytes[0].is_ascii_alphabetic()
                        && bytes[1] == b':'
                        && matches!(bytes[2], b'/' | b'\\'))
            }
        }
    }

    fn basename(self, path: &str) -> &str {
        let path = match self {
            Self::Windows
                if path.len() >= 2
                    && path.as_bytes()[0].is_ascii_alphabetic()
                    && path.as_bytes()[1] == b':' =>
            {
                &path[2..]
            }
            _ => path,
        };
        path.trim_end_matches(|c| self.is_sep(c))
            .rsplit(|c| self.is_sep(c))
            .next()
            .unwrap_or_default()
    }

    fn segments(self, path: &str) -> Vec<&str> {
        path.split(|c| self.is_sep(c))
            .filter(|s| !s.is_empty())
            .collect()
    }

    /// `path.normalize` for absolute results: `.`/`..` fold, `..` above a root drops.
    fn normalize(self, path: &str) -> String {
        let absolute = self.is_absolute(path);
        let bytes = path.as_bytes();
        let unc = self == Self::Windows
            && bytes.len() >= 2
            && self.is_sep(bytes[0] as char)
            && self.is_sep(bytes[1] as char);
        let drive = self == Self::Windows
            && bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':';
        let root = if unc {
            // UNC root (`\\server\share\`): the leading double separator stays.
            "\\\\".to_string()
        } else if drive {
            path[..2].to_string()
        } else if absolute {
            self.sep().to_string()
        } else {
            String::new()
        };
        let mut out: Vec<&str> = Vec::new();
        for (index, seg) in self.segments(path).into_iter().enumerate() {
            // The drive letter is carried by the root, not repeated as a segment.
            if drive && index == 0 && seg.eq_ignore_ascii_case(&root) {
                continue;
            }
            match seg {
                "." => {}
                ".." => {
                    if out.last().is_some_and(|last| *last != "..") {
                        out.pop();
                    } else if !absolute {
                        out.push("..");
                    }
                }
                seg => out.push(seg),
            }
        }
        let mut result = root;
        if !result.is_empty() && !result.ends_with(self.sep()) {
            result.push(self.sep());
        }
        result.push_str(&out.join(&self.sep().to_string()));
        if result.is_empty() {
            result.push('.');
        }
        result
    }

    fn join(self, parts: &[&str]) -> String {
        let parts: Vec<&str> = parts
            .iter()
            .copied()
            .filter(|part| !part.is_empty())
            .collect();
        self.normalize(&parts.join(&self.sep().to_string()))
    }

    /// `path.resolve` over an absolute base (the session directory): a rooted path wins.
    fn resolve_from(self, base: &str, file: &str) -> String {
        if self.is_absolute(file) {
            // win32: a rooted path without a drive (`\tmp\x.mp4`) resolves onto
            // the base's drive (or UNC root); a drive/UNC path stands alone.
            if self == Self::Windows && !self.has_own_root(file) {
                let root = self.base_root(base);
                if !root.is_empty() {
                    return self.normalize(&format!("{root}{file}"));
                }
            }
            self.normalize(file)
        } else {
            self.normalize(&format!(
                "{}{}{}",
                base.trim_end_matches(|c| self.is_sep(c)),
                self.sep(),
                file
            ))
        }
    }

    /// Whether `path` carries its own root: a drive (`C:`) or a UNC prefix.
    fn has_own_root(self, path: &str) -> bool {
        let bytes = path.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return true;
        }
        self == Self::Windows
            && bytes.len() >= 2
            && self.is_sep(bytes[0] as char)
            && self.is_sep(bytes[1] as char)
    }

    /// The root of an absolute base: its drive (`C:`) or UNC `\\server\share`.
    fn base_root(self, base: &str) -> String {
        let bytes = base.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return base[..2].to_string();
        }
        if self == Self::Windows
            && bytes.len() >= 2
            && self.is_sep(bytes[0] as char)
            && self.is_sep(bytes[1] as char)
        {
            let segs = self.segments(base);
            if segs.len() >= 2 {
                return format!("\\\\{}{}{}", segs[0], self.sep(), segs[1]);
            }
            if let Some(server) = segs.first() {
                return format!("\\\\{server}");
            }
        }
        String::new()
    }
}

/// The video types `<video>` opens: MP4, MOV and M4V (upstream `PLAYABLE_EXTENSION` mimes).
const PLAYABLE_MIMES: [&str; 3] = ["video/mp4", "video/quicktime", "video/x-m4v"];

fn reply_media_mime(name: &str, flavor: Flavor) -> Option<&'static str> {
    let base = flavor.basename(name).to_ascii_lowercase();
    match base.rsplit_once('.') {
        Some((_, ext)) if !base.starts_with('.') || base[1..].contains('.') => match ext {
            "mp4" => Some("video/mp4"),
            "mov" => Some("video/quicktime"),
            "m4v" => Some("video/x-m4v"),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a line names a playable video extension anywhere, in any case.
fn names_video(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    [".mp4", ".mov", ".m4v"]
        .iter()
        .any(|ext| lower.contains(ext))
}

/// JavaScript's `\s` under the `u` flag.
fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
    ) || matches!(
        c,
        '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

fn word_char(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

fn delimiter(c: char) -> bool {
    js_space(c) || matches!(c, '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>')
}

fn mention_at(chars: &[char], at: usize) -> Option<(usize, Result<String, String>)> {
    let text = |from: usize, to: usize| chars[from..to].iter().collect::<String>();
    let line_end = |from: usize, stop: &dyn Fn(char) -> bool| {
        chars[from..]
            .iter()
            .position(|c| stop(*c) || *c == '\n')
            .map(|n| from + n)
    };
    let c = chars[at];
    if c == '`'
        && let Some(close) = line_end(at + 1, &|c| c == '`')
            .filter(|close| chars.get(*close) == Some(&'`') && *close > at + 1)
    {
        return Some((close + 1, Ok(text(at + 1, close))));
    }
    for quote in ['"', '\''] {
        if c == quote && (at == 0 || !word_char(chars[at - 1])) {
            let close = line_end(at + 1, &|c| c == quote)
                .filter(|close| chars.get(*close) == Some(&quote) && *close > at + 1);
            if let Some(close) =
                close.filter(|close| chars.get(close + 1).is_none_or(|next| !word_char(*next)))
            {
                return Some((close + 1, Ok(text(at + 1, close))));
            }
        }
    }
    if c == '['
        && let Some(close) = line_end(at + 1, &|c| c == '[' || c == ']')
            .filter(|close| chars.get(*close) == Some(&']'))
        && chars.get(close + 1) == Some(&'(')
        && let Some((end, target, angle)) = link_target(chars, close + 2)
    {
        let target = if angle {
            target
        } else {
            strip_title(&target).to_owned()
        };
        return Some((end, Err(target)));
    }
    word_at(chars, at).map(|(end, word)| (end, Ok(word)))
}

fn link_target(chars: &[char], from: usize) -> Option<(usize, String, bool)> {
    if chars.get(from) == Some(&'<') {
        let close = chars[from + 1..]
            .iter()
            .position(|c| matches!(c, '<' | '>' | '\n'))
            .map(|n| from + 1 + n);
        if let Some(close) =
            close.filter(|close| chars.get(*close) == Some(&'>') && *close > from + 1)
            && chars.get(close + 1) == Some(&')')
        {
            return Some((close + 2, chars[from + 1..close].iter().collect(), true));
        }
    }
    let mut index = from;
    loop {
        match chars.get(index)? {
            ')' => return Some((index + 1, chars[from..index].iter().collect(), false)),
            '\n' => return None,
            '(' => {
                let close = chars[index + 1..]
                    .iter()
                    .position(|c| matches!(c, '(' | ')' | '\n'))
                    .map(|n| index + 1 + n)?;
                if chars[close] != ')' {
                    return None;
                }
                index = close + 1;
            }
            _ => index += 1,
        }
    }
}

fn word_at(chars: &[char], at: usize) -> Option<(usize, String)> {
    let body = |start: usize| -> Option<usize> {
        let mut index = start;
        loop {
            match chars.get(index) {
                Some(c) if !delimiter(*c) => index += 1,
                Some('(') => {
                    let close = chars[index + 1..]
                        .iter()
                        .position(|c| delimiter(*c))
                        .map(|n| index + 1 + n);
                    match close {
                        Some(close) if chars[close] == ')' => index = close + 1,
                        _ => break,
                    }
                }
                _ => break,
            }
        }
        (index > start).then_some(index)
    };
    let (start, end) = match (chars[at] == '(').then(|| body(at + 1)).flatten() {
        Some(end) => (at + 1, end),
        None => (at, body(at)?),
    };
    let word = chars[start..end].iter().collect();
    let end = if chars.get(end) == Some(&')') {
        end + 1
    } else {
        end
    };
    Some((end, word))
}

fn mentions(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut found = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let Some((end, mention)) = mention_at(&chars, at) else {
            at += 1;
            continue;
        };
        at = end.max(at + 1);
        match mention {
            Err(target) => {
                let target = target.trim_matches(js_space).to_owned();
                let file = target
                    .get(..5)
                    .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"));
                found.push(if file {
                    target
                } else {
                    percent_decode(&target).unwrap_or(target)
                });
            }
            Ok(span) => {
                let span = span.trim_matches(js_space).to_owned();
                if !span.chars().any(js_space) {
                    found.push(word(&span));
                    continue;
                }
                let words: Vec<char> = span.chars().collect();
                let mut parts = vec![span.clone()];
                let mut index = 0;
                while index < words.len() {
                    match word_at(&words, index) {
                        Some((end, part)) => {
                            parts.push(word(&part));
                            index = end.max(index + 1);
                        }
                        None => index += 1,
                    }
                }
                found.extend(parts);
            }
        }
    }
    found
}

fn strip_title(target: &str) -> &str {
    let Some(rest) = target.strip_suffix('"') else {
        return target;
    };
    let Some(open) = rest.rfind('"') else {
        return target;
    };
    let before = &rest[..open];
    match before.chars().last() {
        Some(c) if js_space(c) && !rest[open + 1..].contains('\n') => {
            &before[..before.len() - c.len_utf8()]
        }
        _ => target,
    }
}

fn word(text: &str) -> String {
    const PUNCTUATION: &[char] = &[
        '.', ',', ';', ':', '!', '?', '。', '、', '，', '．', '；', '：', '！', '？', '…',
    ];
    let bare = text.trim_end_matches(PUNCTUATION);
    let bare = bare.trim_end_matches('*');
    let stars = bare.len() - bare.trim_start_matches('*').len();
    let bare = match bare[stars..].chars().next() {
        Some(next) if stars > 0 && !matches!(next, '*' | '/' | '.' | '\\') => &bare[stars..],
        _ => bare,
    };
    let key = bare
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .count();
    if key > 0 && bare[key..].starts_with('=') {
        bare[key + 1..].to_owned()
    } else {
        bare.to_owned()
    }
}

fn has_file_scheme(uri: &str) -> bool {
    uri.get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"))
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = text.get(index + 1..index + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// A local `file:` URL's path, without a fragment or another host (upstream `fileURLPath`).
fn reply_file_url_path(mention: &str) -> Option<String> {
    if !has_file_scheme(mention) {
        return None;
    }
    let rest = &mention[5..];
    let (rest, fragment) = match rest.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (rest, None),
    };
    if fragment.is_some_and(|fragment| !fragment.is_empty()) {
        return None;
    }
    let path = if let Some(after_slashes) = rest.strip_prefix("//") {
        // `file://host/path`: only an empty host (file:///path) names a local file here.
        match after_slashes.find('/') {
            Some(0) => after_slashes,
            _ => return None,
        }
    } else {
        rest
    };
    // WHATWG URL parsing treats backslash as a path separator for special
    // schemes (`file:` included) before the pathname is percent-decoded.
    let path = percent_decode(&path.replace('\\', "/"))?;
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 4
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && bytes[3] == b'/';
    Some(if drive { path[1..].to_owned() } else { path })
}

fn mention_path(mention: &str, flavor: Flavor, home: Option<&str>) -> Option<String> {
    if mention.contains(['*', '?']) {
        return None;
    }
    let file = if has_file_scheme(mention) {
        reply_file_url_path(mention)?
    } else {
        mention.to_owned()
    };
    let bytes = file.as_bytes();
    if file.is_empty()
        || (bytes.len() >= 2
            && matches!(bytes[0], b'\\' | b'/')
            && matches!(bytes[1], b'\\' | b'/'))
    {
        return None;
    }
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
    {
        return (flavor == Flavor::Windows).then_some(file);
    }
    let scheme = bytes
        .iter()
        .position(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-')));
    if bytes[0].is_ascii_alphabetic() && scheme.is_some_and(|end| end > 0 && bytes[end] == b':') {
        return None;
    }
    if bytes.len() >= 2 && bytes[0] == b'~' && matches!(bytes[1], b'\\' | b'/') {
        return home.map(|home| flavor.join(&[home, &file[2..]]));
    }
    Some(file)
}

/// The playable videos `text` names, deduplicated with the first mention first, resolved
/// against `directory` (upstream `mentionedVideos`).
pub fn mentioned_videos(
    text: &str,
    directory: &str,
    home: Option<&str>,
) -> Vec<(String, &'static str)> {
    let flavor = Flavor::of(directory);
    let mut files: Vec<String> = Vec::new();
    for line in text.split('\n').filter(|line| names_video(line)) {
        for mention in mentions(line) {
            if let Some(file) = mention_path(&mention, flavor, home) {
                let file = flavor.resolve_from(directory, &file);
                if !files.contains(&file) {
                    files.push(file);
                }
            }
        }
    }
    files
        .into_iter()
        .filter_map(|file| {
            let mime =
                reply_media_mime(&file, flavor).filter(|mime| PLAYABLE_MIMES.contains(mime))?;
            (!file.starts_with("\\\\")).then_some((file, mime))
        })
        .collect()
}

/// The existing videos a finished reply's text parts name, each file once at its first
/// mention, with ids `<message>:text:<part>:<mention>` (upstream `replyMedia`).
/// `exists` answers for a resolved server path (the caller owns listing/check state).
pub fn reply_media(
    message: &Message,
    directory: &str,
    home: Option<&str>,
    exists: &dyn Fn(&str) -> bool,
) -> Vec<MediaItem> {
    if message.kind != "assistant" || message.time.completed.is_none() {
        return Vec::new();
    }
    let flavor = Flavor::of(directory);
    let mut named = std::collections::HashSet::new();
    let mut items = Vec::new();
    for (part, content) in message.content.iter().enumerate() {
        let Content::Text { text, .. } = content else {
            continue;
        };
        for (index, (file, mime)) in mentioned_videos(text, directory, home)
            .into_iter()
            .enumerate()
        {
            if !named.insert(file.clone()) || !exists(&file) {
                continue;
            }
            items.push(MediaItem {
                id: format!("{}:text:{part}:{index}", message.id),
                kind: MediaKind::Video,
                mime: mime.to_owned(),
                uri: crate::util::paths::path_to_file_url(&file),
                name: Some(flavor.basename(&file).to_owned()),
                directory: Some(directory.to_string()),
            });
        }
    }
    items
}

mod audio;
mod cache;
mod scan;
pub mod stills;

pub(super) use scan::Scan;

use audio::AudioDesired;
#[cfg(test)]
use audio::play_audio;
pub use audio::{MediaAudio, MediaViewer};
use cache::frame_interval_at;
pub use cache::{MediaCache, MediaCell, is_missing_media, media_hash};

impl App {
    pub(super) fn reconcile_media_audio(&mut self) {
        let viewer = self
            .dialogs
            .last()
            .and_then(|dialog| match &dialog.body {
                crate::ui::dialog::Body::Media(viewer) => Some(viewer.as_ref()),
                _ => None,
            })
            .or(self.pip_media.as_ref());
        let desired = viewer.and_then(|viewer| {
            let item = viewer.items.get(viewer.index)?;
            (item.kind == MediaKind::Video && viewer.playing).then(|| AudioDesired {
                uri: item.uri.clone(),
                directory: item.directory.clone(),
                prefer_server: !self.opts.local_server,
                position_ms: viewer.position_ms,
                volume: viewer.volume,
                muted: viewer.muted,
                looping: viewer.looping,
            })
        });
        self.media_audio
            .reconcile(desired, self.client.clone(), self.media.clone());
        if self.media_audio.take_error() {
            self.toast(Toast::new(
                "warning",
                "Audio playback unavailable (ffplay or media source unavailable)",
            ));
        }
    }

    /// Queue a fresh viewer frame when the current item is a video. The extracted PNG is decoded by the
    /// regular graphics store and rendered by Kitty/Sixel/Unicode exactly like an image attachment.
    pub fn prepare_media_frame(&mut self) {
        let viewer = match self.dialogs.last_mut().and_then(|d| match &mut d.body {
            crate::ui::dialog::Body::Media(v) => Some(v),
            _ => None,
        }) {
            Some(v) => v,
            None => match self.pip_media.as_mut() {
                Some(v) => v,
                None => return,
            },
        };
        let Some(item) = viewer.items.get(viewer.index) else {
            return;
        };
        if item.kind == MediaKind::Image {
            let uri = item.uri.clone();
            let _ = self.images.get(&uri);
            return;
        }
        if self.video_unavailable.contains(&item.uri) {
            return;
        }
        if item.kind != MediaKind::Video || viewer.frame_loading || viewer.frame_uri.is_some() {
            return;
        }
        let key = format!("video-frame:{}:{}", item.id, viewer.position_ms);
        viewer.frame_uri = Some(key.clone());
        viewer.frame_loading = true;
        let (uri, at, directory, prefer_server, client, cache, probe) = (
            item.uri.clone(),
            viewer.position_ms,
            item.directory.clone(),
            !self.opts.local_server,
            self.client.clone(),
            self.media.clone(),
            viewer.duration_ms.is_none(),
        );
        let unavailable_source = uri.clone();
        self.spawn(
            async move {
                decode_video_frame(uri, at, directory, prefer_server, client, cache, probe).await
            },
            move |app, result| {
                app.images
                    .resolve(&key, result.as_ref().ok().map(|frame| frame.png.as_slice()));
                let duration_ms = result.as_ref().ok().and_then(|frame| frame.duration_ms);
                if result.is_err() && app.video_unavailable.insert(unavailable_source) {
                    app.toast(Toast::new(
                        "warning",
                        "Video playback unavailable (ffmpeg is required)",
                    ));
                }
                if let Some(crate::ui::dialog::Body::Media(viewer)) =
                    app.dialogs.last_mut().map(|d| &mut d.body)
                    && viewer.frame_loading
                    && viewer
                        .frame_uri
                        .as_deref()
                        .is_none_or(|current| current == key)
                {
                    viewer.frame_loading = false;
                    viewer.duration_ms = duration_ms.or(viewer.duration_ms);
                }
                if let Some(viewer) = app.pip_media.as_mut()
                    && viewer.frame_loading
                    && viewer
                        .frame_uri
                        .as_deref()
                        .is_none_or(|current| current == key)
                {
                    viewer.frame_loading = false;
                    viewer.duration_ms = duration_ms.or(viewer.duration_ms);
                }
                app.dirty = true;
            },
        );
    }

    /// Draw the current viewer/PiP video frame within a bounded terminal viewport.
    pub fn draw_media_frame(
        &mut self,
        buf: &mut ratatui::buffer::Buffer,
        area: ratatui::layout::Rect,
        pip: bool,
    ) {
        let viewer = if pip {
            self.pip_media.as_ref()
        } else {
            self.dialogs.last().and_then(|d| match &d.body {
                crate::ui::dialog::Body::Media(v) => Some(v.as_ref()),
                _ => None,
            })
        };
        let Some(viewer) = viewer else { return };
        let rect = if pip {
            // Upstream PiP geometry (cli-rs media/pip.rs `size`/`place`): a third of the
            // width within 24..48 cells, video rows from the aspect, +2 chrome rows.
            let aspect = viewer
                .items
                .get(viewer.index)
                .and_then(|item| match item.kind {
                    MediaKind::Video => self.images.ready(&item.uri).or_else(|| {
                        viewer
                            .frame_uri
                            .as_deref()
                            .and_then(|k| self.images.ready(k))
                    }),
                    MediaKind::Image => None,
                })
                .filter(|frame| frame.height > 0)
                .map_or(16.0 / 9.0, |frame| frame.width as f64 / frame.height as f64);
            let (px, py) = self.gfx.cell_pixels();
            let cell_aspect = if px > 0 { py as f64 / px as f64 } else { 2.0 };
            let (w, rows) = pip_size((area.width, area.height), aspect, cell_aspect);
            let default = pip_place((area.width, area.height), (w, rows), None);
            let moved = (viewer.pip_x != 0 || viewer.pip_y != 0).then_some((
                default.0 as i32 + i32::from(viewer.pip_x),
                default.1 as i32 + i32::from(viewer.pip_y),
            ));
            let (left, top) = pip_place((area.width, area.height), (w, rows), moved);
            ratatui::layout::Rect::new(
                area.x + left,
                area.y + top,
                w,
                rows.saturating_add(2).min(area.height),
            )
        } else {
            ratatui::layout::Rect::new(
                area.x + 4,
                area.y + 5,
                area.width.saturating_sub(8),
                area.height.saturating_sub(12),
            )
        };
        if pip && !rect.is_empty() {
            self.pip_rect = Some(rect);
        }
        let item = viewer.items.get(viewer.index);
        let key = item.and_then(|item| match item.kind {
            MediaKind::Image => Some(item.uri.as_str()),
            MediaKind::Video => viewer.frame_uri.as_deref(),
        });
        let Some(frame) = key.and_then(|k| self.images.ready(k)) else {
            if let Some(item) = item.filter(|item| item.kind == MediaKind::Video) {
                let label = if self.video_unavailable.contains(&item.uri) {
                    "Video unavailable (ffmpeg required)"
                } else if viewer.frame_loading {
                    "Decoding video frame…"
                } else {
                    "Video frame unavailable"
                };
                let x = area.x + area.width.saturating_sub(label.len() as u16) / 2;
                let y = area.y + area.height / 2;
                buf.set_string(
                    x,
                    y,
                    label,
                    ratatui::style::Style::default().fg(ratatui::style::Color::White),
                );
            }
            return;
        };
        if !rect.is_empty() {
            let zoom = viewer.zoom.max(1) as u32;
            let crop_w = (frame.width / zoom).max(1);
            let crop_h = (frame.height / zoom).max(1);
            let sx = ((frame.width - crop_w) / 2)
                .saturating_add_signed(viewer.pan_x as i32)
                .min(frame.width - crop_w);
            let sy = ((frame.height - crop_h) / 2)
                .saturating_add_signed(viewer.pan_y as i32)
                .min(frame.height - crop_h);
            let crop = frame.extract(sx, sy, crop_w, crop_h);
            let fit = match viewer.view_mode {
                MediaViewMode::Fit => crate::graphics::Fit::Fit,
                MediaViewMode::Fill => crate::graphics::Fit::Cover,
                MediaViewMode::Actual => crate::graphics::Fit::Fit,
            };
            // PiP: title row on top, video stage below it, transport row at the bottom.
            let stage_rect = if pip {
                ratatui::layout::Rect::new(
                    rect.x,
                    rect.y + 1,
                    rect.width,
                    rect.height.saturating_sub(2),
                )
            } else {
                rect
            };
            if viewer.view_mode == MediaViewMode::Actual {
                let (px, py) = self.gfx.cell_pixels();
                let natural_w = (crop.width.div_ceil(px))
                    .min(stage_rect.width as u32)
                    .max(1) as u16;
                let natural_h = (crop.height.div_ceil(py))
                    .min(stage_rect.height as u32)
                    .max(1) as u16;
                let stage = ratatui::layout::Rect::new(
                    stage_rect.x + stage_rect.width.saturating_sub(natural_w) / 2,
                    stage_rect.y + stage_rect.height.saturating_sub(natural_h) / 2,
                    natural_w,
                    natural_h,
                );
                self.gfx.draw(buf, &Arc::new(crop), stage, fit, rect);
            } else {
                self.gfx.draw(buf, &Arc::new(crop), stage_rect, fit, rect);
            }
        }
        if pip && !rect.is_empty() {
            // Title row (upstream PiP): grip, name, expand ⤢, close ✕ — controls record
            // their cells for mouse clicks and never start a drag.
            let (base_fg, muted_fg, name) = {
                let t = self.theme();
                (
                    t.text.base,
                    t.text.muted,
                    viewer
                        .items
                        .get(viewer.index)
                        .and_then(|item| item.name.as_deref())
                        .unwrap_or("Unnamed media")
                        .to_string(),
                )
            };
            let close_x = rect.right().saturating_sub(2);
            let expand_x = close_x.saturating_sub(2);
            self.pip_expand_rect = Some(ratatui::layout::Rect::new(expand_x, rect.y, 1, 1));
            self.pip_close_rect = Some(ratatui::layout::Rect::new(close_x, rect.y, 1, 1));
            let title_style = ratatui::style::Style::default().fg(base_fg.tui());
            buf.set_string(
                rect.x + 1,
                rect.y,
                "⠿",
                ratatui::style::Style::default().fg(muted_fg.tui()),
            );
            let name_avail = expand_x.saturating_sub(rect.x + 3) as usize;
            if name_avail > 0 {
                let shown: String = name.chars().take(name_avail).collect();
                buf.set_string(rect.x + 3, rect.y, shown, title_style);
            }
            buf.set_string(expand_x, rect.y, "⤢", title_style);
            buf.set_string(close_x, rect.y, "✕", title_style);

            let label = if viewer.playing { "▶" } else { "Ⅱ" };
            let text =
                format!("{label} · /media.pip.toggle · /media.pip.expand · /media.pip.close");
            let x = rect.right().saturating_sub(text.chars().count() as u16);
            let y = rect.bottom().saturating_sub(1);
            buf.set_string(
                x,
                y,
                text,
                ratatui::style::Style::default().fg(ratatui::style::Color::White),
            );
        }
    }
}

/// Extract one PNG frame through the terminal graphics image path used for normal attachments.
pub(super) struct DecodedVideoFrame {
    pub png: Vec<u8>,
    pub duration_ms: Option<u64>,
}

pub(super) async fn decode_video_frame(
    uri: String,
    position_ms: u64,
    directory: Option<String>,
    prefer_server: bool,
    client: Client,
    media: Arc<MediaCache>,
    probe: bool,
) -> anyhow::Result<DecodedVideoFrame> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    use tokio::process::Command;
    let source = if media_hash(&uri).is_some() {
        Some(media.read(&client, &uri).await?.as_ref().clone())
    } else {
        None
    };
    let (input, bytes) = match crate::graphics::decode::source_of(&uri) {
        crate::graphics::decode::Source::File(path) => {
            if path.exists() && !prefer_server {
                (path.to_string_lossy().to_string(), source)
            } else {
                let bytes = client
                    .fs_read(&path.to_string_lossy(), directory.as_deref())
                    .await?;
                ("pipe:0".to_string(), Some(bytes))
            }
        }
        crate::graphics::decode::Source::Bytes(bytes) => ("pipe:0".to_string(), Some(bytes)),
        crate::graphics::decode::Source::Media(_) => ("pipe:0".to_string(), source),
        crate::graphics::decode::Source::Remote(url) => {
            let response = reqwest::get(url).await?.error_for_status()?;
            ("pipe:0".to_string(), Some(response.bytes().await?.to_vec()))
        }
        crate::graphics::decode::Source::Invalid => anyhow::bail!("Unsupported video source"),
    };
    let duration_ms = if probe {
        probe_video_duration(&input, bytes.as_deref()).await
    } else {
        None
    };
    let mut command = Command::new("ffmpeg");
    command
        .args(["-hide_banner", "-loglevel", "error", "-ss"])
        .arg(format!("{:.3}", position_ms as f64 / 1000.0))
        .args([
            "-i",
            &input,
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if input == "pipe:0" {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command.spawn()?;
    if let Some(bytes) = bytes
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin.write_all(&bytes).await?;
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(3), child.wait_with_output())
        .await
        .map_err(|_| anyhow::anyhow!("ffmpeg frame extraction timed out"))??;
    if !output.status.success() || output.stdout.is_empty() {
        anyhow::bail!("ffmpeg could not decode a frame");
    }
    Ok(DecodedVideoFrame {
        png: output.stdout,
        duration_ms,
    })
}

async fn probe_video_duration(input: &str, bytes: Option<&[u8]>) -> Option<u64> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    use tokio::process::Command;
    let mut command = Command::new("ffprobe");
    command
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            input,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if input == "pipe:0" {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command.spawn().ok()?;
    if let (Some(bytes), Some(mut stdin)) = (bytes, child.stdin.take())
        && stdin.write_all(bytes).await.is_err()
    {
        return None;
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(2), child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let seconds = std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse::<f64>()
        .ok()?;
    (seconds.is_finite() && seconds >= 0.0).then_some((seconds * 1000.0).round() as u64)
}

/// The PiP's width and video rows for a screen and a video's aspect: a third of the width
/// within 24 to 48 cells (upstream cli-rs `media::pip::size`, mirrored verbatim).
pub(super) fn pip_size(screen: (u16, u16), aspect: f64, cell_aspect: f64) -> (u16, u16) {
    let width = screen
        .0
        .min(24)
        .max(((f64::from(screen.0) / 3.0).round() as u16).min(48));
    let rows = (f64::from(width) / (aspect * cell_aspect))
        .round()
        .min(f64::from(screen.1 / 2))
        .max(2.0);
    (width, rows as u16)
}

/// The PiP's place: until dragged, at the right above the prompt; always inside the screen
/// (upstream cli-rs `media::pip::place`, mirrored verbatim; `size` is the video rows only,
/// and the bottom clamp reserves the 2 chrome rows below the stage).
pub(super) fn pip_place(
    screen: (u16, u16),
    size: (u16, u16),
    moved: Option<(i32, i32)>,
) -> (u16, u16) {
    let (width, height) = (i32::from(screen.0), i32::from(screen.1));
    let (pip, video) = (i32::from(size.0), i32::from(size.1));
    let (left, top) = moved.unwrap_or((width - pip - 2, height - video - 10));
    let left = left.min(width - pip).max(0);
    let top = top.min(height - video - 2).max(0);
    (left as u16, top as u16)
}

/// The time a click at `column` of a seek bar `width` cells wide seeks to: the first
/// column is the start, the last the end (upstream cli-rs `media::seek::time_at`).
pub fn seek_time_at(column: u16, width: u16, duration: f64) -> f64 {
    if width > 1 {
        f64::from(column.min(width - 1)) / f64::from(width - 1) * duration
    } else {
        0.0
    }
}

/// The playhead's column for `time` (upstream cli-rs `media::seek::head`).
pub fn seek_head(time: f64, width: u16, duration: f64) -> u16 {
    if duration > 0.0 && width > 0 {
        ((time.clamp(0.0, duration) / duration) * f64::from(width - 1)).round() as u16
    } else {
        0
    }
}

/// `posterTime` (upstream cli-rs `media::tile`): where a video's poster frame is taken.
pub fn poster_time(duration: f64) -> f64 {
    if duration < 3.0 {
        0.0
    } else {
        (duration * 0.1).min(30.0)
    }
}

/// `format_duration` (upstream cli-rs `media::tile`): `m:ss`, or `h:mm:ss` at an hour+.
pub fn format_duration(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    let clock = format!("{}:{:02}", (total / 60) % 60, total % 60);
    if total >= 3600 {
        format!("{}:{clock:0>5}", total / 3600)
    } else {
        clock
    }
}

/// Bar geometry for the viewer seek row: `(offset of the bar from the line start, bar width)`.
/// `wu` is the dialog usable width; the row is inset left and right with elapsed/total clocks.
pub fn seek_bar_layout(wu: usize, elapsed: &str, total: &str) -> Option<(usize, u16)> {
    let inset = crate::ui::dialog::DIALOG_INSET;
    let reserved = inset * 2 + elapsed.chars().count() + total.chars().count() + 2;
    let bar = wu.saturating_sub(reserved);
    if bar < 4 {
        return None;
    }
    Some((inset + elapsed.chars().count() + 1, bar as u16))
}

/// Minimum spacing between applied seeks while scrubbing (upstream `SEEK_INTERVAL`).
const SEEK_INTERVAL: std::time::Duration = std::time::Duration::from_millis(120);

/// Scrub seek throttle (upstream cli-rs `media::seek::Throttle`, in millisecond domain):
/// applies the latest pushed time at most once per interval (120 ms, or twice the last
/// apply's duration upstream — port applies are O(1) state sets, so the interval floor
/// governs), never applies the same time twice in a row, and always lands the last push
/// once its scheduled time arrives. `push`/`flush`/`take_due` return the time to apply now.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SeekThrottle {
    pending: Option<u64>,
    last: Option<u64>,
    next: Option<std::time::Instant>,
    due: Option<std::time::Instant>,
    rest: std::time::Duration,
}

impl SeekThrottle {
    pub fn new(rest: std::time::Duration) -> Self {
        Self {
            pending: None,
            last: None,
            next: None,
            due: None,
            rest,
        }
    }

    pub fn pending(&self) -> Option<u64> {
        self.pending
    }

    pub fn last(&self) -> Option<u64> {
        self.last
    }

    /// When the pending seek is scheduled to apply, if a timer is outstanding.
    pub fn due(&self) -> Option<std::time::Instant> {
        self.due
    }

    pub fn push(&mut self, time_ms: u64, now: std::time::Instant) -> Option<u64> {
        self.pending = Some(time_ms);
        // Without a rest, a scheduled call keeps its time; with one, each push restarts the wait.
        if self.due.is_some() && self.rest.is_zero() {
            return None;
        }
        self.due = None;
        let wait = self
            .next
            .map_or(std::time::Duration::ZERO, |next| {
                next.saturating_duration_since(now)
            })
            .max(self.rest);
        if wait.is_zero() {
            return self.flush(time_ms, now);
        }
        self.due = Some(now + wait);
        None
    }

    /// Timer fired: apply the pending seek if it is due.
    pub fn take_due(&mut self, now: std::time::Instant) -> Option<u64> {
        let due = self.due?;
        if now < due {
            return None;
        }
        self.due = None;
        let time = self.pending?;
        self.flush(time, now)
    }

    /// Applies `time_ms` now, dropping any pending seek; `None` when it repeats the last apply.
    pub fn flush(&mut self, time_ms: u64, now: std::time::Instant) -> Option<u64> {
        self.cancel();
        if self.last == Some(time_ms) {
            return None;
        }
        self.last = Some(time_ms);
        self.next = Some(now + SEEK_INTERVAL);
        Some(time_ms)
    }

    pub fn cancel(&mut self) {
        self.due = None;
        self.pending = None;
    }

    /// Forgets the last time, once something else may have moved the player.
    pub fn reset(&mut self) {
        self.last = None;
    }
}

pub(super) fn inline_frame_uri(uri: &str, frame: u64) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    uri.hash(&mut hasher);
    format!("video-tile-frame:{:016x}:{frame}", hasher.finish())
}

/// Configurable terminal playback cap (default 12 fps; bounded to avoid flooding the renderer/process table).
pub(super) fn frame_interval() -> std::time::Duration {
    let fps = std::env::var("OPENCODE_TUI_VIDEO_FPS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(12)
        .clamp(1, 15);
    frame_interval_at(fps)
}

#[cfg(test)]
mod tests;
