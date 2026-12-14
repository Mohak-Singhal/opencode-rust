//! `opencode stats` (`handlers/stats.ts`, `util/src/activity-calendar.ts`).

use std::time::Duration;

use chrono::{Datelike, Local, NaiveDate, TimeZone};
use oc_util::Global;
use serde_json::{Value, json};

use super::{cwd, pretty, report, server_args};
use crate::cli::parse::Input;
use crate::client::Req;
use crate::connection;
use crate::term::{EOL, write_stdout};

pub struct Range {
    pub from: Option<i64>,
    pub to: i64,
    pub label: String,
}

fn local_midnight(y: i32, m: u32, d: u32) -> i64 {
    Local
        .with_ymd_and_hms(y, m, d, 0, 0, 0)
        .earliest()
        .map(|t| t.timestamp_millis())
        .unwrap_or(0)
}

pub fn stats_range(
    days: Option<i64>,
    year: Option<i64>,
    all: bool,
    now: chrono::DateTime<Local>,
) -> Range {
    let to = now.timestamp_millis() + 1;
    if all {
        return Range {
            from: None,
            to,
            label: "all time".into(),
        };
    }
    if let Some(days) = days {
        let today = now.date_naive();
        let from_date = today - chrono::Days::new((days - 1).max(0) as u64);
        let from = local_midnight(from_date.year(), from_date.month(), from_date.day());
        let label = if days == 0 || days == 1 {
            "today".to_string()
        } else {
            format!("last {days} days")
        };
        return Range {
            from: Some(from),
            to,
            label,
        };
    }
    let current = now.year() as i64;
    let year = year.unwrap_or(current);
    Range {
        from: Some(local_midnight(year as i32, 1, 1)),
        to: if year == current {
            to
        } else {
            local_midnight(year as i32 + 1, 1, 1)
        },
        label: if year == current {
            format!("{year} so far")
        } else {
            year.to_string()
        },
    }
}

/// `Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC"`
pub fn timezone() -> String {
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim_start_matches(':').to_string();
        if !tz.is_empty() {
            return tz;
        }
    }
    if let Ok(link) = std::fs::read_link("/etc/localtime") {
        let s = link.display().to_string();
        if let Some(i) = s.find("zoneinfo/") {
            return s[i + 9..].to_string();
        }
    }
    if let Ok(s) = std::fs::read_to_string("/etc/timezone") {
        let s = s.trim();
        if !s.is_empty() {
            return s.to_string();
        }
    }
    "UTC".into()
}

pub async fn run(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let inner = async {
        let days = input.int("days");
        let year = input.int("year");
        let all = input.flag("all");
        if [days.is_some(), year.is_some(), all]
            .iter()
            .filter(|b| **b)
            .count()
            > 1
        {
            anyhow::bail!("--days, --year, and --all cannot be combined");
        }
        let server = connection::resolve(global, server_args(input)).await?;
        let client = server.client();
        let url = server.endpoint.url.clone();
        let reach = |e: crate::client::ClientError| -> anyhow::Error {
            if e.is_transport() {
                anyhow::anyhow!("Could not reach server at {url}")
            } else {
                e.into()
            }
        };
        let range = stats_range(days, year, all, Local::now());
        let project = input.str("project");
        let project_id = match project.as_deref() {
            Some(".") => client
                .call(
                    "location.get",
                    Req::new().location(&cwd()).timeout(Duration::from_secs(30)),
                )
                .await
                .map_err(reach)?
                .pointer("/project/id")
                .cloned(),
            Some(p) => Some(json!(p)),
            None => None,
        };
        let (models, tools, cost, full, as_json) = (
            input.flag("models"),
            input.flag("tools"),
            input.flag("cost"),
            input.flag("full"),
            input.flag("json"),
        );
        let details = models || tools || cost || full;
        let mode = if as_json || tools || full {
            "detail"
        } else if details {
            "none"
        } else {
            "summary"
        };
        let mut req = Req::new();
        if let Some(f) = range.from {
            req = req.query("from", json!(f));
        }
        req = req.query("to", json!(range.to));
        if let Some(p) = project_id {
            req = req.query("project", p);
        }
        req = req
            .query("timezone", json!(timezone()))
            .query("tools", json!(mode))
            .timeout(Duration::from_secs(30));
        let stats = client
            .call("experimental.session.stats", req)
            .await
            .map_err(reach)?
            .get("data")
            .cloned()
            .unwrap_or(Value::Null);
        let output = if as_json {
            pretty(&stats)
        } else {
            render(
                &stats,
                &Options {
                    label: range.label,
                    scope: match project.as_deref() {
                        None => "all projects",
                        Some(".") => "current project",
                        Some(_) => "selected project",
                    }
                    .into(),
                    models: models || full,
                    tools: tools || full,
                    cost: cost || full,
                    limit: input.int("limit").unwrap_or(5).max(1) as usize,
                    color: crate::term::stdout_is_tty() && std::env::var_os("NO_COLOR").is_none(),
                    width: crate::term::columns().unwrap_or(80),
                },
            )
        };
        write_stdout(&format!("{output}{EOL}"));
        Ok(())
    };
    Ok(match inner.await {
        Ok(()) => 0,
        Err(e) => report(e),
    })
}

pub struct Options {
    pub label: String,
    pub scope: String,
    pub models: bool,
    pub tools: bool,
    pub cost: bool,
    pub limit: usize,
    pub color: bool,
    pub width: usize,
}

mod activity;
mod format;
mod render;

use self::activity::render_activity;
pub use self::activity::{Calendar, activity_calendar};
use self::format::{
    Palette, format_duration, metric, n, palette, style, table_row, total_tokens, truncate,
};
pub use self::format::{format_number, format_percent, grouped};
pub use self::render::render;

#[cfg(test)]
mod tests;
