//! Projecting a session's messages onto the wire-level epochs used for attribution.

use std::collections::HashMap;

use oc_schema::types::ModelRef;
use serde_json::Value;

use super::{
    BlobMeta, EpochItem, IfEmpty, RawDraft, RowMsg, WireExtra, is_native_compaction, msg_ref,
    non_neg, prompt_tokens, snip, str_at,
};
use crate::context_usage::classify::{
    BucketID, GlobalPaths, classify_synthetic, estimate_tokens, js_len, route_system_update,
};
use crate::context_usage::wire::messages::{
    estimate_part_wire, part_chars, to_role, wire_messages,
};
use crate::context_usage::{ItemRef, ItemRefKind, RawRole, RawSlot};

mod assistant;
mod user;

// reason: each parameter is an independent input; a parameter struct would only rename them.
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
        push_step(&mut items, *seq, m);
        let wired = wire_messages(m, target_model);
        if wired.is_empty() {
            continue;
        }
        match m.kind.as_str() {
            "user" => user::project_user(&mut items, m, &wired[0], mi),
            "synthetic" => project_synthetic(&mut items, m, mi, paths),
            "system" => project_system(&mut items, m, mi),
            "skill" => project_skill(&mut items, m, mi),
            "shell" => project_shell(&mut items, m, &wired[0], mi),
            "location-switched" | "model-switched" => project_switch(&mut items, m, &wired[0], mi),
            "compaction" => project_compaction(&mut items, m, &wired, mi),
            "assistant" => assistant::project_assistant(&mut items, m, &wired, mi, tool_blobs),
            _ => {}
        }
        mi += wired.len() as i64;
    }
    items
}

/// The provider step an assistant message reports prompt tokens for.
fn push_step(items: &mut Vec<EpochItem>, seq: i64, m: &RowMsg) {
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
}

fn content_of(wm: &Value) -> Vec<Value> {
    wm.get("content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn role_of(wm: &Value) -> RawRole {
    to_role(wm.get("role").and_then(Value::as_str).unwrap_or_default())
}

fn project_synthetic(items: &mut Vec<EpochItem>, m: &RowMsg, mi: i64, paths: &GlobalPaths) {
    let slices = classify_synthetic(&m.data.clone(), paths);
    let multi = slices.len() > 1;
    for (i, s) in slices.iter().enumerate() {
        push_wire(
            items,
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

fn project_system(items: &mut Vec<EpochItem>, m: &RowMsg, mi: i64) {
    for s in route_system_update(&m.data) {
        let d = str_at(&m.data, "description");
        push_wire(
            items,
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

fn project_skill(items: &mut Vec<EpochItem>, m: &RowMsg, mi: i64) {
    let text = m.text();
    push_wire(
        items,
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

fn project_shell(items: &mut Vec<EpochItem>, m: &RowMsg, wm: &Value, mi: i64) {
    let chars: i64 = content_of(wm).iter().map(part_chars).sum();
    push_wire(
        items,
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

/// A `location-switched` or `model-switched` notice.
fn project_switch(items: &mut Vec<EpochItem>, m: &RowMsg, wm: &Value, mi: i64) {
    let chars: i64 = content_of(wm).iter().map(part_chars).sum();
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
        items,
        format!("messages[{mi}]"),
        role_of(wm),
        BucketID::Notices,
        label,
        chars,
        estimate_tokens(chars, 4.0),
        msg_ref(&m.id, None, None, None),
        WireExtra::default(),
    );
}

fn project_compaction(items: &mut Vec<EpochItem>, m: &RowMsg, wired: &[Value], mi: i64) {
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
            items,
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
