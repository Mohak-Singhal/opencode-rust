//! The stats report: totals, cost, models and tools sections.

use super::*;

pub fn render(stats: &Value, o: &Options) -> String {
    let p = palette();
    let primary = format!("1;{}", p.primary);
    let tools = stats.get("tools").cloned().unwrap_or(Value::Null);
    let tool_totals = (tools.get("mode").and_then(Value::as_str) != Some("none"))
        .then(|| tools.get("totals").cloned().unwrap_or(Value::Null));
    let terminal = tool_totals
        .as_ref()
        .map(|t| n(t, "/succeeded") + n(t, "/failed"))
        .unwrap_or(0.0);
    let rate = match &tool_totals {
        Some(t) if terminal > 0.0 => Some(n(t, "/succeeded") / terminal * 100.0),
        _ => None,
    };
    let sessions = n(stats, "/sessions");
    let subagents = n(stats, "/subagents");
    let mut session_line = metric(sessions, "session", &p, o.color);
    if subagents > 0.0 {
        session_line.push_str(&format!(
            " · {}",
            metric(subagents, "subagent", &p, o.color)
        ));
    }
    let tool_summary = match (&tool_totals, rate) {
        (None, _) => "tool stats unavailable".to_string(),
        (_, None) => "no tool calls".to_string(),
        (_, Some(r)) => format!(
            "{} tool success",
            style(&format_percent(r), &primary, o.color)
        ),
    };
    let details = o.models || o.tools || o.cost;
    let empty = sessions == 0.0 && n(stats, "/prompts") == 0.0 && n(stats, "/steps") == 0.0;
    let heading = format!(
        "{} {}",
        style("opencode-rs stats", &primary, o.color),
        style(&format!("· {} · {}", o.label, o.scope), "2", o.color)
    );
    let mut lines: Vec<String> = if details {
        vec![style(&format!("{} · {}", o.label, o.scope), "2", o.color)]
    } else if empty {
        vec![
            heading,
            String::new(),
            style("no activity in this range", "2", o.color),
            String::new(),
            style("opencode.ai", "2", o.color),
        ]
    } else {
        let streak = n(stats, "/streak");
        let mut l = vec![heading, String::new()];
        l.extend(render_activity(stats, o.color, o.width, &p));
        l.push(String::new());
        l.push(session_line);
        l.push(format!(
            "{} · {} · {}",
            metric(n(stats, "/prompts"), "prompt", &p, o.color),
            metric(n(stats, "/steps"), "step", &p, o.color),
            metric(
                total_tokens(stats.get("tokens").unwrap_or(&Value::Null)),
                "token",
                &p,
                o.color
            )
        ));
        l.push(format!(
            "{tool_summary} · {} · best streak {} day{}",
            metric(n(stats, "/activeDays"), "active day", &p, o.color),
            style(&(streak as i64).to_string(), &primary, o.color),
            if streak == 1.0 { "" } else { "s" }
        ));
        l.push(String::new());
        l.push(style("opencode.ai", "2", o.color));
        l
    };
    if o.cost {
        push_cost_section(&mut lines, stats);
    }

    if o.models {
        push_models_section(&mut lines, stats, o);
    }

    if o.tools {
        push_tools_section(&mut lines, o, &tools);
    }

    lines.join(EOL)
}

fn push_cost_section(lines: &mut Vec<String>, stats: &Value) {
    lines.push(String::new());
    let input = n(stats, "/tokens/input")
        + n(stats, "/tokens/cache/read")
        + n(stats, "/tokens/cache/write");
    let cached = if input == 0.0 {
        0.0
    } else {
        n(stats, "/tokens/cache/read") / input * 100.0
    };
    let row = |l: &str, v: String| format!("  {l:<20}{v}");
    lines.push("COST & TOKENS".into());
    lines.push(row("cost", format!("${:.2}", n(stats, "/cost"))));
    lines.push(row("input", format_number(n(stats, "/tokens/input"))));
    lines.push(row("output", format_number(n(stats, "/tokens/output"))));
    lines.push(row(
        "reasoning",
        format_number(n(stats, "/tokens/reasoning")),
    ));
    lines.push(row(
        "cache read",
        format_number(n(stats, "/tokens/cache/read")),
    ));
    lines.push(row(
        "cache write",
        format_number(n(stats, "/tokens/cache/write")),
    ));
    lines.push(row("cached input", format_percent(cached)));
}

fn push_models_section(lines: &mut Vec<String>, stats: &Value, o: &Options) {
    lines.push(String::new());
    let models = stats
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if models.is_empty() {
        lines.extend(["MODELS".to_string(), "  no model usage".to_string()]);
    } else {
        let shown = &models[..models.len().min(o.limit)];
        let more = models.len() - shown.len();
        lines.push("MODELS".into());
        let label = |m: &Value| {
            let variant = m
                .pointer("/model/variant")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty());
            format!(
                "{}/{}{}",
                m.pointer("/model/providerID")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                m.pointer("/model/id").and_then(Value::as_str).unwrap_or(""),
                variant.map(|v| format!("#{v}")).unwrap_or_default()
            )
        };
        if o.width < 68 {
            for m in shown {
                lines.push(truncate(&label(m), o.width));
                lines.push(format!(
                    "  {} tokens · {} steps · ${:.2}",
                    format_number(total_tokens(m.get("tokens").unwrap_or(&Value::Null))),
                    format_number(n(m, "/steps")),
                    n(m, "/cost")
                ));
            }
        } else {
            lines.push(table_row("model", "tokens", "steps", "cost"));
            for m in shown {
                lines.push(table_row(
                    &label(m),
                    &format_number(total_tokens(m.get("tokens").unwrap_or(&Value::Null))),
                    &format_number(n(m, "/steps")),
                    &format!("${:.2}", n(m, "/cost")),
                ));
            }
        }
        if more > 0 {
            lines.push(String::new());
            lines.push(format!(
                "+{} more model{}",
                grouped(more as i64),
                if more == 1 { "" } else { "s" }
            ));
        }
    }
}

fn push_tools_section(lines: &mut Vec<String>, o: &Options, tools: &Value) {
    lines.push(String::new());
    if tools.get("mode").and_then(Value::as_str) != Some("detail") {
        lines.extend([
            "TOOL RELIABILITY".to_string(),
            "  tool details unavailable".to_string(),
        ]);
    } else {
        let usage = tools
            .get("usage")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if usage.is_empty() {
            lines.extend([
                "TOOL RELIABILITY".to_string(),
                "  no tool calls".to_string(),
            ]);
        } else {
            let shown = &usage[..usage.len().min(o.limit)];
            let more = usage.len() - shown.len();
            lines.push("TOOL RELIABILITY".into());
            let err = |t: &Value| {
                let terminal = n(t, "/succeeded") + n(t, "/failed");
                if terminal == 0.0 {
                    "-".to_string()
                } else {
                    format_percent(n(t, "/failed") / terminal * 100.0)
                }
            };
            let p50 = |t: &Value| {
                t.get("durationP50")
                    .and_then(Value::as_f64)
                    .map(format_duration)
                    .unwrap_or_else(|| "-".into())
            };
            let name = |t: &Value| {
                t.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            };
            if o.width < 68 {
                for t in shown {
                    lines.push(truncate(&name(t), o.width));
                    lines.push(format!(
                        "  {} calls · {} error · {} p50",
                        format_number(n(t, "/calls")),
                        err(t),
                        p50(t)
                    ));
                }
            } else {
                lines.push(table_row("tool", "calls", "error", "p50"));
                for t in shown {
                    lines.push(table_row(
                        &name(t),
                        &format_number(n(t, "/calls")),
                        &err(t),
                        &p50(t),
                    ));
                }
            }
            lines.push(String::new());
            lines.push(format!(
                "{} finished calls · {} unfinished",
                format_number(n(&tools, "/totals/succeeded") + n(&tools, "/totals/failed")),
                format_number(n(&tools, "/totals/unfinished"))
            ));
            if more > 0 {
                lines.push(format!(
                    "+{} more tool{}",
                    grouped(more as i64),
                    if more == 1 { "" } else { "s" }
                ));
            }
        }
    }
}
