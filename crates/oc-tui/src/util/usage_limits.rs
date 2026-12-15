//! OpenCode Console usage limits (`tui/src/util/usage-limits.ts`): which workspace limits apply to a
//! model, how close it is to them, and how limits and refusals read.

use crate::api::types::{ModelInfo, ProviderInfo, SessionError};
use crate::util::locale;
use serde::{Deserialize, Serialize};

/// `UsageLimits.Info`: the limits of the OpenCode Console workspace a location is signed in to.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Info {
    #[serde(default)]
    pub workspace: Workspace,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go: Option<serde_json::Value>,
    #[serde(default)]
    pub budgets: Vec<Budget>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "usageURL", default)]
    pub usage_url: String,
}

/// `UsageLimits.Budget`: a monthly spend limit the workspace sets on the member.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Budget {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub limit: f64,
    #[serde(default)]
    pub spent: f64,
    /// `each` or `combined`.
    #[serde(default)]
    pub scope: String,
    /// `set` or `model`.
    #[serde(default)]
    pub per: String,
    /// `all` or `models`.
    #[serde(default)]
    pub coverage: String,
    #[serde(default)]
    pub models: Vec<BudgetModel>,
    #[serde(default)]
    pub vendors: Vec<String>,
    #[serde(
        rename = "inputPriceAtLeast",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub input_price_at_least: Option<f64>,
    #[serde(default)]
    pub picked: bool,
    #[serde(default)]
    pub shared: bool,
    #[serde(rename = "resetsAt", default)]
    pub resets_at: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BudgetModel {
    #[serde(rename = "providerID", default)]
    pub provider_id: String,
    #[serde(rename = "modelID", default)]
    pub model_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spent: Option<f64>,
}

/// One limit on a model: what has been spent against it and what is left.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelLimit {
    pub budget: Budget,
    pub spent: f64,
    pub left: f64,
}

/// What a model has left: the limit closest to running out sets it.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelUsage {
    pub left: f64,
    pub reached: bool,
    pub resets_at: f64,
    /// Every limit on the model, the one that sets `left` first.
    pub limits: Vec<ModelLimit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Plenty,
    Low,
    Out,
    Reached,
}

/// OpenCode Console serves the model, so the workspace's limits can apply; OpenCode Go bills its own allowance.
pub fn served_by_console(provider: Option<&ProviderInfo>) -> bool {
    provider
        .is_some_and(|p| p.integration_id.as_deref() == Some("opencode") && p.id != "opencode-go")
}

fn limit(budget: &Budget, spent: f64) -> ModelLimit {
    ModelLimit {
        budget: budget.clone(),
        spent,
        left: (budget.limit - spent).max(0.0),
    }
}

/// The limits on a paid model, or nothing when none applies; free models stay usable whatever is spent.
pub fn model_usage(
    info: &Info,
    model: &ModelInfo,
    provider: Option<&ProviderInfo>,
) -> Option<ModelUsage> {
    if model.free() {
        return None;
    }
    let mut limits: Vec<ModelLimit> = info
        .budgets
        .iter()
        .filter_map(|budget| {
            if budget.coverage == "all" {
                return served_by_console(provider).then(|| limit(budget, budget.spent));
            }
            let entry = budget
                .models
                .iter()
                .find(|m| m.provider_id == model.provider_id && m.model_id == model.id)?;
            Some(limit(
                budget,
                if budget.per == "model" {
                    entry.spent.unwrap_or(0.0)
                } else {
                    budget.spent
                },
            ))
        })
        .collect();
    // `toSorted` is stable.
    limits.sort_by(|a, b| {
        a.left
            .partial_cmp(&b.left)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let binding = limits.first()?;
    Some(ModelUsage {
        left: binding.left,
        reached: limits.iter().any(|l| l.spent >= l.budget.limit),
        resets_at: limits
            .iter()
            .map(|l| l.budget.resets_at)
            .fold(f64::INFINITY, f64::min),
        limits,
    })
}

/// `low`: what's left won't cover three requests that fill the model's context; `out`: not one.
pub fn usage_level(usage: &ModelUsage, model: &ModelInfo) -> Level {
    if usage.reached || usage.left <= 0.0 {
        return Level::Reached;
    }
    let request =
        (model.limit.context / 1_000_000.0) * model.cost.first().map(|c| c.input).unwrap_or(0.0);
    if usage.left < request {
        return Level::Out;
    }
    if usage.left < request * 3.0 {
        return Level::Low;
    }
    Level::Plenty
}

/// Dollars as limits read: whole amounts without cents, and a sliver as "<$0.01" rather than "$0.00".
pub fn format_dollars(value: f64) -> String {
    if value > 0.0 && value < 0.01 {
        return "<$0.01".into();
    }
    if value.fract() == 0.0 && value.is_finite() {
        let sign = if value < 0.0 { "-" } else { "" };
        return format!("{sign}${}", locale::grouped(value.abs() as i64));
    }
    if value < 0.0 {
        format!("-{}", locale::usd(-value))
    } else {
        locale::usd(value)
    }
}

/// When limits reset: the day, with the time unless it is midnight here, or just the time when that is today.
pub fn format_reset(at: f64) -> String {
    format_reset_at(at, locale::now_ms())
}

pub fn format_reset_at(at: f64, now: i64) -> String {
    use chrono::{Local, TimeZone, Timelike};
    let Some(date) = Local.timestamp_millis_opt(at as i64).single() else {
        return "Invalid Date".into();
    };
    let time = date.format("%-I:%M %p").to_string();
    if locale::date_string(at as i64) == locale::date_string(now) {
        return format!("{time} today");
    }
    let day = date.format("%b %-d").to_string();
    if date.hour() == 0 && date.minute() == 0 {
        day
    } else {
        format!("{day}, {time}")
    }
}

fn body(error: Option<&SessionError>) -> &str {
    error
        .and_then(|e| e.response.as_ref())
        .map(|r| r.body.as_str())
        .unwrap_or("")
}

fn capture(re: &str, text: &str) -> Option<String> {
    regex::Regex::new(re)
        .ok()?
        .captures(text)
        .map(|c| c[1].to_string())
}

/// When a refused request's limit resets: OpenCode Console names it `resetsAt` in every protocol's error envelope.
pub fn refusal_reset(error: Option<&SessionError>) -> Option<f64> {
    js_date_parse(&capture(r#""resetsAt"\s*:\s*"([^"]+)""#, body(error))?)
}

/// When a refused request may retry, from its `retry-after` counted from `base`; nothing past 45 days, as a bad header.
pub fn retry_reset(error: Option<&SessionError>, base: i64) -> Option<f64> {
    let delay = error?.retry_after_ms?;
    if !delay.is_finite() || !(0.0..=45.0 * 86_400_000.0).contains(&delay) {
        return None;
    }
    Some(base as f64 + delay)
}

/// Which Go limit refused a request (5 hour, weekly or monthly).
pub fn go_limit_name(error: Option<&SessionError>) -> Option<String> {
    capture(r#""limitName"\s*:\s*"([^"]+)""#, body(error))
}

/// The OpenCode Console Go page for the workspace a Go usage limit names.
pub fn go_limit_link(error: Option<&SessionError>) -> String {
    match capture(
        r#""workspace"\s*:\s*"((?:org|wrk)_[A-Za-z0-9_-]+)""#,
        body(error),
    ) {
        Some(w) => format!("https://opencode.ai/console/{w}/go"),
        None => "https://opencode.ai/console".into(),
    }
}

/// Who spends from a limit and, when it pools spend across models, which ones.
pub fn limit_scope(budget: &Budget, workspace: Option<&str>) -> String {
    let who = if budget.scope == "each" {
        "Only you".to_string()
    } else if budget.shared {
        format!("Everyone in {}", workspace.unwrap_or("the workspace"))
    } else {
        "You and others".to_string()
    };
    if budget.per == "model" {
        return who;
    }
    format!("{who} · {}", limit_models(budget))
}

fn limit_models(budget: &Budget) -> String {
    if budget.coverage == "all" {
        return "All models".into();
    }
    let vendors = (!budget.vendors.is_empty()).then(|| list(&budget.vendors));
    let price = budget
        .input_price_at_least
        .map(|p| format!("{} per 1M", format_dollars(p)));
    match (vendors, price) {
        (Some(v), Some(p)) => format!("{v} models over {p}"),
        (Some(v), None) => format!("All {v} models"),
        (None, Some(p)) => format!("Models over {p}"),
        (None, None) => {
            let names: Vec<&str> = budget.models.iter().map(|m| m.name.as_str()).collect();
            if names.len() > 3 {
                format!("{} +{} more", names[..3].join(", "), names.len() - 3)
            } else {
                names.join(", ")
            }
        }
    }
}

/// `Intl.ListFormat("en-US", { style: "long", type: "conjunction" })`.
fn list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

/// `Date.parse` for the ISO forms an error envelope carries: date-only strings are UTC, date-times
/// without an offset are local time.
pub fn js_date_parse(s: &str) -> Option<f64> {
    use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone};
    let s = s.trim();
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(d.timestamp_millis() as f64);
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(n) = NaiveDateTime::parse_from_str(s, fmt) {
            return Local
                .from_local_datetime(&n)
                .earliest()
                .map(|d| d.timestamp_millis() as f64);
        }
    }
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Some(d.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis() as f64);
    }
    None
}

#[cfg(test)]
mod tests;
