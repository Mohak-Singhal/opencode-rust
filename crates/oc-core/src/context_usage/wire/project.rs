//! Projecting a session's messages onto the wire-level epochs used for attribution.

use std::collections::{HashMap, HashSet};

use oc_schema::types::ModelRef;
use serde_json::{Value, json};

use super::{
    BlobMeta, EpochItem, IfEmpty, MediaExtra, RawDraft, RowMsg, WireDir, WireExtra, ceil_div,
    estimate_media, is_media_mime, is_native_compaction, is_tool_file_ref, msg_ref, non_neg,
    prompt_tokens, ref_hash, safe_json, snip, str_at,
};
use crate::context_usage::classify::{
    BucketID, GlobalPaths, classify_synthetic, classify_tool_call, estimate_tokens, js_len,
    route_system_update,
};
use crate::context_usage::wire::attachments::mention_text;
use crate::context_usage::wire::messages::{
    estimate_part_wire, part_chars, to_role, wire_messages,
};
use crate::context_usage::{ItemRef, ItemRefKind, MediaDim, RawRole, RawSlot};

#[allow(clippy::too_many_arguments)]
pub(super) fn push_wire(
    items: &mut Vec<EpochItem>,
    wire: String,
    role: RawRole,
    category: BucketID,
    title: String,
    chars: i64,
    tokens: i64,
    r#ref: ItemRef,
    extra: WireExtra,
) {
    let meta = extra
        .media
        .as_ref()
        .map(|_| ())
        .map(|_| None::<String>)
        .unwrap_or(None);
    let _ = meta;
    items.push(EpochItem::Wire {
        part: Box::new(RawDraft {
            slot: RawSlot::Messages,
            wire,
            role,
            category,
            title,
            chars,
            tokens,
            r#ref: Some(r#ref),
            ..Default::default()
        }),
        extra,
    });
}

pub(in crate::context_usage) fn project_messages(
    entries: &[(i64, RowMsg)],
    target_model: &ModelRef,
    tool_blobs: &HashMap<String, BlobMeta>,
    paths: &GlobalPaths,
) -> Vec<EpochItem> {
    let mut items: Vec<EpochItem> = Vec::new();
    let mut mi: i64 = 0;

    for (seq, m) in entries {
        let seq = *seq;
        if m.kind == "assistant"
            && let Some(tokens) = m.data.get("tokens").filter(|v| !v.is_null())
        {
            let prompt = prompt_tokens(tokens);
            if prompt > 0 {
                let cache = tokens.get("cache").cloned().unwrap_or(Value::Null);
                items.push(EpochItem::Step {
                    seq,
                    message_id: m.id.clone(),
                    prompt,
                    input: non_neg(tokens.get("input")),
                    output: non_neg(tokens.get("output")),
                    reasoning: non_neg(tokens.get("reasoning")),
                    cache_read: non_neg(cache.get("read")),
                    cache_write: non_neg(cache.get("write")),
                });
            }
        }
        let wired = wire_messages(m, target_model);
        if wired.is_empty() {
            continue;
        }
        let content_of = |wm: &Value| -> Vec<Value> {
            wm.get("content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        let role_of = |wm: &Value| -> RawRole {
            to_role(wm.get("role").and_then(Value::as_str).unwrap_or_default())
        };

        match m.kind.as_str() {
            "user" => {
                let wm = &wired[0];
                let content = content_of(wm);
                let skills: Vec<(usize, String, String)> = m
                    .field("skills")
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
                    .unwrap_or_default();
                let raw_files: Vec<Value> =
                    m.field("files").as_array().cloned().unwrap_or_default();
                let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
                let mut files: Vec<(Value, i64)> = Vec::new();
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
                let user_text = m.text();
                let mut fi = 0usize;
                let pick = |files: &[(Value, i64)],
                            fi: &mut usize,
                            pred: &dyn Fn(&Value) -> bool,
                            adv: bool|
                 -> Option<(Value, i64)> {
                    let mut k = *fi;
                    while k < files.len() && !pred(&files[k].0) {
                        k += 1;
                    }
                    let entry = files.get(k).cloned();
                    if adv {
                        *fi = if entry.is_some() { k + 1 } else { k };
                    }
                    entry
                };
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
                            &mut items,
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
                            &mut items,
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
                        let hit = pick(
                            &files,
                            &mut fi,
                            &|f: &Value| {
                                let mime = str_at(f, "mime");
                                mime == "text/plain" || mime == "application/x-directory"
                            },
                            true,
                        );
                        let extra_bytes = hit
                            .as_ref()
                            .filter(|(f, _)| f.get("uri").is_some())
                            .map(|(f, _)| f.get("bytes").and_then(Value::as_i64).unwrap_or(0))
                            .unwrap_or(0);
                        let chars = js_len(&text) as i64 + extra_bytes;
                        let title = hit
                            .as_ref()
                            .and_then(|(f, _)| {
                                f.get("name").and_then(Value::as_str).map(str::to_string)
                            })
                            .unwrap_or_else(|| "attachment".into());
                        push_wire(
                            &mut items,
                            wire,
                            RawRole::User,
                            BucketID::Files,
                            title,
                            chars,
                            estimate_tokens(chars, 4.0),
                            msg_ref(
                                &m.id,
                                hit.as_ref().map(|(_, i)| *i),
                                hit.as_ref().and_then(|(f, _)| {
                                    f.get("name").and_then(Value::as_str).map(str::to_string)
                                }),
                                None,
                            ),
                            WireExtra::default(),
                        );
                    } else if ptype == "text" {
                        let text = str_at(p, "text");
                        let hit = pick(
                            &files,
                            &mut fi,
                            &|f: &Value| is_media_mime(&str_at(f, "mime")),
                            false,
                        );
                        let title = hit
                            .as_ref()
                            .and_then(|(f, _)| {
                                f.get("name").and_then(Value::as_str).map(str::to_string)
                            })
                            .filter(|n| !n.is_empty())
                            .unwrap_or_else(|| {
                                let s = snip(&text, 56);
                                if s.is_empty() { "attachment".into() } else { s }
                            });
                        push_wire(
                            &mut items,
                            wire,
                            RawRole::User,
                            BucketID::Files,
                            title,
                            js_len(&text) as i64,
                            estimate_tokens(js_len(&text) as i64, 4.0),
                            msg_ref(
                                &m.id,
                                hit.as_ref().map(|(_, i)| *i),
                                hit.as_ref().and_then(|(f, _)| {
                                    f.get("name").and_then(Value::as_str).map(str::to_string)
                                }),
                                None,
                            ),
                            WireExtra::default(),
                        );
                    } else if ptype == "media" {
                        let hit = pick(
                            &files,
                            &mut fi,
                            &|f: &Value| is_media_mime(&str_at(f, "mime")),
                            true,
                        );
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
                                    ((js_len(&str_at(f, "data")) as f64 * 0.75) + 0.5).floor()
                                        as i64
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
                                wire: wire.clone(),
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
                }
            }
            "synthetic" => {
                let slices = classify_synthetic(&m.data.clone(), paths);
                let multi = slices.len() > 1;
                for (i, s) in slices.iter().enumerate() {
                    push_wire(
                        &mut items,
                        format!("messages[{mi}]"),
                        RawRole::User,
                        s.cat,
                        s.label.clone(),
                        s.chars,
                        s.est,
                        msg_ref(&m.id, multi.then_some(i as i64), None, None),
                        WireExtra::default(),
                    );
                }
            }
            "system" => {
                for s in route_system_update(&m.data) {
                    let d = str_at(&m.data, "description");
                    push_wire(
                        &mut items,
                        format!("messages[{mi}]"),
                        RawRole::System,
                        s.cat,
                        if !d.is_empty() {
                            d
                        } else if !s.source.is_empty() {
                            s.source.clone()
                        } else {
                            "system update".into()
                        },
                        s.chars,
                        s.est,
                        msg_ref(
                            &m.id,
                            None,
                            None,
                            (!s.source.is_empty()).then(|| s.source.clone()),
                        ),
                        WireExtra::default(),
                    );
                }
            }
            "skill" => {
                let text = m.text();
                push_wire(
                    &mut items,
                    format!("messages[{mi}]"),
                    RawRole::User,
                    BucketID::Skills,
                    str_at(&m.data, "name"),
                    js_len(&text) as i64,
                    estimate_tokens(js_len(&text) as i64, 4.0),
                    msg_ref(&m.id, None, Some(str_at(&m.data, "name")), None),
                    WireExtra::default(),
                );
            }
            "shell" => {
                let chars: i64 = content_of(&wired[0]).iter().map(part_chars).sum();
                push_wire(
                    &mut items,
                    format!("messages[{mi}]"),
                    RawRole::User,
                    BucketID::Shell,
                    snip(&str_at(&m.data, "command"), 48).if_empty("shell".into()),
                    chars,
                    estimate_tokens(chars, 3.5),
                    msg_ref(&m.id, None, None, None),
                    WireExtra::default(),
                );
            }
            "location-switched" | "model-switched" => {
                let chars: i64 = content_of(&wired[0]).iter().map(part_chars).sum();
                let label = if m.kind == "location-switched" {
                    m.data
                        .get("location")
                        .and_then(|l| l.get("directory"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string()
                } else {
                    "Effort change".into()
                };
                push_wire(
                    &mut items,
                    format!("messages[{mi}]"),
                    role_of(&wired[0]),
                    BucketID::Notices,
                    label,
                    chars,
                    estimate_tokens(chars, 4.0),
                    msg_ref(&m.id, None, None, None),
                    WireExtra::default(),
                );
            }
            "compaction" => {
                let nat = is_native_compaction(&m.data);
                for (wi, wm) in wired.iter().enumerate() {
                    let content = content_of(wm);
                    let chars: i64 = content.iter().map(part_chars).sum();
                    let recent_len = m
                        .metadata()
                        .and_then(|md| md.get("recent"))
                        .and_then(Value::as_str)
                        .map(|s| js_len(s) as i64)
                        .unwrap_or(0);
                    let summary_tok = if recent_len > 0 && recent_len < chars {
                        estimate_tokens(chars - recent_len, 4.0) + estimate_tokens(recent_len, 3.1)
                    } else {
                        estimate_tokens(chars, if recent_len > 0 { 3.1 } else { 4.0 })
                    };
                    let tok = if nat {
                        content.iter().map(estimate_part_wire).sum()
                    } else {
                        summary_tok
                    };
                    let mut r#ref = ItemRef::new(ItemRefKind::Compaction);
                    r#ref.message_id = Some(m.id.clone());
                    if wired.len() > 1 {
                        r#ref.index = Some(wi as i64);
                    }
                    push_wire(
                        &mut items,
                        format!("messages[{}]", mi + wi as i64),
                        role_of(wm),
                        BucketID::Compaction,
                        if nat {
                            "Native compaction window".to_string()
                        } else {
                            "Compaction checkpoint".to_string()
                        },
                        chars,
                        tok,
                        r#ref,
                        WireExtra::default(),
                    );
                }
            }
            "assistant" => {
                let stored_content: Vec<Value> =
                    m.field("content").as_array().cloned().unwrap_or_default();
                let tools: HashMap<String, Value> = stored_content
                    .iter()
                    .filter(|p| p.get("type").and_then(Value::as_str) == Some("tool"))
                    .map(|t| (str_at(t, "id"), t.clone()))
                    .collect();
                let rsn_parts: usize = wired
                    .iter()
                    .map(|wm| {
                        content_of(wm)
                            .iter()
                            .filter(|p| p.get("type").and_then(Value::as_str) == Some("reasoning"))
                            .count()
                    })
                    .sum();
                let rsn_tok = m
                    .data
                    .get("tokens")
                    .map(|t| non_neg(t.get("reasoning")))
                    .unwrap_or(0);
                let mut rsn_seen: i64 = 0;
                let meta_of = |id: &str| -> Option<Value> {
                    let t = tools.get(id)?;
                    let state = t.get("state")?;
                    match state.get("status").and_then(Value::as_str) {
                        Some("completed") | Some("error") => state.get("metadata").cloned(),
                        _ => None,
                    }
                };
                for (wi, wm) in wired.iter().enumerate() {
                    let content = content_of(wm);
                    let role = role_of(wm);
                    for (pi, p) in content.iter().enumerate() {
                        let ptype = p
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let wire = if content.len() > 1 {
                            format!("messages[{}].content[{}]", mi + wi as i64, pi)
                        } else {
                            format!("messages[{}]", mi + wi as i64)
                        };
                        match ptype.as_str() {
                            "text" => {
                                let text = str_at(p, "text");
                                let mut r#ref = ItemRef::new(ItemRefKind::Part);
                                r#ref.message_id = Some(m.id.clone());
                                r#ref.index = Some(pi as i64);
                                push_wire(
                                    &mut items,
                                    wire,
                                    role,
                                    BucketID::Chat,
                                    snip(&text, 56).if_empty("Assistant reply".into()),
                                    js_len(&text) as i64,
                                    estimate_tokens(js_len(&text) as i64, 4.0),
                                    r#ref,
                                    WireExtra::default(),
                                );
                            }
                            "reasoning" => {
                                let text = str_at(p, "text");
                                let tok = if rsn_tok > 0 && rsn_parts > 0 {
                                    let base = rsn_tok / rsn_parts as i64;
                                    let bump = if rsn_seen < rsn_tok % rsn_parts as i64 {
                                        1
                                    } else {
                                        0
                                    };
                                    rsn_seen += 1;
                                    base + bump
                                } else {
                                    estimate_tokens(js_len(&text) as i64, 4.0)
                                };
                                let mut r#ref = ItemRef::new(ItemRefKind::Part);
                                r#ref.message_id = Some(m.id.clone());
                                r#ref.index = Some(pi as i64);
                                r#ref.name = Some("reasoning".into());
                                push_wire(
                                    &mut items,
                                    wire,
                                    role,
                                    BucketID::Reasoning,
                                    if text.is_empty() {
                                        "Encrypted thinking".into()
                                    } else {
                                        snip(&text, 56).if_empty("Reasoning".into())
                                    },
                                    js_len(&text) as i64,
                                    tok,
                                    r#ref,
                                    WireExtra::default(),
                                );
                            }
                            "tool-call" => {
                                let name = str_at(p, "name");
                                let id = str_at(p, "id");
                                let cls = classify_tool_call(
                                    &name,
                                    p.get("input"),
                                    meta_of(&id).as_ref(),
                                );
                                let chars = js_len(&name) as i64
                                    + safe_json(p.get("input").unwrap_or(&Value::Null)).len()
                                        as i64;
                                let mut r#ref = ItemRef::new(ItemRefKind::Part);
                                r#ref.message_id = Some(m.id.clone());
                                r#ref.part_id = Some(id.clone());
                                r#ref.tool_name = Some(name.clone());
                                push_wire(
                                    &mut items,
                                    wire,
                                    role,
                                    cls.cat,
                                    cls.label,
                                    chars,
                                    estimate_tokens(chars, 3.5),
                                    r#ref,
                                    WireExtra {
                                        gid: Some(format!("{}:{id}", m.id)),
                                        dir: Some(WireDir::In),
                                        is_cm: cls.is_cm,
                                        media: None,
                                    },
                                );
                            }
                            "tool-result" => {
                                let name = str_at(p, "name");
                                let id = str_at(p, "id");
                                let stored_input = tools
                                    .get(&id)
                                    .and_then(|t| t.get("state"))
                                    .and_then(|s| s.get("input"));
                                let cls =
                                    classify_tool_call(&name, stored_input, meta_of(&id).as_ref());
                                let mut r#ref = ItemRef::new(ItemRefKind::Part);
                                r#ref.message_id = Some(m.id.clone());
                                r#ref.part_id = Some(id.clone());
                                r#ref.tool_name = Some(name.clone());
                                let result = p.get("result").cloned().unwrap_or(Value::Null);
                                let mut text_chars: i64 = 0;
                                if result.get("type").and_then(Value::as_str) == Some("content") {
                                    for (ci, c) in result
                                        .get("value")
                                        .and_then(Value::as_array)
                                        .cloned()
                                        .unwrap_or_default()
                                        .iter()
                                        .enumerate()
                                    {
                                        if c.get("type").and_then(Value::as_str) == Some("text") {
                                            text_chars += js_len(&str_at(c, "text")) as i64;
                                            continue;
                                        }
                                        let uri = str_at(c, "uri");
                                        let blob = if is_tool_file_ref(c) {
                                            tool_blobs.get(&ref_hash(&uri))
                                        } else {
                                            None
                                        };
                                        let comma = if blob.is_none() && uri.starts_with("data:") {
                                            uri.find(',')
                                        } else {
                                            None
                                        };
                                        let b64_len = if let Some(blob) = blob {
                                            if blob.bytes > 0 {
                                                ceil_div(blob.bytes, 3) * 4
                                            } else {
                                                js_len(&uri) as i64
                                            }
                                        } else if let Some(comma) = comma {
                                            js_len(&uri) as i64 - comma as i64 - 1
                                        } else {
                                            js_len(&uri) as i64
                                        };
                                        let bytes = if let Some(blob) = blob {
                                            blob.bytes
                                        } else if comma.is_some() {
                                            ((b64_len as f64 * 0.75) + 0.5).floor() as i64
                                        } else {
                                            0
                                        };
                                        let mime = blob
                                            .map(|b| b.mime.clone())
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or_else(|| str_at(c, "mime"));
                                        let tok = estimate_media(&mime, b64_len);
                                        if tok <= 0 {
                                            continue;
                                        }
                                        let dim = blob.and_then(|b| match (b.width, b.height) {
                                            (Some(w), Some(h)) if w != 0 && h != 0 => {
                                                Some(MediaDim {
                                                    width: w,
                                                    height: h,
                                                    mime: mime.clone(),
                                                })
                                            }
                                            _ => None,
                                        });
                                        let cname = c
                                            .get("name")
                                            .and_then(Value::as_str)
                                            .map(str::to_string);
                                        let mut mref = r#ref.clone();
                                        mref.index = Some(ci as i64);
                                        if cname.is_some() {
                                            mref.name = cname.clone();
                                        }
                                        items.push(EpochItem::Wire {
                                            part: Box::new(RawDraft {
                                                slot: RawSlot::Messages,
                                                wire: wire.clone(),
                                                role,
                                                category: BucketID::Media,
                                                title: cname
                                                    .clone()
                                                    .unwrap_or_else(|| mime.clone()),
                                                chars: 0,
                                                tokens: tok,
                                                r#ref: Some(mref),
                                                meta: Some(mime.clone()),
                                                ..Default::default()
                                            }),
                                            extra: WireExtra {
                                                media: Some(MediaExtra { bytes, dim }),
                                                ..Default::default()
                                            },
                                        });
                                    }
                                } else if let Some(v) = result.get("value") {
                                    text_chars = match v {
                                        Value::String(s) => js_len(s) as i64,
                                        other => safe_json(other).len() as i64,
                                    };
                                }
                                if text_chars > 0 {
                                    push_wire(
                                        &mut items,
                                        wire,
                                        role,
                                        cls.cat,
                                        cls.label,
                                        text_chars,
                                        estimate_tokens(text_chars, 3.5),
                                        r#ref,
                                        WireExtra {
                                            gid: Some(format!("{}:{id}", m.id)),
                                            dir: Some(WireDir::Out),
                                            is_cm: cls.is_cm,
                                            media: None,
                                        },
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
        mi += wired.len() as i64;
    }
    items
}
