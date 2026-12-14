//! Turn metrics (bounds, duration, tokens per second) and retry/rate-limit notices.

use super::rows::is_legacy;
use super::{RCtx, pad, s};
use crate::api::types::{Message, SessionError};
use crate::ui::text::{Click, SLine, Wrap, wrap};

/// Index of the input message of the turn that contains `idx` (scanning back to the last `idle`).
pub fn turn_bounds(messages: &[Message], idx: usize, legacy: bool) -> Option<usize> {
    let mut input: Option<usize> = None;
    for i in (0..idx).rev() {
        let m = &messages[i];
        if m.kind == "idle" {
            return input;
        }
        if m.kind != "user" && m.kind != "synthetic" {
            continue;
        }
        if legacy {
            return Some(i);
        }
        input = Some(i);
    }
    input
}

pub fn turn_duration(m: &Message, messages: &[Message]) -> i64 {
    let idx = messages.iter().position(|x| x.id == m.id);
    turn_duration_at(m, messages, idx, is_legacy(messages))
}

pub(super) fn turn_duration_at(
    m: &Message,
    messages: &[Message],
    idx: Option<usize>,
    legacy: bool,
) -> i64 {
    let Some(done) = m.time.completed else {
        return 0;
    };
    let idx = idx.unwrap_or(messages.len());
    let start = turn_bounds(messages, idx, legacy)
        .map(|i| messages[i].time.created)
        .unwrap_or(m.time.created);
    (done - start).max(0)
}

pub fn turn_tps(m: &Message, messages: &[Message]) -> Option<f64> {
    let idx = messages.iter().position(|x| x.id == m.id)?;
    turn_tps_at(messages, idx, is_legacy(messages))
}

/// `turnSteps`: the assistant steps of the turn that ends at `idx`.
fn turn_steps(messages: &[Message], idx: usize, legacy: bool) -> Vec<&Message> {
    let end = idx + 1;
    let start = turn_bounds(messages, end, legacy)
        .map(|i| i as isize)
        .unwrap_or(-1);
    messages[((start + 1) as usize)..end]
        .iter()
        .filter(|x| x.kind == "assistant")
        .collect()
}

/// `SessionTurn.tokensPerSecond`: output and reasoning tokens per second while the provider streamed them. Each step
/// counts from its first streamed token (2.3.0) to the end of the response body; steps recorded before
/// `time.firstToken` existed count from request dispatch.
pub(super) fn turn_tps_at(messages: &[Message], idx: usize, legacy: bool) -> Option<f64> {
    let steps = turn_steps(messages, idx, legacy);
    let durations: Vec<i64> = steps
        .iter()
        .filter_map(|s| {
            s.time
                .streamed
                .map(|st| (st - s.time.first_token.unwrap_or(s.time.created)).max(0))
        })
        .collect();
    if steps.is_empty() || durations.len() != steps.len() {
        return None;
    }
    let out: f64 = steps
        .iter()
        .map(|s| {
            s.tokens
                .as_ref()
                .map(|t| t.output + t.reasoning)
                .unwrap_or(0.0)
        })
        .sum();
    let d: i64 = durations.iter().sum();
    if out <= 0.0 || d <= 0 {
        return None;
    }
    Some(out / (d as f64 / 1000.0))
}

/// Seconds left on a scheduled retry, as the footer shows them (`Retrying in Ns`).
pub fn retry_secs(at: i64, now: i64) -> i64 {
    ((at - now) as f64 / 1000.0).ceil().max(0.0) as i64
}

/// `useLimitNotice`: why a turn stopped at a usage limit or for lack of credits, and how to keep going.
pub struct LimitNotice {
    pub title: String,
    pub body: String,
    pub key: Option<String>,
    pub link: Option<(String, String)>,
}

pub fn limit_notice(ctx: &RCtx, m: &Message, error: &SessionError) -> Option<LimitNotice> {
    use crate::util::usage_limits as ul;
    let reset = ul::refusal_reset(Some(error))
        .or_else(|| ul::retry_reset(Some(error), m.time.completed.unwrap_or(m.time.created)));
    let resets = reset
        .map(|r| format!("Resets {}. ", ul::format_reset_at(r, ctx.now)))
        .unwrap_or_default();
    let model = m.model.clone().unwrap_or_default();
    let name = ctx
        .models
        .iter()
        .find(|x| x.provider_id == model.provider_id && x.id == model.id)
        .map(|x| x.name.clone())
        .unwrap_or_else(|| model.id.clone());
    let key = Some(ctx.models_key.clone());
    match error.kind.as_str() {
        "provider.go-limit" => {
            let title = [
                "OpenCode Go".to_string(),
                ul::go_limit_name(Some(error)).unwrap_or_default(),
                "usage limit reached".into(),
            ]
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
            Some(LimitNotice {
                title,
                body: format!("{resets}Switch to a free model with"),
                key,
                link: Some((
                    "Or turn on Extra Usage on your Go page to keep going now:".into(),
                    ul::go_limit_link(Some(error)),
                )),
            })
        }
        "provider.model-budget-limit" => Some(LimitNotice {
            title: format!("{name} usage limit reached"),
            body: format!("{resets}Switch model with"),
            key,
            link: None,
        }),
        "provider.budget-limit" => Some(LimitNotice {
            title: "Usage limit reached".into(),
            body: format!("{resets}Paid models are paused. Switch to a free model with"),
            key,
            link: None,
        }),
        _ if error.status == Some(402)
            && ul::served_by_console(ctx.providers.iter().find(|p| p.id == model.provider_id)) =>
        {
            Some(LimitNotice {
                title: format!(
                    "{} is out of credits",
                    ctx.usage
                        .and_then(|u| u.workspace.name.clone())
                        .unwrap_or_else(|| "Your workspace".into())
                ),
                body: "Paid models are paused until an admin adds credits in OpenCode Console."
                    .into(),
                key: None,
                link: None,
            })
        }
        _ => None,
    }
}

/// `UsageLimitNotice`: a box at margin 2 with a left `┃` border in `border.base`, padded 1 left, top and bottom.
pub fn limit_notice_lines(ctx: &RCtx, n: &LimitNotice) -> Vec<SLine> {
    let th = ctx.t();
    let w = ctx.width.saturating_sub(4).max(1);
    let bar = || vec![pad(2), s("┃", th.border), pad(1)];
    let mut out = vec![SLine::new(bar())];
    for l in wrap(&[s(n.title.clone(), th.text.base)], w, Wrap::Word) {
        out.push(SLine::new(l).prefixed(&bar()));
    }
    let mut body = vec![s(n.body.clone(), th.text.muted)];
    if let Some(k) = &n.key {
        body.push(s(" ", th.text.muted));
        body.push(s(k.clone(), th.text.base));
        body.push(s(" to continue.", th.text.muted));
    }
    for l in wrap(&body, w, Wrap::Word) {
        out.push(SLine::new(l).prefixed(&bar()));
    }
    if let Some((label, href)) = &n.link {
        out.push(SLine::new(bar()));
        for l in wrap(&[s(label.clone(), th.text.muted)], w, Wrap::Word) {
            out.push(SLine::new(l).prefixed(&bar()));
        }
        let click = Some(Click::Custom(format!("open-url:{href}")));
        for l in crate::app::integration::wrap_opentui(href, w) {
            out.push(
                SLine::new(vec![s(l, th.text.base)])
                    .prefixed(&bar())
                    .on_click(click.clone()),
            );
        }
    }
    out.push(SLine::new(bar()));
    out
}
