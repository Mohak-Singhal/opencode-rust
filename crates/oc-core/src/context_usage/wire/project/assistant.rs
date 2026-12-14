//! Projecting an assistant message's wire parts: replies, reasoning, tool calls and tool results with their media.

use std::collections::HashMap;

use serde_json::Value;

use super::{content_of, push_wire, role_of};
use crate::context_usage::classify::{BucketID, classify_tool_call, estimate_tokens, js_len};
use crate::context_usage::wire::{
    BlobMeta, EpochItem, IfEmpty, MediaExtra, RawDraft, RowMsg, WireDir, WireExtra, ceil_div,
    estimate_media, is_tool_file_ref, non_neg, ref_hash, safe_json, snip, str_at,
};
use crate::context_usage::{ItemRef, ItemRefKind, MediaDim, RawRole, RawSlot};

pub(super) fn project_assistant(
    items: &mut Vec<EpochItem>,
    m: &RowMsg,
    wired: &[Value],
    mi: i64,
    tool_blobs: &HashMap<String, BlobMeta>,
) {
    let mut assistant = Assistant::new(m, wired, tool_blobs);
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
                "text" => assistant.push_text(items, wire, role, p, pi),
                "reasoning" => assistant.push_reasoning(items, wire, role, p, pi),
                "tool-call" => assistant.push_tool_call(items, wire, role, p),
                "tool-result" => assistant.push_tool_result(items, wire, role, p),
                _ => {}
            }
        }
    }
}

/// One assistant message being projected: its stored tool parts and how its reported reasoning tokens are shared
/// among its reasoning parts.
struct Assistant<'a> {
    m: &'a RowMsg,
    tool_blobs: &'a HashMap<String, BlobMeta>,
    tools: HashMap<String, Value>,
    rsn_parts: usize,
    rsn_tok: i64,
    rsn_seen: i64,
}

impl<'a> Assistant<'a> {
    fn new(m: &'a RowMsg, wired: &[Value], tool_blobs: &'a HashMap<String, BlobMeta>) -> Self {
        let stored_content: Vec<Value> = m.field("content").as_array().cloned().unwrap_or_default();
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
        Assistant {
            m,
            tool_blobs,
            tools,
            rsn_parts,
            rsn_tok,
            rsn_seen: 0,
        }
    }

    /// A finished tool call's stored metadata.
    fn meta_of(&self, id: &str) -> Option<Value> {
        let t = self.tools.get(id)?;
        let state = t.get("state")?;
        match state.get("status").and_then(Value::as_str) {
            Some("completed") | Some("error") => state.get("metadata").cloned(),
            _ => None,
        }
    }

    fn part_ref(&self, pi: usize) -> ItemRef {
        let mut r#ref = ItemRef::new(ItemRefKind::Part);
        r#ref.message_id = Some(self.m.id.clone());
        r#ref.index = Some(pi as i64);
        r#ref
    }

    fn tool_ref(&self, id: &str, name: &str) -> ItemRef {
        let mut r#ref = ItemRef::new(ItemRefKind::Part);
        r#ref.message_id = Some(self.m.id.clone());
        r#ref.part_id = Some(id.to_string());
        r#ref.tool_name = Some(name.to_string());
        r#ref
    }

    fn push_text(
        &self,
        items: &mut Vec<EpochItem>,
        wire: String,
        role: RawRole,
        p: &Value,
        pi: usize,
    ) {
        let text = str_at(p, "text");
        let r#ref = self.part_ref(pi);
        push_wire(
            items,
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

    /// A reasoning part, with its share of the reported reasoning tokens (the remainder going to the first parts),
    /// else estimated from its text.
    fn push_reasoning(
        &mut self,
        items: &mut Vec<EpochItem>,
        wire: String,
        role: RawRole,
        p: &Value,
        pi: usize,
    ) {
        let text = str_at(p, "text");
        let tok = if self.rsn_tok > 0 && self.rsn_parts > 0 {
            let base = self.rsn_tok / self.rsn_parts as i64;
            let bump = if self.rsn_seen < self.rsn_tok % self.rsn_parts as i64 {
                1
            } else {
                0
            };
            self.rsn_seen += 1;
            base + bump
        } else {
            estimate_tokens(js_len(&text) as i64, 4.0)
        };
        let mut r#ref = self.part_ref(pi);
        r#ref.name = Some("reasoning".into());
        push_wire(
            items,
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

    fn push_tool_call(&self, items: &mut Vec<EpochItem>, wire: String, role: RawRole, p: &Value) {
        let name = str_at(p, "name");
        let id = str_at(p, "id");
        let cls = classify_tool_call(&name, p.get("input"), self.meta_of(&id).as_ref());
        let chars =
            js_len(&name) as i64 + safe_json(p.get("input").unwrap_or(&Value::Null)).len() as i64;
        let r#ref = self.tool_ref(&id, &name);
        push_wire(
            items,
            wire,
            role,
            cls.cat,
            cls.label,
            chars,
            estimate_tokens(chars, 3.5),
            r#ref,
            WireExtra {
                gid: Some(format!("{}:{id}", self.m.id)),
                dir: Some(WireDir::In),
                is_cm: cls.is_cm,
                media: None,
            },
        );
    }

    /// A tool result: one media item per media content entry, then its text when it has any.
    fn push_tool_result(&self, items: &mut Vec<EpochItem>, wire: String, role: RawRole, p: &Value) {
        let name = str_at(p, "name");
        let id = str_at(p, "id");
        let stored_input = self
            .tools
            .get(&id)
            .and_then(|t| t.get("state"))
            .and_then(|s| s.get("input"));
        let cls = classify_tool_call(&name, stored_input, self.meta_of(&id).as_ref());
        let r#ref = self.tool_ref(&id, &name);
        let result = p.get("result").cloned().unwrap_or(Value::Null);
        let mut text_chars: i64 = 0;
        if result.get("type").and_then(Value::as_str) == Some("content") {
            text_chars = self.push_result_media(items, &wire, role, &result, &r#ref);
        } else if let Some(v) = result.get("value") {
            text_chars = match v {
                Value::String(s) => js_len(s) as i64,
                other => safe_json(other).len() as i64,
            };
        }
        if text_chars > 0 {
            push_wire(
                items,
                wire,
                role,
                cls.cat,
                cls.label,
                text_chars,
                estimate_tokens(text_chars, 3.5),
                r#ref,
                WireExtra {
                    gid: Some(format!("{}:{id}", self.m.id)),
                    dir: Some(WireDir::Out),
                    is_cm: cls.is_cm,
                    media: None,
                },
            );
        }
    }

    /// Pushes a media item for each media entry of a `content` tool result and returns the length of its text
    /// entries.
    fn push_result_media(
        &self,
        items: &mut Vec<EpochItem>,
        wire: &str,
        role: RawRole,
        result: &Value,
        r#ref: &ItemRef,
    ) -> i64 {
        let mut text_chars: i64 = 0;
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
                self.tool_blobs.get(&ref_hash(&uri))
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
                (Some(w), Some(h)) if w != 0 && h != 0 => Some(MediaDim {
                    width: w,
                    height: h,
                    mime: mime.clone(),
                }),
                _ => None,
            });
            let cname = c.get("name").and_then(Value::as_str).map(str::to_string);
            let mut mref = r#ref.clone();
            mref.index = Some(ci as i64);
            if cname.is_some() {
                mref.name = cname.clone();
            }
            items.push(EpochItem::Wire {
                part: Box::new(RawDraft {
                    slot: RawSlot::Messages,
                    wire: wire.to_string(),
                    role,
                    category: BucketID::Media,
                    title: cname.clone().unwrap_or_else(|| mime.clone()),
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
        text_chars
    }
}
