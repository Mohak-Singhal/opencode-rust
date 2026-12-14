//! Loading-level context usage processing.

use std::collections::{HashMap, HashSet};

use oc_schema::types::ModelRef;
use oc_storage::Database;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

use super::{
    CatalogLookup, Error, Info, Input, ItemRef, ItemRefKind, LivePrompt, Prompt, PromptPart,
    PromptSource, RawInfo, RawInput, RawPart, RawRole, RawSlot, Result, Window,
};
use crate::context_usage::attribution::{ResolvedPrompt, Slice, attribute_epoch, tools_len};
use crate::context_usage::classify::{
    BucketID, GlobalPaths, bucket_for_source, estimate_tokens, is_global_agents_path, js_len,
    prompt_chars_per_token,
};
use crate::context_usage::wire::{
    BlobMeta, EpochItem, RawDraft, RowMsg, is_native_compaction, is_tool_file_ref, non_neg,
    project_messages, ref_hash, safe_json, same_model, str_at, to_model_ref,
};

fn optimize_base(model: &ModelRef, model_name: &str, tools: &[String]) -> String {
    let identity = crate::prompt::ModelIdentity {
        id: &model.id,
        name: model_name,
        provider_id: &model.provider_id,
    };
    let tool_refs: Vec<&str> = tools.iter().map(String::as_str).collect();
    crate::prompt::system_parts(None, &tool_refs, &identity, "")
        .first()
        .cloned()
        .unwrap_or_default()
}

fn identity_text(model_name: &str, model: &ModelRef) -> String {
    format!(
        "# Your Model\n- Name: {model_name}\n- Provider ID: {}\n- Model ID: {}",
        model.provider_id, model.id
    )
}

fn split_blocks(text: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("\n\nInstructions from: ") {
        let cut = at + 2;
        blocks.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    blocks.push(rest);
    blocks
}

fn is_file_entry(v: &Value) -> bool {
    v.is_object()
        && v.get("path").is_some_and(Value::is_string)
        && v.get("content").is_some_and(Value::is_string)
}

// Prompt resolution (`resolvePrompt`).
fn resolve_prompt(
    model: Option<&ModelRef>,
    catalog: Option<CatalogLookup>,
    raw_values: &std::collections::BTreeMap<String, Value>,
    keep: bool,
    paths: &GlobalPaths,
    live: Option<&LivePrompt>,
) -> ResolvedPrompt {
    let model_name: Option<String> = model.map(|m| {
        catalog
            .and_then(|c| c(m))
            .map(|lite| lite.name)
            .unwrap_or_else(|| m.id.clone())
    });
    let agent_system = live
        .and_then(|l| l.agent_system.clone())
        .filter(|s| !s.is_empty());
    let tool_names: Vec<String> = match live {
        Some(l) => l.tools.iter().map(|t| t.name.clone()).collect(),
        None => {
            if raw_values.contains_key("core/codemode") {
                vec!["execute".into()]
            } else {
                Vec::new()
            }
        }
    };
    let tool_refs: Vec<&str> = tool_names.iter().map(String::as_str).collect();
    let raw_base = agent_system
        .clone()
        .unwrap_or_else(|| crate::prompt::render(crate::prompt::SYSTEM, &tool_refs));
    let base_text = if agent_system.is_some() {
        raw_base.clone()
    } else if let Some(model) = &model {
        optimize_base(
            model,
            model_name.as_deref().unwrap_or(model.id.as_str()),
            &tool_names,
        )
    } else {
        raw_base.clone()
    };
    let base_src = if agent_system.is_some() {
        format!(
            "agent/{}",
            live.map(|l| l.agent_id.as_str()).unwrap_or_default()
        )
    } else if base_text != raw_base {
        "core/system-model".into()
    } else {
        "core/system".into()
    };

    let mut slices = SystemSlices {
        system: Vec::new(),
        keep,
        paths,
        slot: 0,
    };
    if !base_text.is_empty() {
        let label = if agent_system.is_some() {
            format!(
                "Agent prompt: {}",
                live.map(|l| l.agent_id.as_str()).unwrap_or_default()
            )
        } else if base_text != raw_base && model.is_some() {
            format!("Model system prompt ({})", model.unwrap().id)
        } else {
            "Base harness prompt".into()
        };
        slices.add(
            "system[0]".into(),
            &base_src,
            label,
            BucketID::Baseline,
            &base_text,
            ItemRef::system(&base_src),
        );
    }
    if let (Some(model), Some(name)) = (model, &model_name) {
        let id_text = identity_text(name, model);
        let wire = format!("system[{}]", slices.system.len());
        slices.add(
            wire,
            "plugin/identity",
            "Model identity".into(),
            BucketID::Baseline,
            &id_text,
            ItemRef::system("plugin/identity"),
        );
    }

    slices.slot = slices.system.len();
    match live {
        Some(l) => {
            for (key, text) in &l.rendered {
                slices.push_instr(key, text);
            }
        }
        None => push_raw_instructions(&mut slices, raw_values),
    }

    let tools = live_tools(live, keep);
    ResolvedPrompt {
        source: if live.is_some() {
            PromptSource::Live
        } else {
            PromptSource::Estimated
        },
        system: slices.system,
        tools,
    }
}

/// The system prompt's slices as they are resolved, each at the wire slot it is sent in.
struct SystemSlices<'p> {
    system: Vec<Slice>,
    keep: bool,
    paths: &'p GlobalPaths,
    /// The wire slot of the instruction slices.
    slot: usize,
}

impl SystemSlices<'_> {
    fn add(
        &mut self,
        wire: String,
        source: &str,
        label: String,
        category: BucketID,
        text: &str,
        r#ref: ItemRef,
    ) {
        let tokens = estimate_tokens(js_len(text) as i64, prompt_chars_per_token(source));
        self.system.push(Slice {
            wire,
            source: source.to_string(),
            label,
            category,
            chars: js_len(text) as i64,
            tokens,
            text: self.keep.then(|| text.to_string()),
            r#ref,
        });
    }

    /// One instruction source; AGENTS-style instruction files split into a slice per file.
    fn push_instr(&mut self, key: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        let wire = format!("system[{}] · {key}", self.slot);
        if key == "core/instructions" || key == "core/cwd-instructions" {
            for block in split_blocks(text) {
                if block.is_empty() {
                    continue;
                }
                let line = block.lines().next().unwrap_or_default();
                let file = line
                    .strip_prefix("Instructions from: ")
                    .map(|f| f.trim().to_string())
                    .unwrap_or_default();
                let cat = if !file.is_empty() && is_global_agents_path(&file, self.paths) {
                    BucketID::AgentsGlobal
                } else {
                    BucketID::AgentsLocal
                };
                self.add(
                    wire.clone(),
                    key,
                    if file.is_empty() {
                        key.into()
                    } else {
                        file.clone()
                    },
                    cat,
                    block,
                    ItemRef::instruction(key, (!file.is_empty()).then_some(file)),
                );
            }
            return;
        }
        let (label, name) = if let Some(rest) = key.strip_prefix("api/") {
            (rest.to_string(), Some(rest.to_string()))
        } else {
            (key.strip_prefix("core/").unwrap_or(key).to_string(), None)
        };
        self.add(
            wire,
            key,
            label,
            bucket_for_source(key),
            text,
            ItemRef::instruction(key, name),
        );
    }
}

/// Without a live prompt: the stored instruction values, rendered as the runner would send them.
fn push_raw_instructions(
    slices: &mut SystemSlices<'_>,
    raw_values: &std::collections::BTreeMap<String, Value>,
) {
    for (key, val) in raw_values {
        if key == "core/codemode"
            && let Ok(summary) =
                serde_json::from_value::<oc_codemode::catalog::Summary>(val.clone())
        {
            let rendered = oc_codemode::catalog::render(&summary);
            slices.push_instr(key, &rendered);
            continue;
        }
        if key == "core/instructions" || key == "core/cwd-instructions" {
            let files: Vec<&Value> = match val {
                Value::Array(a) => a.iter().filter(|v| is_file_entry(v)).collect(),
                v if is_file_entry(v) => vec![v],
                _ => Vec::new(),
            };
            if !files.is_empty() {
                let text = files
                    .iter()
                    .map(|f| {
                        format!(
                            "Instructions from: {}\n{}",
                            str_at(f, "path"),
                            str_at(f, "content")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                slices.push_instr(key, &text);
                continue;
            }
        }
        let text = match val {
            Value::String(s) => s.clone(),
            other => safe_json(other),
        };
        slices.push_instr(key, &text);
    }
}

/// The live prompt's tool definitions as sent.
fn live_tools(live: Option<&LivePrompt>, keep: bool) -> Vec<PromptPart> {
    match live {
        Some(l) => l
            .tools
            .iter()
            .filter_map(|t| {
                let text = format!(
                    "{{\"name\":{},\"description\":{},\"inputSchema\":{}}}",
                    safe_json(&json!(t.name)),
                    safe_json(&json!(t.description)),
                    safe_json(&t.input_schema),
                );
                if text.is_empty() {
                    return None;
                }
                Some(PromptPart {
                    label: t.name.clone(),
                    source: format!("tool/{}", t.name),
                    chars: js_len(&text) as i64,
                    tokens: estimate_tokens(js_len(&text) as i64, 3.5),
                    text: keep.then_some(text),
                })
            })
            .collect(),
        None => Vec::new(),
    }
}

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

fn decode_rows(
    db: &Database,
    rows: &mut Vec<(i64, String, String, String)>,
) -> Result<Vec<(i64, RowMsg)>> {
    let meta: HashMap<String, oc_storage::stored::Meta> =
        db.with(|c| oc_storage::stored::keep_refs(c, rows))?;
    let mut out = Vec::new();
    for (seq, id, kind, data) in rows.drain(..) {
        let mut value: Value =
            serde_json::from_str(&data).map_err(|_| Error::MessageDecode(id.clone()))?;
        if kind == "user"
            && let Some(files) = value.get_mut("files").and_then(Value::as_array_mut)
        {
            oc_storage::stored::describe(files, &meta);
        }
        out.push((
            seq,
            RowMsg {
                id,
                kind,
                data: value,
            },
        ));
    }
    Ok(out)
}

fn fetch_rows(
    db: &Database,
    session_id: &str,
    from: Option<i64>,
    to: Option<i64>,
) -> Result<Vec<(i64, RowMsg)>> {
    let mut rows: Vec<(i64, String, String, String)> = db.with(|c| {
        let mut s = c.prepare(
            "SELECT seq, id, type, data FROM session_message WHERE session_id = ?1 \
             AND (?2 IS NULL OR seq >= ?2) AND (?3 IS NULL OR seq <= ?3) ORDER BY seq ASC",
        )?;
        s.query_map(rusqlite::params![session_id, from, to], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
    })?;
    decode_rows(db, &mut rows)
}

fn load_instruction_blobs(
    db: &Database,
    initial: Option<&Value>,
) -> std::collections::BTreeMap<String, Value> {
    let mut out = std::collections::BTreeMap::new();
    let Some(Value::Object(entries)) = initial else {
        return out;
    };
    for (key, hash) in entries {
        let Some(hash) = hash.as_str() else { continue };
        let value: Option<Option<String>> = db
            .with(|c| {
                c.query_row(
                    "SELECT value FROM instruction_blob WHERE hash = ?",
                    [hash],
                    |r| r.get(0),
                )
                .optional()
            })
            .unwrap_or(None);
        if let Some(Some(text)) = value
            && let Ok(v) = serde_json::from_str::<Value>(&text)
        {
            out.insert(key.clone(), v);
        }
    }
    out
}

fn load_tool_blob_meta(db: &Database, msgs: &[RowMsg]) -> HashMap<String, BlobMeta> {
    let mut hashes: HashSet<String> = HashSet::new();
    for m in msgs {
        if m.kind != "assistant" {
            continue;
        }
        let Some(content) = m.field("content").as_array() else {
            continue;
        };
        for p in content {
            if p.get("type").and_then(Value::as_str) != Some("tool") {
                continue;
            }
            let state = p.get("state");
            let status = state.and_then(|s| s.get("status")).and_then(Value::as_str);
            if !matches!(status, Some("completed") | Some("error")) {
                continue;
            }
            if let Some(items) = state
                .and_then(|s| s.get("content"))
                .and_then(Value::as_array)
            {
                for c in items.iter().filter(|c| is_tool_file_ref(c)) {
                    hashes.insert(ref_hash(&str_at(c, "uri")));
                }
            }
        }
    }
    let mut meta: HashMap<String, BlobMeta> = HashMap::new();
    if hashes.is_empty() {
        return meta;
    }
    let list: Vec<&String> = hashes.iter().collect();
    for chunk in list.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        type BlobMetaRow = (String, i64, Option<i64>, Option<i64>, String);
        let rows: Vec<BlobMetaRow> = db
            .with(|c| {
                let mut s = c.prepare(&format!(
                    "SELECT hash, bytes, width, height, mime FROM blob WHERE hash IN ({placeholders})"
                ))?;
                s.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default();
        for (hash, bytes, width, height, mime) in rows {
            meta.insert(
                hash,
                BlobMeta {
                    bytes,
                    width,
                    height,
                    mime,
                },
            );
        }
    }
    meta
}

fn hydrate_recent_text(
    db: &Database,
    session_id: &str,
    first_seq: i64,
    first: &mut RowMsg,
) -> Result<()> {
    let keep_id = first
        .metadata()
        .and_then(|m| m.get("keepID"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if !keep_id.starts_with("msg_") {
        return Ok(());
    }
    let start: Option<i64> = db.with(|c| {
        c.query_row(
            "SELECT seq FROM session_message WHERE session_id = ? AND id = ?",
            [session_id, keep_id.as_str()],
            |r| r.get::<_, i64>(0),
        )
        .optional()
    })?;
    let Some(start) = start else {
        return Ok(());
    };
    let rows = fetch_rows(db, session_id, Some(start), Some(first_seq - 1))?;
    let recent = rows
        .iter()
        .filter(|(seq, _)| *seq < first_seq)
        .map(|(_, m)| {
            oc_schema::Message::from_row(&m.id, &m.kind, &m.data.to_string())
                .map(|typed| crate::recent_text::message_to_text(&typed))
                .unwrap_or_default()
        })
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if let Some(obj) = first.data.as_object_mut() {
        let entry = obj
            .entry("metadata".to_string())
            .or_insert_with(|| json!({}));
        if let Some(md) = entry.as_object_mut() {
            md.insert("recent".into(), Value::String(recent));
        }
    }
    Ok(())
}

/// What the loader reads from `session_v2` and `instruction_state`.
struct SessionHeader {
    model: Option<ModelRef>,
    epoch_start: Option<i64>,
    initial_values: Option<Value>,
}

/// The last assistant model text and the completed compactions (newest first) up to `max_seq`.
type CompactionRows = (Option<String>, Vec<(i64, Option<String>, bool)>);

fn load_header(db: &Database, session_id: &str) -> Result<SessionHeader> {
    let header: Option<SessionHeader> = db.with(|c| {
        c.query_row(
            "SELECT session.model, state.epoch_start, state.initial_values \
             FROM session_v2 AS session \
             LEFT JOIN instruction_state AS state ON state.session_id = session.id \
             WHERE session.id = ?",
            [session_id],
            |r| {
                let model_text: Option<String> = r.get(0)?;
                let initial_text: Option<String> = r.get(2)?;
                Ok(SessionHeader {
                    model: model_text
                        .as_deref()
                        .and_then(|t| serde_json::from_str::<Value>(t).ok())
                        .and_then(|v| to_model_ref(&v)),
                    epoch_start: r.get(1)?,
                    initial_values: initial_text
                        .as_deref()
                        .and_then(|t| serde_json::from_str::<Value>(t).ok()),
                })
            },
        )
        .optional()
    })?;
    header.ok_or_else(|| Error::NotFound(session_id.to_string()))
}

fn load_compaction_rows(
    db: &Database,
    session_id: &str,
    max_seq: Option<i64>,
) -> Result<CompactionRows> {
    Ok(match max_seq {
        None => (None, Vec::new()),
        Some(hi) => {
            let last: Option<String> = db
                .with(|c| {
                    c.query_row(
                        "SELECT json_extract(data, '$.model') FROM session_message \
                         WHERE session_id = ? AND seq <= ? AND type = 'assistant' \
                         ORDER BY seq DESC LIMIT 1",
                        rusqlite::params![session_id, hi],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .optional()
                })?
                .flatten();
            let comps: Vec<(i64, Option<String>, bool)> = db.with(|c| {
                    let mut s = c.prepare(
                        "SELECT seq, json_extract(data, '$.model'), \
                         coalesce(json_extract(data, '$.native.messages'), json_extract(data, '$.providerContext')) IS NOT NULL \
                         FROM session_message WHERE session_id = ? AND seq <= ? AND type = 'compaction' \
                         AND json_extract(data, '$.status') = 'completed' ORDER BY seq DESC",
                    )?;
                    s.query_map(rusqlite::params![session_id, hi], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()
                })?;
            (last, comps)
        }
    })
}

fn decode_model_json(text: &Option<String>) -> Option<ModelRef> {
    text.as_deref()
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .and_then(|v| to_model_ref(&v))
}

/// The rows after the newest compaction bound whose window can be replayed (all rows when none can).
fn load_active_rows(
    db: &Database,
    session_id: &str,
    max_seq: Option<i64>,
    bounds: &[Option<i64>],
    can_replay: &dyn Fn(&RowMsg) -> bool,
) -> Result<Vec<(i64, RowMsg)>> {
    let mut active: Vec<(i64, RowMsg)> = Vec::new();
    if let Some(hi) = max_seq {
        for bound in bounds {
            let rows = fetch_rows(db, session_id, *bound, Some(hi))?;
            if bound.is_some() {
                match rows.first() {
                    Some((_, first)) if can_replay(first) => {}
                    _ => continue,
                }
            }
            active = rows;
            break;
        }
    }
    Ok(active)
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
