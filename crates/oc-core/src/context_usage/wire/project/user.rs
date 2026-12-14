//! Projecting a user message's wire parts: its skills, typed text, attached text files and media.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::{content_of, push_wire};
use crate::context_usage::classify::{BucketID, estimate_tokens, js_len};
use crate::context_usage::wire::attachments::mention_text;
use crate::context_usage::wire::{
    EpochItem, IfEmpty, MediaExtra, RawDraft, RowMsg, WireExtra, ceil_div, estimate_media,
    is_media_mime, msg_ref, snip, str_at,
};
use crate::context_usage::{MediaDim, RawRole, RawSlot};

/// A stored file and its index in the message's `files`.
type FileEntry = (Value, i64);

pub(super) fn project_user(items: &mut Vec<EpochItem>, m: &RowMsg, wm: &Value, mi: i64) {
    let content = content_of(wm);
    let skills = user_skills(m);
    let files = user_files(m);
    let user_text = m.text();
    let mut fi = 0usize;
    for (pi, p) in content.iter().enumerate() {
        let ptype = p.get("type").and_then(Value::as_str).unwrap_or_default();
        let wire = if content.len() > 1 {
            format!("messages[{mi}].content[{pi}]")
        } else {
            format!("messages[{mi}]")
        };
        if pi < skills.len() && ptype == "text" {
            let text = str_at(p, "text");
            let (index, name, _) = &skills[pi];
            push_wire(
                items,
                wire,
                RawRole::User,
                BucketID::Skills,
                name.clone(),
                js_len(&text) as i64,
                estimate_tokens(js_len(&text) as i64, 4.0),
                msg_ref(&m.id, Some(*index as i64), Some(name.clone()), None),
                WireExtra::default(),
            );
        } else if !user_text.is_empty() && pi == skills.len() && ptype == "text" {
            let text = str_at(p, "text");
            push_wire(
                items,
                wire,
                RawRole::User,
                BucketID::Chat,
                snip(&user_text, 56).if_empty("User message".to_string()),
                js_len(&text) as i64,
                estimate_tokens(js_len(&text) as i64, 4.0),
                msg_ref(&m.id, None, None, None),
                WireExtra::default(),
            );
        } else if ptype == "text" && str_at(p, "text").starts_with("\n\nAttached ") {
            let text = str_at(p, "text");
            let hit = pick_file(
                &files,
                &mut fi,
                &|f: &Value| {
                    let mime = str_at(f, "mime");
                    mime == "text/plain" || mime == "application/x-directory"
                },
                true,
            );
            push_attached_text(items, m, wire, &text, hit);
        } else if ptype == "text" {
            let text = str_at(p, "text");
            let hit = pick_file(
                &files,
                &mut fi,
                &|f: &Value| is_media_mime(&str_at(f, "mime")),
                false,
            );
            push_media_text(items, m, wire, &text, hit);
        } else if ptype == "media" {
            let hit = pick_file(
                &files,
                &mut fi,
                &|f: &Value| is_media_mime(&str_at(f, "mime")),
                true,
            );
            push_media(items, m, wire, p, hit);
        }
    }
}

/// The message's skills with text: their index in `skills`, name and text.
fn user_skills(m: &RowMsg) -> Vec<(usize, String, String)> {
    m.field("skills")
        .as_array()
        .map(|a| {
            a.iter()
                .enumerate()
                .filter_map(|(index, s)| {
                    let text = s.get("text").filter(|v| !v.is_null())?.as_str()?;
                    Some((index, str_at(s, "name"), text.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The message's files, without repeats of the same inline media mention and payload.
fn user_files(m: &RowMsg) -> Vec<FileEntry> {
    let raw_files: Vec<Value> = m.field("files").as_array().cloned().unwrap_or_default();
    let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
    let mut files: Vec<FileEntry> = Vec::new();
    for (index, file) in raw_files.iter().enumerate() {
        let mime = str_at(file, "mime");
        if is_media_mime(&mime)
            && file
                .get("source")
                .and_then(|s| s.get("type"))
                .and_then(Value::as_str)
                == Some("inline")
            && let Some(mention) = mention_text(file)
        {
            let meta = serde_json::to_string(&json!([
                mime,
                file.get("name").cloned().unwrap_or(Value::Null),
                file.get("description").cloned().unwrap_or(Value::Null),
                mention,
            ]))
            .unwrap_or_default();
            let payload = file
                .get("uri")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| str_at(file, "data"));
            let set = seen.entry(meta).or_default();
            if set.contains(&payload) {
                continue;
            }
            set.insert(payload);
        }
        files.push((file.clone(), index as i64));
    }
    files
}

/// The next file from `*fi` matching `pred`; `adv` moves `*fi` past it.
fn pick_file(
    files: &[FileEntry],
    fi: &mut usize,
    pred: &dyn Fn(&Value) -> bool,
    adv: bool,
) -> Option<FileEntry> {
    let mut k = *fi;
    while k < files.len() && !pred(&files[k].0) {
        k += 1;
    }
    let entry = files.get(k).cloned();
    if adv {
        *fi = if entry.is_some() { k + 1 } else { k };
    }
    entry
}

fn file_name(hit: &Option<FileEntry>) -> Option<String> {
    hit.as_ref()
        .and_then(|(f, _)| f.get("name").and_then(Value::as_str).map(str::to_string))
}

/// An `Attached …` text part: an attached text file or directory listing.
fn push_attached_text(
    items: &mut Vec<EpochItem>,
    m: &RowMsg,
    wire: String,
    text: &str,
    hit: Option<FileEntry>,
) {
    let extra_bytes = hit
        .as_ref()
        .filter(|(f, _)| f.get("uri").is_some())
        .map(|(f, _)| f.get("bytes").and_then(Value::as_i64).unwrap_or(0))
        .unwrap_or(0);
    let chars = js_len(text) as i64 + extra_bytes;
    let title = file_name(&hit).unwrap_or_else(|| "attachment".into());
    push_wire(
        items,
        wire,
        RawRole::User,
        BucketID::Files,
        title,
        chars,
        estimate_tokens(chars, 4.0),
        msg_ref(&m.id, hit.as_ref().map(|(_, i)| *i), file_name(&hit), None),
        WireExtra::default(),
    );
}

/// Another text part after the typed text: the text standing in for a media file.
fn push_media_text(
    items: &mut Vec<EpochItem>,
    m: &RowMsg,
    wire: String,
    text: &str,
    hit: Option<FileEntry>,
) {
    let title = file_name(&hit)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| {
            let s = snip(text, 56);
            if s.is_empty() { "attachment".into() } else { s }
        });
    push_wire(
        items,
        wire,
        RawRole::User,
        BucketID::Files,
        title,
        js_len(text) as i64,
        estimate_tokens(js_len(text) as i64, 4.0),
        msg_ref(&m.id, hit.as_ref().map(|(_, i)| *i), file_name(&hit), None),
        WireExtra::default(),
    );
}

/// A media part, sized from its stored file (a blob reference's byte count or the inline data).
fn push_media(
    items: &mut Vec<EpochItem>,
    m: &RowMsg,
    wire: String,
    p: &Value,
    hit: Option<FileEntry>,
) {
    let f = hit.as_ref().map(|(f, _)| f.clone());
    let mime = f
        .as_ref()
        .map(|f| str_at(f, "mime"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            p.get("media")
                .and_then(|md| md.get("mediaType"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        });
    let is_ref = f.as_ref().is_some_and(|f| f.get("uri").is_some());
    let bytes = match &f {
        Some(f) => {
            if is_ref {
                f.get("bytes").and_then(Value::as_i64).unwrap_or(0)
            } else {
                ((js_len(&str_at(f, "data")) as f64 * 0.75) + 0.5).floor() as i64
            }
        }
        None => 0,
    };
    let b64_len = match &f {
        Some(f) => {
            if is_ref {
                if bytes > 0 {
                    ceil_div(bytes, 3) * 4
                } else {
                    js_len(&str_at(f, "uri")) as i64
                }
            } else {
                js_len(&str_at(f, "data")) as i64
            }
        }
        None => 0,
    };
    let dim = if is_ref {
        let w = f
            .as_ref()
            .and_then(|f| f.get("width"))
            .and_then(Value::as_i64);
        let h = f
            .as_ref()
            .and_then(|f| f.get("height"))
            .and_then(Value::as_i64);
        match (w, h) {
            (Some(w), Some(h)) if w != 0 && h != 0 => Some(MediaDim {
                width: w,
                height: h,
                mime: mime.clone(),
            }),
            _ => None,
        }
    } else {
        None
    };
    let name = f
        .as_ref()
        .and_then(|f| f.get("name").and_then(Value::as_str).map(str::to_string))
        .or_else(|| {
            p.get("filename")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    items.push(EpochItem::Wire {
        part: Box::new(RawDraft {
            slot: RawSlot::Messages,
            wire,
            role: RawRole::User,
            category: BucketID::Media,
            title: name.clone().unwrap_or_else(|| mime.clone()),
            chars: 0,
            tokens: estimate_media(&mime, b64_len),
            r#ref: Some(msg_ref(
                &m.id,
                hit.as_ref().map(|(_, i)| *i),
                name.clone(),
                None,
            )),
            meta: Some(mime.clone()),
            ..Default::default()
        }),
        extra: WireExtra {
            media: Some(MediaExtra { bytes, dim }),
            ..Default::default()
        },
    });
}
