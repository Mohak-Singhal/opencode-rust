//! The activity calendar and its heat-map rendering.

use super::*;

fn paint_activity(level: i64, color: bool, p: &Palette) -> String {
    let glyph = ["·", "░", "▒", "▓", "█"][level as usize];
    if !color {
        return glyph.into();
    }
    if level == 0 {
        return format!("\x1b[2m{glyph}\x1b[22m");
    }
    format!("\x1b[{}m{glyph}\x1b[39m", p.activity[level as usize - 1])
}

pub struct Calendar {
    pub weeks: Vec<[i64; 7]>,
    pub months: Vec<(String, usize)>,
    pub clipped: bool,
}

fn ordinal(ms: i64) -> i64 {
    let t = Local
        .timestamp_millis_opt(ms)
        .earliest()
        .unwrap_or_else(Local::now);
    let d = t.date_naive();
    d.signed_duration_since(
        NaiveDate::from_ymd_opt(1970, 1, 1).expect("1970-01-01 is a valid date"),
    )
    .num_days()
}

fn date_of(ordinal: i64) -> NaiveDate {
    NaiveDate::from_ymd_opt(1970, 1, 1).expect("1970-01-01 is a valid date")
        + chrono::Duration::days(ordinal)
}

/// `activityCalendar({activity, from, to, maxWeeks})`
pub fn activity_calendar(
    activity: &[(String, i64)],
    from_ms: i64,
    to_ms: i64,
    max_weeks: i64,
) -> Calendar {
    let from = ordinal(from_ms);
    let to = ordinal(to_ms - 1);
    let weekday = date_of(from).weekday().num_days_from_monday() as i64;
    let monday = from - weekday;
    let total = if to_ms <= from_ms {
        0
    } else {
        (to - monday).div_euclid(7) + 1
    };
    let count = total.min(53).min(max_weeks.max(1));
    let start = monday + (total - count).max(0) * 7;
    let values: std::collections::HashMap<&str, i64> =
        activity.iter().map(|(d, s)| (d.as_str(), *s)).collect();
    let mut levels: Vec<i64> = values.values().copied().filter(|s| *s > 0).collect();
    levels.sort();
    levels.dedup();
    let weeks: Vec<[i64; 7]> = (0..count)
        .map(|w| {
            let mut row = [0i64; 7];
            for (day, cell) in row.iter_mut().enumerate() {
                let date = start + w * 7 + day as i64;
                let key = date_of(date).format("%Y-%m-%d").to_string();
                let steps = values.get(key.as_str()).copied().unwrap_or(0);
                *cell = if date < from || date > to {
                    -1
                } else if steps == 0 {
                    0
                } else {
                    let idx = levels
                        .iter()
                        .position(|l| *l == steps)
                        .map(|i| i as i64)
                        .unwrap_or(-1);
                    (((idx + 1) as f64 / levels.len() as f64 * 4.0).ceil() as i64).max(1)
                };
            }
            row
        })
        .collect();
    let mut months: Vec<(usize, String)> = vec![];
    for w in 0..count {
        let label = date_of((start + w * 7 + 3).max(from).min(to))
            .format("%b")
            .to_string();
        if months.last().is_none_or(|(_, l)| *l != label) {
            months.push((w as usize, label));
        }
    }
    let months = months
        .iter()
        .enumerate()
        .map(|(i, (week, label))| {
            (
                label.clone(),
                months.get(i + 1).map(|m| m.0).unwrap_or(count as usize) - week,
            )
        })
        .collect();
    Calendar {
        weeks,
        months,
        clipped: count < total,
    }
}

pub(super) fn render_activity(
    stats: &Value,
    color: bool,
    width: usize,
    p: &Palette,
) -> Vec<String> {
    let activity: Vec<(String, i64)> = stats
        .get("activity")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|d| {
                    (
                        d.get("date")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        n(d, "/steps") as i64,
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let cal = activity_calendar(
        &activity,
        n(stats, "/range/from") as i64,
        n(stats, "/range/to") as i64,
        width as i64 - 4,
    );
    let last = cal.months.len().saturating_sub(1);
    let months: String = cal
        .months
        .iter()
        .enumerate()
        .map(|(i, (label, span))| {
            let l = if i == last || label.len() <= *span {
                label.as_str()
            } else {
                ""
            };
            format!("{l:<span$}", span = *span)
        })
        .collect::<String>()
        .trim_end()
        .to_string();
    let primary = format!("1;{}", p.primary);
    let mut out = vec![
        style(
            &if cal.clipped {
                format!("activity · last {} weeks", cal.weeks.len())
            } else {
                "activity".into()
            },
            &primary,
            color,
        ),
        format!("   {}", style(&months, "2", color)),
    ];
    for (day, label) in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
        .iter()
        .enumerate()
    {
        let cells: String = cal
            .weeks
            .iter()
            .map(|w| {
                if w[day] < 0 {
                    " ".to_string()
                } else {
                    paint_activity(w[day], color, p)
                }
            })
            .collect();
        out.push(format!("{} {cells}", style(label, "2", color)));
        if day < 6 {
            out.push(String::new());
        }
    }
    out.push(String::new());
    out.push(format!(
        "   {} {} {}",
        style("less", "2", color),
        (0..5)
            .map(|l| paint_activity(l, color, p))
            .collect::<String>(),
        style("more", "2", color)
    ));
    out
}
