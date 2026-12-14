//! Loading-level context usage processing.

mod prompt;
mod rows;

use super::{
    CatalogLookup, Info, Input, ItemRef, ItemRefKind, LivePrompt, Prompt, PromptPart, RawInfo,
    RawInput, RawPart, RawRole, RawSlot, Result, Window,
};
use crate::context_usage::attribution::{ResolvedPrompt, attribute_epoch, tools_len};
use crate::context_usage::classify::{BucketID, GlobalPaths, estimate_tokens, js_len};
use crate::context_usage::wire::{
    EpochItem, RawDraft, RowMsg, is_native_compaction, non_neg, project_messages, same_model,
    str_at, to_model_ref,
};
use oc_schema::types::ModelRef;
use oc_storage::Database;
use serde_json::{Value, json};

use self::prompt::resolve_prompt;
use self::rows::{
    decode_model_json, hydrate_recent_text, load_active_rows, load_compaction_rows, load_header,
    load_instruction_blobs, load_tool_blob_meta,
};

/// `resolveWindowLimits`.
fn resolve_window_limits(
    model: Option<&ModelRef>,
    catalog: Option<CatalogLookup>,
    buffer: Option<&oc_config::schema::CompactionBuffer>,
) -> (i64, Option<i64>, Option<i64>) {
    let Some(model) = model else {
        return (0, None, None);
    };
    let Some(lite) = catalog.and_then(|c| c(model)) else {
        return (0, None, None);
    };
    let limit = input_window(lite.limit_context, lite.limit_input);
    if limit <= 0 {
        return (0, None, None);
    }
    let Some(ceiling) =
        crate::compaction::calculate_ceiling(lite.limit_context, lite.limit_input, buffer)
    else {
        return (limit, None, None);
    };
    let trigger = ceiling.clamp(0, limit);
    (limit, Some(trigger), Some(limit - trigger))
}

fn input_window(context: i64, input: Option<i64>) -> i64 {
    match input {
        Some(i) if i != 0 && context != 0 => i.min(context),
        Some(i) if i != 0 => i,
        _ => context,
    }
    .max(0)
}

// ---------------------------------------------------------------------------------------------
// Loading (`loadAndPrepare`)

pub(super) struct Prepared {
    session_id: String,
    through_seq: i64,
    compaction_count: i64,
    model: Option<ModelRef>,
    prompt: ResolvedPrompt,
    items: Vec<EpochItem>,
    measured_prompt: i64,
}

#[allow(clippy::too_many_arguments)]
fn load_and_prepare(
    db: &Database,
    paths: &GlobalPaths,
    session_id: &str,
    include_text: bool,
    live: Option<&LivePrompt>,
    catalog: Option<CatalogLookup>,
) -> Result<Prepared> {
    let header = load_header(db, session_id)?;
    let max_seq: Option<i64> = db.with(|c| {
        c.query_row(
            "SELECT max(seq) FROM session_message WHERE session_id = ?",
            [session_id],
            |r| r.get::<_, Option<i64>>(0),
        )
    })?;
    let (last_model_row, comp_rows) = load_compaction_rows(db, session_id, max_seq)?;
    let model = decode_model_json(&last_model_row).or(header.model.clone());
    let same = |m: Option<&ModelRef>| -> bool {
        match &model {
            None => true,
            Some(model) => m.is_some_and(|m| same_model(m, model)),
        }
    };
    let can_replay = |m: &RowMsg| -> bool {
        !(m.kind == "compaction" && is_native_compaction(&m.data))
            || (same(m.data.get("model").and_then(to_model_ref).as_ref())
                && native_window_decodes(&m.data))
    };

    let mut bounds: Vec<Option<i64>> = comp_rows
        .iter()
        .filter(|(_, model_text, is_native)| {
            !*is_native || same(decode_model_json(model_text).as_ref())
        })
        .map(|(seq, _, _)| Some(*seq))
        .collect();
    bounds.push(None);

    let mut active = load_active_rows(db, session_id, max_seq, &bounds, &can_replay)?;
    if let Some((first_seq, first_msg)) = active.first_mut()
        && first_msg.kind == "compaction"
        && str_at(&first_msg.data, "status") == "completed"
    {
        let seq = *first_seq;
        hydrate_recent_text(db, session_id, seq, first_msg)?;
    }

    let native_seq = active
        .iter()
        .rev()
        .find(|(_, m)| is_native_compaction(&m.data))
        .map(|(seq, _)| *seq);
    let epoch_start = header.epoch_start.unwrap_or(i64::MAX);
    let visible: Vec<(i64, RowMsg)> = active
        .into_iter()
        .filter(|(seq, m)| {
            !(m.kind == "system" && native_seq.is_some_and(|n| *seq < n))
                && !(m.kind == "system"
                    && m.metadata()
                        .and_then(|md| md.get("notice"))
                        .and_then(Value::as_str)
                        == Some("instructions")
                    && *seq < epoch_start)
                && can_replay(m)
        })
        .collect();

    let raw_values = load_instruction_blobs(db, header.initial_values.as_ref());
    let visible_msgs: Vec<RowMsg> = visible.iter().map(|(_, m)| m.clone()).collect();
    let tool_blobs = load_tool_blob_meta(db, &visible_msgs);
    let prompt = resolve_prompt(
        model.as_ref(),
        catalog,
        &raw_values,
        include_text,
        paths,
        live,
    );
    let items = project_messages(
        &visible,
        model.as_ref().unwrap_or(&fallback_model()),
        &tool_blobs,
        paths,
    );
    let measured_prompt = items.iter().rev().find_map(|e| match e {
        EpochItem::Step { prompt, .. } => Some(*prompt),
        _ => None,
    });
    Ok(Prepared {
        session_id: session_id.to_string(),
        through_seq: non_neg(max_seq.map(|s| json!(s)).as_ref()),
        compaction_count: comp_rows.len() as i64,
        model,
        prompt,
        items,
        measured_prompt: measured_prompt.unwrap_or(0),
    })
}

fn fallback_model() -> ModelRef {
    ModelRef {
        id: "unknown".into(),
        provider_id: "unknown".into(),
        variant: None,
    }
}

fn native_window_decodes(data: &Value) -> bool {
    data.get("native")
        .and_then(|n| n.get("messages"))
        .is_some_and(|v| crate::session::history::decode_window(v).is_some())
        || data
            .get("providerContext")
            .is_some_and(|v| crate::session::history::decode_window(v).is_some())
}

// ---------------------------------------------------------------------------------------------
// Public entry points

pub fn get(
    db: &Database,
    paths: &GlobalPaths,
    input: Input,
    live: Option<LivePrompt>,
    catalog: Option<CatalogLookup>,
    buffer: Option<&oc_config::schema::CompactionBuffer>,
) -> Result<Info> {
    let p = load_and_prepare(
        db,
        paths,
        &input.session_id,
        input.include_text,
        live.as_ref(),
        catalog,
    )?;
    let (limit, trigger, reserve) = resolve_window_limits(p.model.as_ref(), catalog, buffer);
    let attr = attribute_epoch(&p.items, &p.prompt, input.top_items.unwrap_or(12));
    let last_step = items_last_step(&p.items);
    let system: Vec<PromptPart> = p
        .prompt
        .system
        .iter()
        .map(|s| PromptPart {
            label: s.label.clone(),
            source: s.source.clone(),
            chars: s.chars,
            tokens: s.tokens,
            text: s.text.clone(),
        })
        .collect();
    Ok(Info {
        session_id: p.session_id.clone(),
        through_seq: p.through_seq,
        compacted: p.compaction_count > 0,
        compaction_count: p.compaction_count,
        estimated_total: attr.estimated_total,
        window: Window {
            measured: last_step.map(|s| s.0).unwrap_or(0),
            limit,
            compaction_trigger: trigger,
            reserve,
            last_output: last_step.map(|s| s.1).unwrap_or(0),
            last_reasoning: last_step.map(|s| s.2).unwrap_or(0),
            model: p.model.clone(),
        },
        cache: attr.cache,
        media: attr.media,
        prompt: Prompt {
            source: p.prompt.source,
            system,
            tools: p.prompt.tools.clone(),
        },
        buckets: attr.buckets,
        steps: attr.steps,
    })
}

fn items_last_step(items: &[EpochItem]) -> Option<(i64, i64, i64)> {
    items.iter().rev().find_map(|e| match e {
        EpochItem::Step {
            prompt,
            output,
            reasoning,
            ..
        } => Some((*prompt, *output, *reasoning)),
        _ => None,
    })
}

pub fn raw(
    db: &Database,
    paths: &GlobalPaths,
    input: RawInput,
    live: Option<LivePrompt>,
    catalog: Option<CatalogLookup>,
) -> Result<RawInfo> {
    let keep = input.include_prompt;
    let p = load_and_prepare(db, paths, &input.session_id, keep, live.as_ref(), catalog)?;
    let mut parts: Vec<RawPart> = Vec::new();
    let mut offset: i64 = 0;
    let push = |parts: &mut Vec<RawPart>, offset: &mut i64, draft: RawDraft| {
        let tokens = draft.tokens.max(0);
        let chars = draft.chars.max(0);
        parts.push(RawPart {
            index: parts.len() as i64,
            slot: draft.slot,
            wire: draft.wire,
            role: draft.role,
            category: draft.category,
            title: draft.title,
            chars,
            tokens,
            offset_tokens: *offset,
            meta: draft.meta,
            r#ref: draft.r#ref,
            text: draft.text,
        });
        *offset += tokens;
    };
    for s in &p.prompt.system {
        push(
            &mut parts,
            &mut offset,
            RawDraft {
                slot: RawSlot::System,
                wire: s.wire.clone(),
                role: RawRole::System,
                category: s.category,
                title: s.label.clone(),
                chars: s.chars,
                tokens: s.tokens,
                r#ref: Some(s.r#ref.clone()),
                meta: None,
                text: if keep { s.text.clone() } else { None },
            },
        );
    }
    if !p.prompt.tools.is_empty() {
        let n = p.prompt.tools.len();
        let text = if keep {
            let inner: Vec<String> = p
                .prompt
                .tools
                .iter()
                .filter_map(|t| t.text.clone())
                .collect();
            Some(format!("[{}]", inner.join(",")))
        } else {
            None
        };
        let chars = text
            .as_ref()
            .map(|t| js_len(t) as i64)
            .unwrap_or_else(|| tools_len(&p.prompt.tools));
        push(
            &mut parts,
            &mut offset,
            RawDraft {
                slot: RawSlot::Tools,
                wire: "tools.definitions[]".into(),
                role: RawRole::Tools,
                category: BucketID::CmCatalog,
                title: format!("Tool definitions ({n})"),
                chars,
                tokens: estimate_tokens(chars, 3.5),
                r#ref: Some(ItemRef::new(ItemRefKind::Tools)),
                meta: Some(format!("{n} {}", if n == 1 { "tool" } else { "tools" })),
                text,
            },
        );
    }
    for it in &p.items {
        if let EpochItem::Wire { part, .. } = it {
            push(&mut parts, &mut offset, (**part).clone());
        }
    }
    Ok(RawInfo {
        session_id: p.session_id.clone(),
        through_seq: p.through_seq,
        source: p.prompt.source,
        model: p.model.clone(),
        measured_prompt: p.measured_prompt,
        parts,
    })
}
