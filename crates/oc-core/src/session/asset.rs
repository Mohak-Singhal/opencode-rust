//! Session asset extraction and listing (`core/src/session/asset.ts`).
//!
//! Lists images, videos, audio files, and documents shown in a session's transcript:
//! - user attachments (`file:<idx>`, `attachment:<idx>`)
//! - completed tool file content (`tool:<callID>:<idx>`)
//! - documents/media read by the `read` tool (`read:<callID>`, nested `read:<callID>:<idx>`)
//! - generated media (`generated:<idx>`)
//! - files named in finished assistant replies that exist on disk (`text:<part>:<idx>`)
//! - media/documents written by the `write` tool (`written:<callID>`, nested `written:<callID>:<idx>`)
//!
//! Plain text, Markdown, and code files are excluded. Messages at or after a staged revert
//! are omitted.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};

use oc_schema::message::{AssistantContent, Message, ToolState};
use oc_schema::types::{AttachmentSource, SessionInfo, ToolContent};
use oc_storage::Database;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AssetType {
    Image,
    Video,
    Audio,
    Document,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AssetSource {
    User,
    Tool,
    Generated,
    Reply,
    Written,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AssetOrder {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssetSize {
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssetRecord {
    pub seq: i64,
    pub position: usize,
    pub id: String,
    pub session_id: String,
    pub message_id: String,
    pub call_id: Option<String>,
    pub source: AssetSource,
    pub kind: AssetType,
    pub mime: String,
    pub name: Option<String>,
    pub key: String,
    pub blob_id: Option<String>,
    pub path: Option<String>,
    pub environment_id: Option<String>,
    pub bytes: Option<u64>,
    pub size: Option<AssetSize>,
    pub duration_ms: Option<u64>,
    pub text: Option<String>,
    pub created: u64,
    pub updated: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AssetCounts {
    pub image: usize,
    pub video: usize,
    pub audio: usize,
    pub document: usize,
}

#[derive(Debug, Clone, Default)]
pub struct ListQuery {
    pub types: Option<Vec<AssetType>>,
    pub order: AssetOrder,
    pub counts: bool,
    pub source: Option<AssetSource>,
    pub message_id: Option<String>,
    pub distinct: bool,
    pub limit: usize,
    pub cursor: Option<(i64, usize)>,
}

#[derive(Debug, Clone)]
pub struct ListResult {
    pub data: Vec<AssetRecord>,
    pub next_cursor: Option<String>,
    pub counts: Option<AssetCounts>,
}

#[derive(Debug, thiserror::Error)]
pub enum AssetError {
    #[error("Invalid cursor: {0}")]
    InvalidCursor(String),
    #[error("Invalid limit: {0}")]
    InvalidLimit(String),
    #[error("{0}")]
    Other(#[from] anyhow::Error),
}

pub fn parse_cursor(raw: &str) -> Result<(i64, usize), AssetError> {
    let Some((seq_s, pos_s)) = raw.split_once('.') else {
        return Err(AssetError::InvalidCursor(raw.to_string()));
    };
    let seq = seq_s
        .parse::<i64>()
        .map_err(|_| AssetError::InvalidCursor(raw.to_string()))?;
    let pos = pos_s
        .parse::<usize>()
        .map_err(|_| AssetError::InvalidCursor(raw.to_string()))?;
    if seq < 0 {
        return Err(AssetError::InvalidCursor(raw.to_string()));
    }
    Ok((seq, pos))
}

pub fn parse_limit(raw: Option<&str>) -> Result<usize, AssetError> {
    let Some(s) = raw else {
        return Ok(100);
    };
    let n = s
        .trim()
        .parse::<usize>()
        .map_err(|_| AssetError::InvalidLimit(s.to_string()))?;
    if n == 0 || n > 1000 {
        return Err(AssetError::InvalidLimit(s.to_string()));
    }
    Ok(n)
}

/// Classify a MIME type into a SessionAsset type, returning `None` for plain text / code.
pub fn classify_mime(mime: &str) -> Option<AssetType> {
    let base = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    if base.starts_with("image/") {
        return Some(AssetType::Image);
    }
    if base.starts_with("video/") {
        return Some(AssetType::Video);
    }
    if base.starts_with("audio/") {
        return Some(AssetType::Audio);
    }
    match base.as_str() {
        "application/pdf"
        | "application/msword"
        | "application/vnd.ms-excel"
        | "application/vnd.ms-powerpoint"
        | "application/rtf"
        | "text/rtf"
        | "application/epub+zip"
        | "text/csv" => Some(AssetType::Document),
        s if s.starts_with("application/vnd.openxmlformats-officedocument.")
            || s.starts_with("application/vnd.oasis.opendocument.") =>
        {
            Some(AssetType::Document)
        }
        _ => None,
    }
}

/// Infer MIME type from file extension for supported asset types only.
pub fn mime_from_path(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        // Images
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        "avif" => Some("image/avif"),
        "bmp" => Some("image/bmp"),
        "ico" => Some("image/x-icon"),
        "heic" => Some("image/heic"),
        "heif" => Some("image/heif"),
        "tif" | "tiff" => Some("image/tiff"),
        // Video
        "mp4" | "m4v" => Some("video/mp4"),
        "webm" => Some("video/webm"),
        "mov" => Some("video/quicktime"),
        "mkv" => Some("video/x-matroska"),
        "avi" => Some("video/x-msvideo"),
        // Audio
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        "ogg" | "oga" => Some("audio/ogg"),
        "flac" => Some("audio/flac"),
        "aac" => Some("audio/aac"),
        "m4a" => Some("audio/mp4"),
        "opus" => Some("audio/opus"),
        // Documents (excluding plain text / markdown / code)
        "pdf" => Some("application/pdf"),
        "doc" => Some("application/msword"),
        "docx" => Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        "xls" => Some("application/vnd.ms-excel"),
        "xlsx" => Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        "ppt" => Some("application/vnd.ms-powerpoint"),
        "pptx" => Some("application/vnd.openxmlformats-officedocument.presentationml.presentation"),
        "odt" => Some("application/vnd.oasis.opendocument.text"),
        "ods" => Some("application/vnd.oasis.opendocument.spreadsheet"),
        "odp" => Some("application/vnd.oasis.opendocument.presentation"),
        "rtf" => Some("application/rtf"),
        "epub" => Some("application/epub+zip"),
        "csv" => Some("text/csv"),
        _ => None,
    }
}

fn is_unc_or_network_path(raw: &str) -> bool {
    raw.starts_with("//") || raw.starts_with("\\\\")
}

/// Safely resolve a file path against a session directory.
/// Rejects UNC/network paths and NUL bytes.
fn resolve_local_path(raw: &str, base_dir: &Path) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || is_unc_or_network_path(trimmed) {
        return None;
    }
    let stripped = if let Some(rest) = trimmed.strip_prefix("file://") {
        let decoded = percent_encoding::percent_decode_str(rest).decode_utf8_lossy();
        let s = decoded.as_ref();
        if s.starts_with("//") || !s.starts_with('/') {
            return None;
        }
        s.to_string()
    } else if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("data:")
        || trimmed.starts_with("blob:")
    {
        return None;
    } else {
        trimmed.to_string()
    };

    let candidate = Path::new(&stripped);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        base_dir.join(candidate)
    };
    let normalized = normalize_lexical(&joined);
    Some(normalized)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

fn file_name_of(path: &Path) -> Option<String> {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

struct BlobMeta {
    bytes: Option<u64>,
    size: Option<AssetSize>,
    duration_ms: Option<u64>,
    hash: Option<String>,
    mime: Option<String>,
}

fn lookup_blob_meta(db: &Database, blob_id: &str) -> BlobMeta {
    let res = db.with(|c| {
        if let Ok(Some((hash, mime, bytes, width, height, duration_ms))) = c
            .query_row(
                "SELECT hash, mime, bytes, width, height, duration_ms FROM blob_v2 WHERE id = ?1",
                [blob_id],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                    ))
                },
            )
            .optional()
        {
            return Ok(Some((hash, mime, bytes, width, height, duration_ms)));
        }
        if let Ok(Some((mime, bytes, width, height))) = c
            .query_row(
                "SELECT mime, bytes, width, height FROM blob WHERE hash = ?1",
                [blob_id],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                    ))
                },
            )
            .optional()
        {
            return Ok(Some((
                Some(blob_id.to_string()),
                mime,
                bytes,
                width,
                height,
                None,
            )));
        }
        Ok(None)
    });

    match res {
        Ok(Some((hash, mime, bytes, width, height, duration_ms))) => BlobMeta {
            bytes: bytes.and_then(|v| u64::try_from(v).ok()),
            size: match (width, height) {
                (Some(w), Some(h)) if w > 0 && h > 0 => Some(AssetSize {
                    width: w as f64,
                    height: h as f64,
                }),
                _ => None,
            },
            duration_ms: duration_ms.and_then(|v| u64::try_from(v).ok()),
            hash,
            mime,
        },
        _ => BlobMeta {
            bytes: None,
            size: None,
            duration_ms: None,
            hash: None,
            mime: None,
        },
    }
}

use rusqlite::OptionalExtension;

fn env_id_for_session(session: &SessionInfo) -> String {
    session
        .location
        .workspace_id
        .clone()
        .unwrap_or_else(|| "local".to_string())
}

/// Extract file path mentions from finished assistant text parts.
static MD_LINK_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\[[^\]]*\]\(([^)\s]+)\)").expect("md link regex"));
static BACKTICK_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"`([^`\n]+)`").expect("backtick regex"));

fn extract_reply_mentions(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for cap in MD_LINK_RE.captures_iter(text) {
        if let Some(m) = cap.get(1) {
            let s = m.as_str().trim();
            if seen.insert(s.to_string()) {
                out.push(s.to_string());
            }
        }
    }
    for cap in BACKTICK_RE.captures_iter(text) {
        if let Some(m) = cap.get(1) {
            let s = m.as_str().trim();
            if !s.contains(' ') && seen.insert(s.to_string()) {
                out.push(s.to_string());
            }
        }
    }
    out
}

fn push_file_path_asset(
    out: &mut Vec<AssetRecord>,
    seq: i64,
    session_id: &str,
    message_id: &str,
    slot: String,
    call_id: Option<String>,
    source: AssetSource,
    raw_path: &str,
    explicit_mime: Option<&str>,
    explicit_name: Option<String>,
    reply_text: Option<String>,
    require_exists: bool,
    base_dir: &Path,
    env_id: &str,
    created: u64,
) {
    let Some(resolved) = resolve_local_path(raw_path, base_dir) else {
        return;
    };
    let meta = std::fs::metadata(&resolved).ok();
    if require_exists {
        let Some(ref m) = meta else {
            return;
        };
        if !m.is_file() {
            return;
        }
    }
    let mime = explicit_mime
        .filter(|m| !m.trim().is_empty())
        .map(|s| s.to_string())
        .or_else(|| mime_from_path(&resolved).map(|s| s.to_string()));
    let Some(mime) = mime else {
        return;
    };
    let Some(kind) = classify_mime(&mime) else {
        return;
    };
    let path_str = resolved.to_string_lossy().to_string();
    let key = format!("file:{env_id}:{path_str}");
    let position = out.iter().filter(|a| a.seq == seq).count();
    let bytes = meta.filter(|m| m.is_file()).map(|m| m.len());
    out.push(AssetRecord {
        seq,
        position,
        id: format!("{message_id}:{slot}"),
        session_id: session_id.to_string(),
        message_id: message_id.to_string(),
        call_id,
        source,
        kind,
        mime,
        name: explicit_name.or_else(|| file_name_of(&resolved)),
        key,
        blob_id: None,
        path: Some(path_str),
        environment_id: Some(env_id.to_string()),
        bytes,
        size: None,
        duration_ms: None,
        text: reply_text,
        created,
        updated: created,
    });
}

fn push_blob_or_uri_asset(
    out: &mut Vec<AssetRecord>,
    db: &Database,
    seq: i64,
    session_id: &str,
    message_id: &str,
    slot: String,
    call_id: Option<String>,
    source: AssetSource,
    uri_or_data: &str,
    explicit_mime: Option<&str>,
    explicit_name: Option<String>,
    base_dir: &Path,
    env_id: &str,
    created: u64,
) {
    if let Some(blob_id) = uri_or_data.strip_prefix("blob:") {
        let meta = lookup_blob_meta(db, blob_id);
        let mime = explicit_mime
            .filter(|m| !m.trim().is_empty())
            .map(|s| s.to_string())
            .or(meta.mime);
        let Some(mime) = mime else {
            return;
        };
        let Some(kind) = classify_mime(&mime) else {
            return;
        };
        let hash = meta.hash.unwrap_or_else(|| sha256_hex(blob_id.as_bytes()));
        let position = out.iter().filter(|a| a.seq == seq).count();
        out.push(AssetRecord {
            seq,
            position,
            id: format!("{message_id}:{slot}"),
            session_id: session_id.to_string(),
            message_id: message_id.to_string(),
            call_id,
            source,
            kind,
            mime,
            name: explicit_name,
            key: format!("sha256:{hash}"),
            blob_id: Some(blob_id.to_string()),
            path: None,
            environment_id: None,
            bytes: meta.bytes,
            size: meta.size,
            duration_ms: meta.duration_ms,
            text: None,
            created,
            updated: created,
        });
        return;
    }

    if uri_or_data.starts_with("file://") || uri_or_data.starts_with('/') {
        push_file_path_asset(
            out,
            seq,
            session_id,
            message_id,
            slot,
            call_id,
            source,
            uri_or_data,
            explicit_mime,
            explicit_name,
            None,
            false,
            base_dir,
            env_id,
            created,
        );
        return;
    }

    // Inline data URI or raw base64/bytes
    let Some(mime) = explicit_mime.filter(|m| !m.trim().is_empty()) else {
        return;
    };
    let Some(kind) = classify_mime(mime) else {
        return;
    };
    let payload = uri_or_data
        .split_once(";base64,")
        .map(|(_, b)| b)
        .unwrap_or(uri_or_data);
    let raw_bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, payload)
        .unwrap_or_else(|_| payload.as_bytes().to_vec());
    let hash = sha256_hex(&raw_bytes);
    let position = out.iter().filter(|a| a.seq == seq).count();
    out.push(AssetRecord {
        seq,
        position,
        id: format!("{message_id}:{slot}"),
        session_id: session_id.to_string(),
        message_id: message_id.to_string(),
        call_id,
        source,
        kind,
        mime: mime.to_string(),
        name: explicit_name,
        key: format!("sha256:{hash}"),
        blob_id: None,
        path: None,
        environment_id: None,
        bytes: Some(raw_bytes.len() as u64),
        size: None,
        duration_ms: None,
        text: None,
        created,
        updated: created,
    });
}

fn extract_metadata_attachments(
    out: &mut Vec<AssetRecord>,
    db: &Database,
    seq: i64,
    session_id: &str,
    message_id: &str,
    slot_prefix: &str,
    source: AssetSource,
    items: &[Value],
    base_dir: &Path,
    env_id: &str,
    created: u64,
) {
    for (idx, item) in items.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let mime = obj.get("mime").and_then(Value::as_str);
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .map(|s| s.to_string());
        if let Some(path) = obj.get("path").and_then(Value::as_str) {
            push_file_path_asset(
                out,
                seq,
                session_id,
                message_id,
                format!("{slot_prefix}:{idx}"),
                None,
                source,
                path,
                mime,
                name,
                None,
                false,
                base_dir,
                env_id,
                created,
            );
        } else if let Some(blob_id) = obj.get("blobID").and_then(Value::as_str) {
            push_blob_or_uri_asset(
                out,
                db,
                seq,
                session_id,
                message_id,
                format!("{slot_prefix}:{idx}"),
                None,
                source,
                &format!("blob:{blob_id}"),
                mime,
                name,
                base_dir,
                env_id,
                created,
            );
        } else if let Some(uri) = obj.get("uri").and_then(Value::as_str) {
            push_blob_or_uri_asset(
                out,
                db,
                seq,
                session_id,
                message_id,
                format!("{slot_prefix}:{idx}"),
                None,
                source,
                uri,
                mime,
                name,
                base_dir,
                env_id,
                created,
            );
        }
    }
}

/// Extract all assets for a session (respecting staged revert boundary).
pub fn extract_session_assets(
    db: &Database,
    session: &SessionInfo,
) -> anyhow::Result<Vec<AssetRecord>> {
    let messages = db.session_messages(&session.id)?;
    let revert_msg_id = session.revert.as_ref().map(|r| r.message_id.as_str());
    let base_dir = PathBuf::from(&session.location.directory);
    let env_id = env_id_for_session(session);
    let mut assets = Vec::new();

    for (seq, msg) in messages {
        // Stop at or after a staged revert message
        if let Some(rev_id) = revert_msg_id {
            if msg.id() == rev_id {
                break;
            }
        }

        match msg {
            Message::User {
                id,
                metadata,
                time,
                files,
                ..
            } => {
                if let Some(files) = files {
                    for (idx, f) in files.iter().enumerate() {
                        match &f.source {
                            AttachmentSource::Uri { uri } => {
                                push_blob_or_uri_asset(
                                    &mut assets,
                                    db,
                                    seq,
                                    &session.id,
                                    &id,
                                    format!("file:{idx}"),
                                    None,
                                    AssetSource::User,
                                    uri,
                                    Some(&f.mime),
                                    f.name.clone(),
                                    &base_dir,
                                    &env_id,
                                    time.created,
                                );
                            }
                            AttachmentSource::Inline => {
                                push_blob_or_uri_asset(
                                    &mut assets,
                                    db,
                                    seq,
                                    &session.id,
                                    &id,
                                    format!("file:{idx}"),
                                    None,
                                    AssetSource::User,
                                    &f.data,
                                    Some(&f.mime),
                                    f.name.clone(),
                                    &base_dir,
                                    &env_id,
                                    time.created,
                                );
                            }
                        }
                    }
                }
                if let Some(meta) = metadata {
                    if let Some(arr) = meta.get("attachments").and_then(Value::as_array) {
                        extract_metadata_attachments(
                            &mut assets,
                            db,
                            seq,
                            &session.id,
                            &id,
                            "attachment",
                            AssetSource::User,
                            arr,
                            &base_dir,
                            &env_id,
                            time.created,
                        );
                    }
                }
            }
            Message::Synthetic {
                id, metadata, time, ..
            } => {
                if let Some(meta) = metadata {
                    for key in ["generated", "assets", "files", "media"] {
                        if let Some(arr) = meta.get(key).and_then(Value::as_array) {
                            extract_metadata_attachments(
                                &mut assets,
                                db,
                                seq,
                                &session.id,
                                &id,
                                "generated",
                                AssetSource::Generated,
                                arr,
                                &base_dir,
                                &env_id,
                                time.created,
                            );
                        }
                    }
                }
            }
            Message::Assistant(assistant) => {
                let msg_id = assistant.id.clone();
                let created = assistant.time.created;
                let finished = assistant.time.completed.is_some();
                let mut text_part_idx = 0usize;

                for part in &assistant.content {
                    match part {
                        AssistantContent::Text { text, .. } => {
                            if finished {
                                let mentions = extract_reply_mentions(text);
                                for (idx, mention) in mentions.into_iter().enumerate() {
                                    push_file_path_asset(
                                        &mut assets,
                                        seq,
                                        &session.id,
                                        &msg_id,
                                        format!("text:{text_part_idx}:{idx}"),
                                        None,
                                        AssetSource::Reply,
                                        &mention,
                                        None,
                                        None,
                                        Some(mention.clone()),
                                        true,
                                        &base_dir,
                                        &env_id,
                                        created,
                                    );
                                }
                            }
                            text_part_idx += 1;
                        }
                        AssistantContent::Tool {
                            id: call_id,
                            name,
                            state,
                            ..
                        } => {
                            let ToolState::Completed {
                                input,
                                content,
                                metadata,
                            } = state.as_ref()
                            else {
                                continue;
                            };

                            for (idx, tc) in content.iter().enumerate() {
                                if let ToolContent::File { uri, mime, name } = tc {
                                    push_blob_or_uri_asset(
                                        &mut assets,
                                        db,
                                        seq,
                                        &session.id,
                                        &msg_id,
                                        format!("tool:{call_id}:{idx}"),
                                        Some(call_id.clone()),
                                        AssetSource::Tool,
                                        uri,
                                        Some(mime),
                                        name.clone(),
                                        &base_dir,
                                        &env_id,
                                        created,
                                    );
                                }
                            }

                            let path_arg = input
                                .get("filePath")
                                .or_else(|| input.get("path"))
                                .and_then(Value::as_str);
                            if name == "read" {
                                if let Some(p) = path_arg {
                                    push_file_path_asset(
                                        &mut assets,
                                        seq,
                                        &session.id,
                                        &msg_id,
                                        format!("read:{call_id}"),
                                        Some(call_id.clone()),
                                        AssetSource::Tool,
                                        p,
                                        None,
                                        None,
                                        None,
                                        false,
                                        &base_dir,
                                        &env_id,
                                        created,
                                    );
                                }
                            } else if name == "write" {
                                if let Some(p) = path_arg {
                                    push_file_path_asset(
                                        &mut assets,
                                        seq,
                                        &session.id,
                                        &msg_id,
                                        format!("written:{call_id}"),
                                        Some(call_id.clone()),
                                        AssetSource::Written,
                                        p,
                                        None,
                                        None,
                                        None,
                                        false,
                                        &base_dir,
                                        &env_id,
                                        created,
                                    );
                                }
                            } else if name == "execute" {
                                if let Some(calls) = metadata
                                    .as_ref()
                                    .and_then(|m| m.get("toolCalls"))
                                    .and_then(Value::as_array)
                                {
                                    for (nested_idx, call) in calls.iter().enumerate() {
                                        let Some(obj) = call.as_object() else {
                                            continue;
                                        };
                                        let nested_name =
                                            obj.get("name").and_then(Value::as_str).unwrap_or("");
                                        let nested_input =
                                            obj.get("input").and_then(Value::as_object);
                                        let nested_path = nested_input.and_then(|i| {
                                            i.get("filePath")
                                                .or_else(|| i.get("path"))
                                                .and_then(Value::as_str)
                                        });
                                        if let Some(p) = nested_path {
                                            if nested_name == "read" {
                                                push_file_path_asset(
                                                    &mut assets,
                                                    seq,
                                                    &session.id,
                                                    &msg_id,
                                                    format!("read:{call_id}:{nested_idx}"),
                                                    Some(call_id.clone()),
                                                    AssetSource::Tool,
                                                    p,
                                                    None,
                                                    None,
                                                    None,
                                                    false,
                                                    &base_dir,
                                                    &env_id,
                                                    created,
                                                );
                                            } else if nested_name == "write" {
                                                push_file_path_asset(
                                                    &mut assets,
                                                    seq,
                                                    &session.id,
                                                    &msg_id,
                                                    format!("written:{call_id}:{nested_idx}"),
                                                    Some(call_id.clone()),
                                                    AssetSource::Written,
                                                    p,
                                                    None,
                                                    None,
                                                    None,
                                                    false,
                                                    &base_dir,
                                                    &env_id,
                                                    created,
                                                );
                                            }
                                        }
                                    }
                                }
                            } else if matches!(
                                name.as_str(),
                                "generate_image"
                                    | "generate_video"
                                    | "image_generate"
                                    | "video_generate"
                            ) {
                                if let Some(meta) = metadata {
                                    for key in ["generated", "assets", "files", "media"] {
                                        if let Some(arr) = meta.get(key).and_then(Value::as_array) {
                                            extract_metadata_attachments(
                                                &mut assets,
                                                db,
                                                seq,
                                                &session.id,
                                                &msg_id,
                                                "generated",
                                                AssetSource::Generated,
                                                arr,
                                                &base_dir,
                                                &env_id,
                                                created,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        AssistantContent::Reasoning { .. } => {}
                    }
                }
            }
            _ => {}
        }
    }

    Ok(assets)
}

/// Filter, deduplicate, count, order, and paginate session assets.
pub fn list_session_assets(
    db: &Database,
    session: &SessionInfo,
    query: &ListQuery,
) -> Result<ListResult, AssetError> {
    let mut records = extract_session_assets(db, session)?;

    // Filter by source and message_id first (these also apply to `counts`)
    if let Some(src) = query.source {
        records.retain(|r| r.source == src);
    }
    if let Some(ref mid) = query.message_id {
        records.retain(|r| &r.message_id == mid);
    }

    // `distinct`: only the first appearance of each file by `key`, regardless of order
    if query.distinct {
        let mut seen = HashSet::new();
        records.retain(|r| seen.insert(r.key.clone()));
    }

    // Compute counts before applying `type` filter and pagination
    let counts = if query.counts {
        let mut c = AssetCounts::default();
        for r in &records {
            match r.kind {
                AssetType::Image => c.image += 1,
                AssetType::Video => c.video += 1,
                AssetType::Audio => c.audio += 1,
                AssetType::Document => c.document += 1,
            }
        }
        Some(c)
    } else {
        None
    };

    // Apply `type` filter
    if let Some(ref types) = query.types {
        if !types.is_empty() {
            records.retain(|r| types.contains(&r.kind));
        }
    }

    // Apply ordering
    match query.order {
        AssetOrder::Asc => records.sort_by_key(|r| (r.seq, r.position)),
        AssetOrder::Desc => {
            records.sort_by(|a, b| (b.seq, b.position).cmp(&(a.seq, a.position)));
        }
    }

    // Apply keyset cursor
    if let Some((c_seq, c_pos)) = query.cursor {
        records.retain(|r| match query.order {
            AssetOrder::Asc => (r.seq, r.position) > (c_seq, c_pos),
            AssetOrder::Desc => (r.seq, r.position) < (c_seq, c_pos),
        });
    }

    // Paginate
    let has_more = records.len() > query.limit;
    if has_more {
        records.truncate(query.limit);
    }
    let next_cursor = if has_more {
        records.last().map(|r| format!("{}.{}", r.seq, r.position))
    } else {
        None
    };

    Ok(ListResult {
        data: records,
        next_cursor,
        counts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_mime_accepts_media_and_docs_only() {
        assert_eq!(classify_mime("image/png"), Some(AssetType::Image));
        assert_eq!(
            classify_mime("video/mp4; codecs=avc1"),
            Some(AssetType::Video)
        );
        assert_eq!(classify_mime("audio/mpeg"), Some(AssetType::Audio));
        assert_eq!(classify_mime("application/pdf"), Some(AssetType::Document));
        assert_eq!(classify_mime("text/csv"), Some(AssetType::Document));
        assert_eq!(classify_mime("text/plain"), None);
        assert_eq!(classify_mime("text/markdown"), None);
        assert_eq!(classify_mime("application/json"), None);
    }

    #[test]
    fn cursor_and_limit_validation() {
        assert_eq!(parse_cursor("12.3").unwrap(), (12, 3));
        assert!(parse_cursor("bad").is_err());
        assert!(parse_cursor("-1.0").is_err());
        assert_eq!(parse_limit(None).unwrap(), 100);
        assert_eq!(parse_limit(Some("25")).unwrap(), 25);
        assert!(parse_limit(Some("0")).is_err());
        assert!(parse_limit(Some("9999")).is_err());
    }

    #[test]
    fn rejects_unc_and_network_paths() {
        let base = Path::new("/tmp/session");
        assert!(resolve_local_path("//server/share/a.png", base).is_none());
        assert!(resolve_local_path("\\\\server\\share\\a.png", base).is_none());
        assert!(resolve_local_path("https://example.com/a.png", base).is_none());
        assert_eq!(
            resolve_local_path("sub/diagram.png", base),
            Some(PathBuf::from("/tmp/session/sub/diagram.png"))
        );
    }
}
