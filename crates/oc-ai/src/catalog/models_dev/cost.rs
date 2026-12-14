//! Release-date parsing and cost normalization: base, context-tier, mode and multiplier pricing.

use super::decode::{Factor, SourceCost, SourceMode, SourceModel, cache_write};
use crate::catalog::types::{Cost, CostCache, CostTier};
use crate::json::Object;
use indexmap::IndexMap;
use serde_json::Value;

/// `Date.parse(date)` for the formats models.dev uses; `0` when unparseable.
pub fn released(date: &str) -> f64 {
    use chrono::{NaiveDate, NaiveDateTime, TimeZone, Utc};
    let date = date.trim();
    let utc_date = |y: i32, m: u32, d: u32| {
        NaiveDate::from_ymd_opt(y, m, d).map(|nd| {
            Utc.from_utc_datetime(&nd.and_hms_opt(0, 0, 0).expect("midnight is a valid time"))
                .timestamp_millis() as f64
        })
    };
    let parts: Vec<&str> = date.split('-').collect();
    let all_digits = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit());
    match parts.as_slice() {
        [y] if y.len() == 4 && all_digits(y) => {
            return utc_date(y.parse().expect("y is four ASCII digits"), 1, 1).unwrap_or(0.0);
        }
        [y, m] if y.len() == 4 && m.len() == 2 && all_digits(y) && all_digits(m) => {
            return utc_date(
                y.parse().expect("y and m are ASCII digits"),
                m.parse().expect("m is two ASCII digits"),
                1,
            )
            .unwrap_or(0.0);
        }
        [y, m, d]
            if y.len() == 4
                && m.len() == 2
                && d.len() == 2
                && all_digits(y)
                && all_digits(m)
                && all_digits(d) =>
        {
            return utc_date(
                y.parse().expect("y, m and d are ASCII digits"),
                m.parse().expect("m is two ASCII digits"),
                d.parse().expect("d is two ASCII digits"),
            )
            .unwrap_or(0.0);
        }
        _ => {}
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(date) {
        return dt.timestamp_millis() as f64;
    }
    // Date-time forms without an offset are local time in JavaScript.
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(date, format)
            && let Some(local) = chrono::Local.from_local_datetime(&naive).earliest()
        {
            return local.timestamp_millis() as f64;
        }
    }
    0.0
}

fn zero_cost() -> Cost {
    Cost {
        tier: None,
        input: 0.0,
        output: 0.0,
        cache: CostCache {
            read: 0.0,
            write: 0.0,
        },
    }
}

/// `{context: {gt | gte}}` as the only condition: a context tier of that size.
fn context_size(when: &Object) -> Option<f64> {
    if when.len() != 1 {
        return None;
    }
    let context = when.get("context")?.as_object()?;
    let gt = match context.get("gt") {
        None => None,
        Some(v) => Some(v.as_f64()?),
    };
    let gte = match context.get("gte") {
        None => None,
        Some(v) => Some(v.as_f64()?),
    };
    gt.or(gte)
}

/// `cost(input)`: only per-token text prices are kept: per-image, per-second and similar prices have no
/// place in opencode's cost yet. Context overrides become tiers; other conditions (service tier, time of
/// day…) are left out.
pub(super) fn cost(input: Option<&SourceCost>) -> Vec<Cost> {
    let per_token = |unit: &Option<String>| unit.as_deref().is_none_or(|u| u == "token");
    let (Some(text_input), Some(text_output)) = (
        input.and_then(|c| c.input.as_ref()),
        input.and_then(|c| c.output.as_ref()),
    ) else {
        return vec![zero_cost()];
    };
    if !per_token(&text_input.unit) || !per_token(&text_output.unit) {
        return vec![zero_cost()];
    }
    let base = Cost {
        tier: None,
        input: text_input.price,
        output: text_output.price,
        cache: CostCache {
            read: text_input
                .cache
                .as_ref()
                .and_then(|c| c.read)
                .unwrap_or(0.0),
            write: cache_write(text_input.cache.as_ref()).unwrap_or(0.0),
        },
    };
    // An override merges field by field, so a tier keeps every base price it doesn't set.
    let mut tiers: IndexMap<u64, Cost> = IndexMap::new();
    let tier = |when: &Object, tiers: &mut IndexMap<u64, Cost>| -> Option<u64> {
        let size = context_size(when)?;
        let key = size.to_bits();
        tiers.entry(key).or_insert_with(|| Cost {
            tier: Some(CostTier::context(size as i64)),
            ..base.clone()
        });
        Some(key)
    };
    for o in &text_input.overrides {
        let Some(key) = tier(&o.when, &mut tiers) else {
            continue;
        };
        let entry = tiers.get_mut(&key).expect("tier() inserted this key");
        entry.input = o.price.unwrap_or(entry.input);
        entry.cache = CostCache {
            read: o
                .cache
                .as_ref()
                .and_then(|c| c.read)
                .unwrap_or(entry.cache.read),
            write: cache_write(o.cache.as_ref()).unwrap_or(entry.cache.write),
        };
    }
    for o in &text_output.overrides {
        let Some(key) = tier(&o.when, &mut tiers) else {
            continue;
        };
        let entry = tiers.get_mut(&key).expect("tier() inserted this key");
        entry.output = o.price.unwrap_or(entry.output);
    }
    let mut out = vec![base];
    out.extend(tiers.into_values());
    out
}

/// `factorAt(factor, path)`: prices an object factor doesn't name keep factor 1.
fn factor_at(factor: &Factor, path: &[&str]) -> f64 {
    let mut node = Some(factor);
    for key in path {
        node = match node {
            Some(Factor::Map(entries)) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            other => other,
        };
    }
    match node {
        None => 1.0,
        Some(Factor::Num(n)) => *n,
        // A cache write factor is keyed by TTL; opencode keeps the first one.
        Some(Factor::Map(entries)) => match entries.first() {
            Some((_, Factor::Num(n))) => *n,
            _ => 1.0,
        },
    }
}

/// `Math.round(x)`: rounds half up.
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// `modeCost`: a mode without its own cost takes the base prices scaled by its service tier's multiplier
/// (the mode name by default). The base context tiers are kept unscaled.
pub(super) fn mode_cost(
    model: &SourceModel,
    base: &[Cost],
    name: &str,
    mode: &SourceMode,
) -> Vec<Cost> {
    let tiers = base.iter().skip(1).cloned();
    if let Some(cost_) = &mode.cost {
        return std::iter::once(cost(Some(cost_)).remove(0))
            .chain(tiers)
            .collect();
    }
    let tier = mode.service_tier.as_deref().unwrap_or(name);
    // A tier's multiplier may only hold for some dates (an introductory price); the one for today is used.
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let factor = model.cost.as_ref().and_then(|c| {
        c.multipliers
            .iter()
            .find(|(when, _)| multiplier_applies(when, tier, &today))
    });
    let (Some((_, factor)), Some(default)) = (factor, base.first()) else {
        return base.to_vec();
    };
    let scale = |price: f64, path: &[&str]| js_round(price * factor_at(factor, path) * 1e10) / 1e10;
    let scaled = Cost {
        tier: None,
        input: scale(default.input, &["text", "input", "price"]),
        output: scale(default.output, &["text", "output", "price"]),
        cache: CostCache {
            read: scale(default.cache.read, &["text", "input", "cache", "read"]),
            write: scale(default.cache.write, &["text", "input", "cache", "write"]),
        },
    };
    std::iter::once(scaled).chain(tiers).collect()
}

/// Whether a cost multiplier's `when` holds for `tier` on `today` (`YYYY-MM-DD`): only `service_tier` and `date`
/// conditions, `service_tier.equals` naming the tier, and every bound of an ISO `date` range (compared as strings).
fn multiplier_applies(when: &Object, tier: &str, today: &str) -> bool {
    if !when
        .keys()
        .all(|key| key == "service_tier" || key == "date")
    {
        return false;
    }
    // `Schema.Struct({ equals: Schema.optional(Schema.String) })`.
    let equals = match when.get("service_tier") {
        Some(Value::Object(condition)) => match condition.get("equals") {
            Some(Value::String(equals)) => Some(equals.as_str()),
            _ => None,
        },
        _ => None,
    };
    if equals != Some(tier) {
        return false;
    }
    let Some(date) = when.get("date") else {
        return true;
    };
    let Some(range) = date.as_object() else {
        return false;
    };
    let mut bounds = [None, None, None, None];
    for (slot, key) in ["lt", "lte", "gt", "gte"].iter().enumerate() {
        match range.get(*key) {
            None => {}
            Some(Value::String(value)) => bounds[slot] = Some(value.as_str()),
            Some(_) => return false,
        }
    }
    let [lt, lte, gt, gte] = bounds;
    // JavaScript compares strings by UTF-16 code units; ISO dates are ASCII.
    lt.is_none_or(|d| today < d)
        && lte.is_none_or(|d| today <= d)
        && gt.is_none_or(|d| today > d)
        && gte.is_none_or(|d| today >= d)
}
