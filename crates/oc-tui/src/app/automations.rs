//! The `/automations` dialog (cli-rs `dialogs/automations`, 2.5.1): the
//! current directory's project automations in one list — schedule, last run
//! and next run per row — with one automation opened in the same frame:
//! what it does, its last output, and pause/resume/run/delete actions.
//!
//! Format helpers mirror upstream's `format.rs` (schedule in words, relative
//! times, row order, offered actions); cron expressions show as written
//! after "Cron" (upstream's plain-words cron phrases are deferred).

use crate::api::AutomationInfo;
use crate::app::{App, Toast};
use crate::ui::dialog::{Dialog, Opt, Select, Size};
use chrono::{DateTime, Datelike, Local, Timelike};
use serde_json::json;

impl App {
    /// `automations.list`: opens the list and fetches the directory's rows.
    pub fn open_automations_dialog(&mut self) {
        let mut select = Select::new("Automations", vec![]);
        select.empty = Some("Loading automations…".into());
        select.no_match = Some("No automations".into());
        let d = Dialog::select("automations", select, Size::Large);
        self.open_dialog(d);
        let client = self.client.clone();
        let directory = self.location_dir();
        self.spawn(
            async move { client.automation_list(&directory).await },
            move |app, rows| {
                let Some(dialog) = app
                    .dialogs
                    .last_mut()
                    .filter(|d| d.purpose == "automations")
                else {
                    return;
                };
                match rows {
                    Ok(mut rows) => {
                        rows.sort_by(order);
                        let now = now_ms();
                        dialog.data = serde_json::to_value(&rows).unwrap_or(json!(null));
                        if let Some(sel) = dialog.sel() {
                            sel.options = rows.iter().map(|info| row_option(info, now)).collect();
                            sel.empty = Some("No automations".into());
                        }
                    }
                    Err(error) => {
                        if let Some(sel) = dialog.sel() {
                            sel.options = vec![];
                            sel.empty = Some(format!("Could not load automations: {error}"));
                        }
                    }
                }
            },
        );
    }

    /// Opens one automation: its schedule/last-run lines and last output as
    /// disabled rows, then the actions it offers.
    pub fn open_automation_detail(&mut self, info: &AutomationInfo) {
        let now = now_ms();
        let mut opts: Vec<Opt> = vec![
            info_option(schedule_line(info, now)),
            info_option(last_line(info, now)),
        ];
        if let Some(action) = action_text(&info.action) {
            opts.push(info_option(action));
        }
        if let Some(expires) = expires_line(info) {
            opts.push(info_option(expires));
        }
        if let Some(output) = output_text(info) {
            opts.push(info_option(output));
        }
        let (pause, resume, run) = offered(info);
        if pause {
            opts.push(Opt::new("Pause", "pause"));
        }
        if resume {
            opts.push(Opt::new("Resume", "resume"));
        }
        if run {
            opts.push(Opt::new("Run now", "run"));
        }
        if let Some(session) = run_session(info) {
            opts.push(Opt::new("Open last session", format!("session:{session}")));
        }
        opts.push(Opt::new("Delete", "delete"));
        let mut d = Dialog::select(
            "automation",
            Select::new(info.name.clone(), opts),
            Size::Large,
        );
        d.data = serde_json::to_value(info).unwrap_or(json!(null));
        self.open_dialog(d);
    }

    /// Runs one detail action against the server, then reopens the list.
    pub fn automation_action(&mut self, id: &str, action: &str) {
        let client = self.client.clone();
        let id = id.to_string();
        let action = action.to_string();
        self.spawn(
            async move {
                match action.as_str() {
                    "pause" => client.automation_pause(&id).await.map(|_| ()),
                    "resume" => client.automation_resume(&id).await.map(|_| ()),
                    "run" => client.automation_run(&id).await.map(|_| ()),
                    _ => client.automation_delete(&id).await,
                }
            },
            move |app, result| {
                match result {
                    Ok(()) => app.toast(Toast::new("info", "Automation updated")),
                    Err(error) => app.toast(Toast::new("error", error.to_string())),
                }
                app.open_automations_dialog();
            },
        );
    }
}

fn info_option(text: String) -> Opt {
    let mut opt = Opt::new(
        text.clone(),
        format!("info:{}", text.chars().take(24).collect::<String>()),
    );
    opt.disabled = true;
    opt
}

fn row_option(info: &AutomationInfo, now: f64) -> Opt {
    let last = last_run(info, now).unwrap_or_default();
    let next = next_run(info, now);
    let detail = [schedule(info), last, next]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    Opt::new(info.name.clone(), info.id.clone()).desc(detail)
}

pub fn now_ms() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64
}

const MINUTE: f64 = 60_000.0;
const HOUR: f64 = 60.0 * MINUTE;
const DAY: f64 = 24.0 * HOUR;
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

fn at_ms(ms: f64) -> Option<DateTime<Local>> {
    DateTime::from_timestamp_millis(ms as i64).map(|d| d.with_timezone(&Local))
}

fn short_time(dt: &DateTime<Local>) -> String {
    let hour = dt.hour();
    let (h12, ampm) = match hour {
        0 => (12, "AM"),
        1..=11 => (hour, "AM"),
        12 => (12, "PM"),
        _ => (hour - 12, "PM"),
    };
    format!("{h12}:{:02} {ampm}", dt.minute())
}

fn month_day(dt: &DateTime<Local>) -> String {
    format!("{} {}", dt.format("%b"), dt.day())
}

fn date_time(dt: &DateTime<Local>) -> String {
    format!("{}, {}", month_day(dt), short_time(dt))
}

/// `relative` in upstream format.rs: "in 12m", "3m ago", "just now", date a week out.
fn relative(at: f64, now: f64) -> String {
    let delta = at - now;
    let far = || at_ms(at).map(|d| month_day(&d)).unwrap_or_default();
    if delta > 0.0 {
        return match delta {
            d if d < HOUR => format!("in {}m", (d / MINUTE).ceil() as i64),
            d if d < DAY => format!("in {}h", (d / HOUR).floor() as i64),
            d if d < 7.0 * DAY => format!("in {}d", (d / DAY).floor() as i64),
            _ => far(),
        };
    }
    match -delta {
        ago if ago < MINUTE => "just now".to_owned(),
        ago if ago < HOUR => format!("{}m ago", (ago / MINUTE).floor() as i64),
        ago if ago < DAY => format!("{}h ago", (ago / HOUR).floor() as i64),
        ago if ago < 7.0 * DAY => format!("{}d ago", (ago / DAY).floor() as i64),
        _ => far(),
    }
}

/// `when`: relative within the hour, clock time today, weekday+time within the week.
fn when(at: f64, now: f64, full: bool) -> String {
    if at <= now {
        return "due now".to_owned();
    }
    let (Some(then), Some(today)) = (at_ms(at), at_ms(now)) else {
        return relative(at, now);
    };
    if at - now < HOUR {
        let ago = relative(at, now);
        return if full {
            format!("{ago}, at {}", short_time(&then))
        } else {
            ago
        };
    }
    let day_diff = (then.date_naive().signed_duration_since(today.date_naive())).num_days();
    match day_diff {
        0 => short_time(&then),
        1..=6 => format!(
            "{} {}",
            WEEKDAYS[then.weekday().num_days_from_sunday() as usize],
            short_time(&then)
        ),
        _ if full => date_time(&then),
        _ => month_day(&then),
    }
}

/// "Every 15 minutes", "Every hour"; unreadable durations show as written.
fn interval(every: &str) -> String {
    let every = every.trim();
    let mut words = every.split_whitespace();
    let (Some(count), Some(unit), None) = (words.next(), words.next(), words.next()) else {
        return format!("Every {every}");
    };
    let unit = match unit.to_ascii_lowercase().trim_end_matches('s') {
        "nano" | "nanosecond" => "nanosecond",
        "micro" | "microsecond" => "microsecond",
        "milli" | "millisecond" => "millisecond",
        "second" => "second",
        "minute" => "minute",
        "hour" => "hour",
        "day" => "day",
        "week" => "week",
        _ => return format!("Every {every}"),
    };
    match count.parse::<f64>() {
        Ok(1.0) => format!("Every {unit}"),
        Ok(count) if count.is_finite() && count > 0.0 => {
            format!("Every {} {unit}s", fmt_count(count))
        }
        _ => format!("Every {every}"),
    }
}

fn fmt_count(count: f64) -> String {
    if count == count.trunc() {
        format!("{}", count as i64)
    } else {
        format!("{count}")
    }
}

/// The schedule in words: "Once, Dec 2, 10:00 AM", "Every 15 minutes",
/// "Weekdays at 9:00 AM", "push from github".
pub fn schedule(info: &AutomationInfo) -> String {
    let trigger = &info.trigger;
    let ty = trigger.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match ty {
        "at" => {
            let text = trigger
                .get("at")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let instant = info
                .next_due_at
                .or_else(|| {
                    DateTime::parse_from_rfc3339(text)
                        .ok()
                        .map(|d| d.timestamp_millis() as f64)
                })
                .or(info.last_run_at);
            match instant.and_then(at_ms) {
                Some(when) => format!("Once, {}", date_time(&when)),
                None if text.is_empty() => "Once".into(),
                None => format!("Once, {text}"),
            }
        }
        "every" => interval(trigger.get("every").and_then(|v| v.as_str()).unwrap_or("")),
        "cron" => {
            let cron = trigger
                .get("cron")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            match cron_words(cron) {
                Some(phrases) => phrases.into_iter().next().unwrap_or_default(),
                None => format!("Cron {cron}"),
            }
        }
        "event" => format!(
            "{} from {}",
            trigger.get("event").and_then(|v| v.as_str()).unwrap_or(""),
            trigger.get("server").and_then(|v| v.as_str()).unwrap_or("")
        ),
        "" => "Unknown schedule".into(),
        tag => format!("On {tag}"),
    }
}

pub fn last_run(info: &AutomationInfo, now: f64) -> Option<String> {
    let at = info.last_run_at?;
    let ago = relative(at, now);
    Some(match info.last_outcome.as_deref() {
        Some("expired") => return None,
        Some("failed") => format!("failed {ago}"),
        Some("skipped") => format!("skipped {ago}"),
        Some("disabled") => format!("disabled {ago}"),
        _ => ago,
    })
}

pub fn next_run(info: &AutomationInfo, now: f64) -> String {
    match info.status.as_str() {
        "paused" => "paused".into(),
        "done" if info.last_outcome.as_deref() == Some("expired") => "expired".into(),
        "done" => "done".into(),
        "active" => info
            .next_due_at
            .map(|at| when(at, now, false))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

pub fn last_line(info: &AutomationInfo, now: f64) -> String {
    let Some(text) = last_run(info, now) else {
        return if info.run_count == 0 && info.status == "done" {
            "Never ran".into()
        } else {
            "Not run yet".into()
        };
    };
    let plain = !matches!(
        info.last_outcome.as_deref(),
        Some("failed" | "skipped" | "disabled")
    );
    let text = if plain { format!("ran {text}") } else { text };
    let mut chars = text.chars();
    let text: String = chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default();
    match info.run_count {
        0 => text,
        run => format!("{text}, on run {run}"),
    }
}

pub fn schedule_line(info: &AutomationInfo, now: f64) -> String {
    let schedule = schedule(info);
    let next = if info.status == "active" {
        match info.next_due_at {
            Some(at) => format!("next {}", when(at, now, true)),
            None => next_run(info, now),
        }
    } else {
        next_run(info, now)
    };
    if next.is_empty() {
        schedule
    } else {
        format!("{schedule} · {next}")
    }
}

/// Row order: failed-and-runnable first, then active by next run, paused, done, unknown; by name inside each.
pub fn order(a: &AutomationInfo, b: &AutomationInfo) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let rank = |info: &AutomationInfo| match info.status.as_str() {
        "done" => 3,
        _ if info.last_outcome.as_deref() == Some("failed") => 0,
        "active" => 1,
        "paused" => 2,
        _ => 4,
    };
    let next = |info: &AutomationInfo| {
        if info.status == "active" {
            info.next_due_at.unwrap_or(f64::INFINITY)
        } else {
            f64::INFINITY
        }
    };
    rank(a)
        .cmp(&rank(b))
        .then_with(|| next(a).partial_cmp(&next(b)).unwrap_or(Ordering::Equal))
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| a.id.cmp(&b.id))
}

/// The actions a row offers: pause (active), resume (paused), run now
/// (active timer triggers only), delete (always).
pub fn offered(info: &AutomationInfo) -> (bool, bool, bool) {
    let active = info.status == "active";
    let event = info.trigger.get("type").and_then(|v| v.as_str()) == Some("event");
    (active, info.status == "paused", active && !event)
}

/// What the action does, as the open view shows it.
pub fn action_text(action: &serde_json::Value) -> Option<String> {
    match action.get("type").and_then(|v| v.as_str()) {
        Some("prompt") => action
            .get("prompt")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        Some("shell") => action
            .get("command")
            .and_then(|v| v.as_str())
            .map(|c| format!("$ {c}")),
        Some("code") => action
            .get("code")
            .and_then(|v| v.as_str())
            .map(|c| format!("$ {c}")),
        _ => None,
    }
}

pub fn expires_line(info: &AutomationInfo) -> Option<String> {
    info.expires
        .and_then(at_ms)
        .map(|when| format!("Expires {}", date_time(&when)))
}

/// The session the last run used (upstream `run_session`, subset): the
/// server's delivery summary line, else a prompt target's session.
pub fn run_session(info: &AutomationInfo) -> Option<String> {
    let first = info
        .last_output
        .as_deref()
        .and_then(|output| output.lines().next())
        .unwrap_or_default();
    let summary = first
        .strip_prefix("Prompted ")
        .or_else(|| first.strip_prefix("Started subagent "));
    if let Some(id) =
        summary.filter(|id| id.starts_with("ses_") && !id.contains(char::is_whitespace))
    {
        return Some(id.to_owned());
    }
    if info.action.get("type").and_then(|v| v.as_str()) != Some("prompt") || info.run_count == 0 {
        return None;
    }
    info.action
        .get("to")
        .and_then(|to| to.get("session"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// The last output without the server's delivery-summary line.
pub fn output_text(info: &AutomationInfo) -> Option<String> {
    let output = info.last_output.as_deref()?.trim_end();
    let first = output.lines().next().unwrap_or_default();
    let delivered = first
        .strip_prefix("Prompted ses_")
        .or_else(|| first.strip_prefix("Started subagent ses_"));
    let rest = match delivered {
        Some(id) if !id.contains(char::is_whitespace) => {
            output.split_once('\n').map_or("", |(_, rest)| rest)
        }
        _ => output,
    };
    (!rest.trim().is_empty()).then(|| rest.to_owned())
}

const DAY_NAMES: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

fn clock_time(hour: u32, minute: u32) -> String {
    let (h12, ampm) = match hour {
        0 => (12, "AM"),
        1..=11 => (hour, "AM"),
        12 => (12, "PM"),
        _ => (hour - 12, "PM"),
    };
    format!("{h12}:{minute:02} {ampm}")
}

/// A five-field cron expression in words (upstream `cron_words`): phrases
/// from the fullest to the shortest. A month other than every month, and
/// hours or minutes past a short list or range, have none.
fn cron_words(cron: &str) -> Option<Vec<String>> {
    let fields: Vec<&str> = cron.split_whitespace().collect();
    let [minute, hour, day, month, weekday] = fields[..] else {
        return None;
    };
    let months = match month {
        "*" => None,
        month => Some(
            month
                .strip_prefix("*/")?
                .parse::<u32>()
                .ok()
                .filter(|every| (2..12).contains(every))?,
        ),
    };
    let (minutes, hours) = (values(minute, 59)?, values(hour, 23)?);
    let day = match day {
        "*" => None,
        day => Some(
            day.parse::<u32>()
                .ok()
                .filter(|day| (1..=31).contains(day))?,
        ),
    };
    let days = match weekday {
        "*" => None,
        field => Some(days_words(field)?).filter(|days| days != "Every day"),
    };
    let time = |hour: u32, minute: u32| clock_time(hour, minute);
    let clock = |hour: u32, minute: u32| time(hour, minute).replace(":00", "");
    if let ([minute], [hour]) = (&minutes[..], &hours[..]) {
        let (at, short) = (time(*hour, *minute), clock(*hour, *minute));
        return match (day, days) {
            (Some(_), Some(_)) => None,
            (Some(day), None) => Some(match months {
                Some(every) => vec![
                    format!("Every {every} months on day {day} at {at}"),
                    format!("Every {every} months, {} at {short}", ordinal(day)),
                    format!("Every {every} months"),
                ],
                None => vec![
                    format!("Monthly on day {day} at {at}"),
                    format!("Monthly, {} at {short}", ordinal(day)),
                ],
            }),
            (None, Some(days)) => Some(vec![
                format!("{days} at {at}"),
                format!("{days} at {short}"),
            ]),
            (None, None) => Some(vec![format!("Every day at {at}")]),
        };
    }
    if day.is_some() || months.is_some() {
        return None;
    }
    let (first, last) = (hours[0], hours[hours.len() - 1]);
    let range = hours.len() > 1 && hours.len() < 24 && last - first + 1 == hours.len() as u32;
    let mut phrases = match (&minutes[..], step(&minutes, 59), step(&hours, 23)) {
        (_, Some(1), Some(1)) => vec!["Every minute".to_owned()],
        (_, Some(every), Some(1)) => {
            vec![
                format!("Every {every} minutes"),
                format!("Every {every} min"),
            ]
        }
        ([minute], _, Some(1)) => vec![format!("Every hour at :{minute:02}"), "Hourly".to_owned()],
        ([minute], _, Some(every)) => {
            vec![
                format!("Every {every} hours at :{minute:02}"),
                format!("Every {every} hours"),
            ]
        }
        ([minute], _, _) if range => vec![
            format!(
                "Every hour at :{minute:02} from {} to {}",
                time(first, *minute),
                time(last, *minute)
            ),
            format!("Hourly, {}–{}", clock(first, *minute), clock(last, *minute)),
            "Hourly".to_owned(),
        ],
        ([minute], _, _) if hours.len() <= 6 => {
            let times: Vec<String> = hours.iter().map(|hour| time(*hour, *minute)).collect();
            let (head, tail) = times.split_at(times.len() - 1);
            let gaps: Vec<u32> = hours.windows(2).map(|pair| pair[1] - pair[0]).collect();
            let mut phrases = vec![format!("Every day at {} and {}", head.join(", "), tail[0])];
            if gaps.windows(2).all(|pair| pair[0] == pair[1]) {
                phrases.push(format!(
                    "Every {} hours from {}",
                    gaps[0],
                    clock(first, *minute)
                ));
            }
            phrases.push(format!("{} times a day", hours.len()));
            phrases
        }
        (_, Some(every), _) if range => {
            let end = minutes[minutes.len() - 1];
            vec![
                format!(
                    "Every {every} minutes from {} to {}",
                    time(first, 0),
                    time(last, end)
                ),
                format!(
                    "Every {every} min, {}–{}",
                    clock(first, 0),
                    clock(last, end)
                ),
                format!("Every {every} min"),
            ]
        }
        _ => return None,
    };
    if let Some(days) = days {
        let named = match days.as_str() {
            "Weekdays" | "Weekends" => days.to_lowercase(),
            _ => days,
        };
        let full = phrases.iter().map(|phrase| format!("{phrase} on {named}"));
        let short = phrases.iter().map(|phrase| format!("{phrase}, {named}"));
        phrases = full.chain(short).collect();
        phrases.sort_by_key(|phrase| std::cmp::Reverse(phrase.chars().count()));
    }
    Some(phrases)
}

/// The values a cron field takes from 0 to `max`: `*`, `n`, `a-b`, `*/s`, `a-b/s` and lists.
fn values(field: &str, max: u32) -> Option<Vec<u32>> {
    let mut set = vec![false; max as usize + 1];
    for part in field.split(',') {
        let (range, every) = match part.split_once('/') {
            Some((range, every)) => (range, every.parse::<u32>().ok().filter(|every| *every > 0)?),
            None => (part, 1),
        };
        let (from, to): (u32, u32) = match (range, range.split_once('-')) {
            ("*", _) => (0, max),
            (_, Some((from, to))) => (from.parse().ok()?, to.parse().ok()?),
            (single, None) => (single.parse().ok()?, single.parse().ok()?),
        };
        if from > to || to > max {
            return None;
        }
        (from..=to)
            .step_by(every as usize)
            .for_each(|value| set[value as usize] = true);
    }
    Some((0..=max).filter(|value| set[*value as usize]).collect())
}

/// The step of `values` when they run evenly from 0 to `max`, as `*/s` does.
fn step(values: &[u32], max: u32) -> Option<u32> {
    let every = match values {
        [0, next, ..] => *next,
        [0] if max == 0 => 1,
        _ => return None,
    };
    values
        .iter()
        .copied()
        .eq((0..=max).step_by(every as usize))
        .then_some(every)
}

fn ordinal(day: u32) -> String {
    let suffix = match (day % 10, day % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{day}{suffix}")
}

/// The days of a cron weekday field in words (upstream `days`), reading the
/// field as the server's cron parser does.
fn days_words(field: &str) -> Option<String> {
    let number = |text: &str| -> Option<usize> {
        text.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| text.parse().ok())
            .flatten()
    };
    let value = |text: &str| -> Option<usize> {
        let value = WEEKDAYS
            .iter()
            .position(|name| name.eq_ignore_ascii_case(text))
            .or_else(|| number(text))?;
        (value <= 7).then_some(value)
    };
    let mut set = [false; 7];
    for part in field.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (
                range,
                Some(number(step).filter(|step| (1..=7).contains(step))?),
            ),
            None => (part, None),
        };
        let (from, to) = match (range, range.split_once('-')) {
            ("*", _) => (0, 7),
            (_, Some((from, to))) => (value(from)?, value(to)?),
            (single, None) => (
                value(single)?,
                if step.is_some() { 7 } else { value(single)? },
            ),
        };
        if from > to {
            return None;
        }
        (from..=to)
            .step_by(step.unwrap_or(1))
            .for_each(|day| set[day % 7] = true);
    }
    let chosen: Vec<usize> = (0..7).filter(|index| set[*index]).collect();
    Some(match chosen[..] {
        [1, 2, 3, 4, 5] => "Weekdays".to_owned(),
        [0, 6] => "Weekends".to_owned(),
        [0, 1, 2, 3, 4, 5, 6] => "Every day".to_owned(),
        [one] => format!("{}s", DAY_NAMES[one]),
        _ => chosen
            .iter()
            .map(|index| WEEKDAYS[*index])
            .collect::<Vec<_>>()
            .join(", "),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn info(trigger: serde_json::Value, status: &str) -> AutomationInfo {
        serde_json::from_value(json!({
            "id": "aut_1", "name": "Nightly", "directory": "/work/proj",
            "trigger": trigger, "action": {"type": "prompt", "prompt": "hi", "to": {"session": "ses_x"}},
            "tz": "UTC", "status": status, "runCount": 3,
            "nextDueAt": 1_700_000_000_000.0, "lastRunAt": 1_699_000_000_000.0,
            "lastOutcome": "fired", "lastOutput": "Prompted ses_abc\nall good"
        }))
        .unwrap()
    }

    #[test]
    fn schedule_words() {
        assert_eq!(
            schedule(&info(
                json!({"type": "every", "every": "15 minutes"}),
                "active"
            )),
            "Every 15 minutes"
        );
        assert_eq!(
            schedule(&info(json!({"type": "every", "every": "1 hour"}), "active")),
            "Every hour"
        );
        assert_eq!(
            schedule(&info(
                json!({"type": "cron", "cron": "0 9 * * 1-5"}),
                "active"
            )),
            "Weekdays at 9:00 AM"
        );
        assert_eq!(
            schedule(&info(
                json!({"type": "event", "event": "push", "server": "github"}),
                "active"
            )),
            "push from github"
        );
        assert!(
            schedule(&info(
                json!({"type": "at", "at": "2023-11-14T22:13:20Z"}),
                "active"
            ))
            .starts_with("Once, Nov")
        );
    }

    #[test]
    fn relative_and_offered() {
        let now = 1_700_000_000_000.0;
        assert_eq!(relative(now + 12.0 * MINUTE, now), "in 12m");
        assert_eq!(relative(now - 3.0 * HOUR, now), "3h ago");
        assert_eq!(relative(now - 10_000.0, now), "just now");
        let paused = info(json!({"type": "every", "every": "1 day"}), "paused");
        assert_eq!(offered(&paused), (false, true, false));
        let active = info(json!({"type": "every", "every": "1 day"}), "active");
        assert_eq!(offered(&active), (true, false, true));
        let event = info(
            json!({"type": "event", "event": "push", "server": "github"}),
            "active",
        );
        assert_eq!(offered(&event), (true, false, false));
    }

    #[test]
    fn cron_words_phrases() {
        let at = |cron: &str| {
            let mut a = info(json!({"type": "cron", "cron": cron}), "active");
            a.trigger = json!({"type": "cron", "cron": cron});
            schedule(&a)
        };
        assert_eq!(at("0 9 * * 1-5"), "Weekdays at 9:00 AM");
        assert_eq!(at("*/15 * * * *"), "Every 15 minutes");
        assert_eq!(at("0 5 * * *"), "Every day at 5:00 AM");
        assert_eq!(at("30 8 1 * *"), "Monthly on day 1 at 8:30 AM");
        assert_eq!(at("0 9 * * 0"), "Sundays at 9:00 AM");
        assert_eq!(at("not a cron"), "Cron not a cron");
    }

    #[test]
    fn run_session_from_summary_and_output_trim() {
        let mut a = info(json!({"type": "every", "every": "1 day"}), "active");
        a.last_output = Some("Prompted ses_abc\nall good".into());
        assert_eq!(run_session(&a).as_deref(), Some("ses_abc"));
        assert_eq!(output_text(&a).as_deref(), Some("all good"));
        a.last_output = None;
        a.run_count = 0;
        assert_eq!(run_session(&a), None);
    }
}
