//! Attribution-level context usage processing.

use std::collections::HashMap;

use super::wire::{EpochItem, IfEmpty, WireDir, take_utf16};
use super::{
    Bucket, BucketID, BucketItem, Cache, CacheTokens, ItemRef, ItemRefKind, Media, MediaDim,
    PromptPart, PromptSource, Step, estimate_tokens,
};

// ---------------------------------------------------------------------------------------------
// Attribution (`attributeEpoch`)

#[derive(Debug, Clone)]
pub(super) struct Slice {
    pub(super) wire: String,
    pub(super) label: String,
    pub(super) source: String,
    pub(super) category: BucketID,
    pub(super) chars: i64,
    pub(super) tokens: i64,
    pub(super) text: Option<String>,
    pub(super) r#ref: ItemRef,
}

#[derive(Debug, Clone)]
pub(super) struct ResolvedPrompt {
    pub(super) source: PromptSource,
    pub(super) system: Vec<Slice>,
    pub(super) tools: Vec<PromptPart>,
}

#[derive(Debug, Clone)]
struct MutItem {
    id: String,
    label: String,
    tokens: i64,
    chars: i64,
    r#ref: Option<ItemRef>,
    in_tok: i64,
    out_tok: i64,
}

#[derive(Debug, Clone, Default)]
struct MutBucket {
    tokens: i64,
    count: i64,
    in_tok: i64,
    out_tok: i64,
    items: Vec<MutItem>,
}

pub(super) struct Attribution {
    pub(super) estimated_total: i64,
    pub(super) buckets: Vec<Bucket>,
    pub(super) steps: Vec<Step>,
    pub(super) media: Media,
    pub(super) cache: Cache,
}

pub(super) fn tools_len(tools: &[PromptPart]) -> i64 {
    if tools.is_empty() {
        0
    } else {
        tools.iter().map(|t| t.chars).sum::<i64>() + tools.len() as i64 + 1
    }
}

fn bucket_pos(buckets: &[(BucketID, MutBucket)], id: BucketID) -> Option<usize> {
    buckets.iter().position(|(b, _)| *b == id)
}

fn commit_item(
    buckets: &mut Vec<(BucketID, MutBucket)>,
    merged: &mut HashMap<String, usize>,
    pending: &mut Vec<(BucketID, i64)>,
    top: &mut (i64, String),
    seq_counter: &mut i64,
    ev: &EpochItem,
    tokens: i64,
) {
    if tokens <= 0 {
        return;
    }
    let EpochItem::Wire { part, extra } = ev else {
        return;
    };
    let pos = match bucket_pos(buckets, part.category) {
        Some(pos) => pos,
        None => {
            buckets.push((part.category, MutBucket::default()));
            buckets.len() - 1
        }
    };
    buckets[pos].1.tokens += tokens;
    if extra.is_cm && extra.dir == Some(WireDir::In) {
        buckets[pos].1.in_tok += tokens;
    }
    if extra.is_cm && extra.dir == Some(WireDir::Out) {
        buckets[pos].1.out_tok += tokens;
    }
    let hit = extra.gid.as_ref().and_then(|gid| merged.get(gid).copied());
    match hit {
        Some(item_pos) => {
            let it = &mut buckets[pos].1.items[item_pos];
            it.tokens += tokens;
            it.chars += part.chars;
            if extra.dir == Some(WireDir::In) {
                it.in_tok += tokens;
            }
            if extra.dir == Some(WireDir::Out) {
                it.out_tok += tokens;
            }
        }
        None => {
            *seq_counter += 1;
            let id = extra
                .gid
                .clone()
                .unwrap_or_else(|| format!("item:{seq_counter}"));
            let item_pos = buckets[pos].1.items.len();
            buckets[pos].1.items.push(MutItem {
                id: id.clone(),
                label: part.title.clone(),
                tokens,
                chars: part.chars,
                r#ref: part.r#ref.clone(),
                in_tok: if extra.dir == Some(WireDir::In) {
                    tokens
                } else {
                    0
                },
                out_tok: if extra.dir == Some(WireDir::Out) {
                    tokens
                } else {
                    0
                },
            });
            buckets[pos].1.count += 1;
            if extra.gid.is_some() {
                merged.insert(id, item_pos);
            }
        }
    }
    match pending.iter_mut().find(|(c, _)| *c == part.category) {
        Some((_, v)) => *v += tokens,
        None => pending.push((part.category, tokens)),
    }
    if tokens > top.0 {
        top.0 = tokens;
        top.1 = part.title.clone();
    }
}

/// The buckets being filled, and the categories and largest item of the step being committed.
struct Tally {
    buckets: Vec<(BucketID, MutBucket)>,
    merged: HashMap<String, usize>,
    pending: Vec<(BucketID, i64)>,
    top: (i64, String),
    seq_counter: i64,
}

impl Tally {
    fn new() -> Self {
        Tally {
            buckets: Vec::new(),
            merged: HashMap::new(),
            pending: Vec::new(),
            top: (-1i64, String::new()),
            seq_counter: 0,
        }
    }

    fn commit(&mut self, ev: &EpochItem, tokens: i64) {
        commit_item(
            &mut self.buckets,
            &mut self.merged,
            &mut self.pending,
            &mut self.top,
            &mut self.seq_counter,
            ev,
            tokens,
        );
    }

    /// Commits a step's pending wire items, scaled to the step's prompt delta when their estimates are within 0.3x
    /// to 3x of it (the last item takes the remainder), else at their estimates.
    fn commit_step(&mut self, pending_evs: &[&EpochItem], is_first: bool, delta: i64) {
        let est_sum: i64 = pending_evs
            .iter()
            .map(|e| match e {
                EpochItem::Wire { part, .. } => part.tokens,
                _ => 0,
            })
            .sum();
        let ratio = if !is_first && delta > 0 && est_sum > 0 {
            delta as f64 / est_sum as f64
        } else {
            1.0
        };
        let use_delta = !is_first && delta > 0 && est_sum > 0 && (0.3..=3.0).contains(&ratio);
        let mut rem = delta;
        let count = pending_evs.len();
        for (idx, pe) in pending_evs.iter().enumerate() {
            let tok = if use_delta {
                if idx == count - 1 {
                    rem.max(0)
                } else {
                    match pe {
                        EpochItem::Wire { part, .. } => {
                            (part.tokens as f64 * ratio + 0.5).floor() as i64
                        }
                        _ => 0,
                    }
                }
            } else {
                match pe {
                    EpochItem::Wire { part, .. } => part.tokens,
                    _ => 0,
                }
            };
            rem -= tok;
            self.commit(pe, tok);
        }
    }

    /// The category that took the most of the step, else the baseline for a first step with a system prompt.
    fn primary(&self, baseline: bool) -> Option<BucketID> {
        let mut primary: Option<BucketID> = None;
        let mut best: i64 = -1;
        for (cat, tok) in &self.pending {
            if *tok > best {
                primary = Some(*cat);
                best = *tok;
            }
        }
        if primary.is_none() && baseline {
            primary = Some(BucketID::Baseline);
        }
        primary
    }
}

fn ensure_bucket(buckets: &mut Vec<(BucketID, MutBucket)>, id: BucketID) -> usize {
    match bucket_pos(buckets, id) {
        Some(pos) => pos,
        None => {
            buckets.push((id, MutBucket::default()));
            buckets.len() - 1
        }
    }
}

/// The resolved system prompt's slices and the tool definitions, ahead of any message.
fn seed_prompt_buckets(buckets: &mut Vec<(BucketID, MutBucket)>, prompt: &ResolvedPrompt) {
    for (i, s) in prompt.system.iter().enumerate() {
        if s.tokens <= 0 {
            continue;
        }
        let pos = ensure_bucket(buckets, s.category);
        let b = &mut buckets[pos].1;
        b.tokens += s.tokens;
        b.count += 1;
        b.items.push(MutItem {
            id: format!("sys:{i}:{}", s.source),
            label: s.label.clone(),
            tokens: s.tokens,
            chars: s.chars,
            r#ref: Some(s.r#ref.clone()),
            in_tok: 0,
            out_tok: 0,
        });
    }
    if !prompt.tools.is_empty() {
        let chars = tools_len(&prompt.tools);
        let tokens = estimate_tokens(chars, 3.5);
        if tokens > 0 {
            let pos = ensure_bucket(buckets, BucketID::CmCatalog);
            let b = &mut buckets[pos].1;
            b.tokens += tokens;
            b.count += 1;
            b.items.push(MutItem {
                id: "tools".into(),
                label: format!("Tool definitions ({})", prompt.tools.len()),
                tokens,
                chars,
                r#ref: Some(ItemRef::new(ItemRefKind::Tools)),
                in_tok: 0,
                out_tok: 0,
            });
        }
    }
}

/// A shrinking prompt dropped earlier reasoning: scales the reasoning bucket down by the shortfall.
fn shrink_reasoning(buckets: &mut [(BucketID, MutBucket)], delta: i64) {
    if let Some((_, rsn)) = buckets.iter_mut().find(|(b, _)| *b == BucketID::Reasoning)
        && rsn.tokens > 0
    {
        let keep = (rsn.tokens + delta).max(0);
        let scale = keep as f64 / rsn.tokens as f64;
        rsn.tokens = keep;
        for it in rsn.items.iter_mut() {
            it.tokens = (it.tokens as f64 * scale + 0.5).floor() as i64;
        }
        rsn.items.retain(|it| it.tokens > 0);
        rsn.count = rsn.items.len() as i64;
    }
}

/// The non-empty buckets, largest first, each with its `top_items` largest items.
fn build_buckets(buckets: Vec<(BucketID, MutBucket)>, top_items: usize) -> Vec<Bucket> {
    let mut built: Vec<Bucket> = buckets
        .into_iter()
        .filter(|(_, b)| b.tokens > 0)
        .map(|(id, b)| {
            let mut items: Vec<BucketItem> = b
                .items
                .iter()
                .map(|it| BucketItem {
                    id: it.id.clone(),
                    label: it.label.clone(),
                    tokens: it.tokens,
                    chars: it.chars,
                    r#ref: it.r#ref.clone(),
                    in_tok: (id == BucketID::Codemode && it.in_tok > 0).then_some(it.in_tok),
                    out_tok: (id == BucketID::Codemode && it.out_tok > 0).then_some(it.out_tok),
                })
                .collect();
            items.sort_by_key(|i| std::cmp::Reverse(i.tokens));
            items.truncate(top_items);
            Bucket {
                id,
                tokens: b.tokens,
                count: b.count,
                items,
                in_tok: (id == BucketID::Codemode && b.in_tok > 0).then_some(b.in_tok),
                out_tok: (id == BucketID::Codemode && b.out_tok > 0).then_some(b.out_tok),
            }
        })
        .collect();
    built.sort_by_key(|b| std::cmp::Reverse(b.tokens));
    built
}

pub(super) fn attribute_epoch(
    items: &[EpochItem],
    prompt: &ResolvedPrompt,
    top_items: i64,
) -> Attribution {
    let top_items = top_items.max(0) as usize;
    let mut tally = Tally::new();
    seed_prompt_buckets(&mut tally.buckets, prompt);

    let last_idx = items
        .iter()
        .rposition(|e| matches!(e, EpochItem::Step { .. }));
    let upto = last_idx.map(|i| i + 1).unwrap_or(items.len());
    let mut steps: Vec<Step> = Vec::new();
    let mut pending_evs: Vec<&EpochItem> = Vec::new();
    let mut dims: Vec<MediaDim> = Vec::new();
    let mut prev_prompt: Option<i64> = None;
    let mut last_cache = (0i64, 0i64, 0i64);
    let mut tot_in: i64 = 0;
    let mut tot_cr: i64 = 0;
    let mut tot_cw: i64 = 0;
    let mut misses: i64 = 0;
    let mut media_count: i64 = 0;
    let mut media_bytes: i64 = 0;

    for ev in &items[..upto] {
        match ev {
            EpochItem::Wire { part, extra } => {
                if let Some(media) = &extra.media {
                    media_count += 1;
                    media_bytes += media.bytes;
                    if let Some(dim) = &media.dim {
                        dims.push(dim.clone());
                    }
                }
                if part.tokens > 0 {
                    pending_evs.push(ev);
                }
            }
            EpochItem::Step {
                seq,
                message_id,
                prompt: ev_prompt,
                input,
                output,
                reasoning,
                cache_read,
                cache_write,
            } => {
                let is_first = prev_prompt.is_none();
                let delta = if is_first {
                    *ev_prompt
                } else {
                    ev_prompt - prev_prompt.expect("is_first is false so prev_prompt is Some")
                };
                if !is_first && delta < 0 {
                    shrink_reasoning(&mut tally.buckets, delta);
                }
                tally.commit_step(&pending_evs, is_first, delta);
                let primary = tally.primary(is_first && !prompt.system.is_empty());
                let label = take_utf16(
                    &std::mem::take(&mut tally.top.1).if_empty(if is_first {
                        "initial request".into()
                    } else {
                        "continuation".into()
                    }),
                    64,
                );
                steps.push(Step {
                    seq: *seq,
                    message_id: message_id.clone(),
                    prompt: *ev_prompt,
                    input: *input,
                    output: *output,
                    reasoning: *reasoning,
                    cache_read: *cache_read,
                    cache_write: *cache_write,
                    delta,
                    primary,
                    label,
                });
                tot_in += input;
                tot_cr += cache_read;
                tot_cw += cache_write;
                if steps.len() > 1
                    && *ev_prompt > 0
                    && (*cache_read as f64) / (*ev_prompt as f64) < 0.5
                {
                    misses += 1;
                }
                prev_prompt = Some(*ev_prompt);
                last_cache = (*input, *cache_read, *cache_write);
                tally.pending.clear();
                pending_evs = Vec::new();
                tally.top = (-1, String::new());
            }
        }
    }
    if last_idx.is_none() {
        let evs: Vec<&EpochItem> = pending_evs.clone();
        for pe in evs {
            let tok = match pe {
                EpochItem::Wire { part, .. } => part.tokens,
                _ => 0,
            };
            tally.commit(pe, tok);
        }
    }

    let built = build_buckets(tally.buckets, top_items);
    let steps = if steps.len() > 200 {
        steps.split_off(steps.len() - 200)
    } else {
        steps
    };
    Attribution {
        estimated_total: built.iter().map(|b| b.tokens).sum(),
        buckets: built,
        steps,
        media: Media {
            count: media_count,
            bytes: media_bytes,
            dims: (!dims.is_empty()).then_some(dims),
        },
        cache: Cache {
            last: CacheTokens {
                input: last_cache.0,
                cache_read: last_cache.1,
                cache_write: last_cache.2,
            },
            session: CacheTokens {
                input: tot_in,
                cache_read: tot_cr,
                cache_write: tot_cw,
            },
            misses,
        },
    }
}
