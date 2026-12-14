//! The `Date` prompt: a minimal JS `Date`, the date mask parts and their key handling.

use super::number::{js_number, js_parse_int};
use super::{
    Action, Handlers, Theme, UserInput, ansi, clear_output_with_error, js_len, render_error,
    render_prompt, reset_line, separate_symbol, split_lines,
};

/// A JS `Date` in local time: milliseconds since the epoch, edited through the local-time setters.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JsDate(pub f64);

/// Days from 1970-01-01 to `y-m-d` (proleptic Gregorian, `m` 1-based).
#[cfg_attr(not(test), allow(dead_code))]
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

#[cfg_attr(not(test), allow(dead_code))]
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Local-time fields of a [`JsDate`]: year, month (0-based), day, hours, minutes, seconds, ms, weekday.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fields {
    pub year: f64,
    pub month: f64,
    pub date: f64,
    pub hours: f64,
    pub minutes: f64,
    pub seconds: f64,
    pub ms: f64,
}

#[cfg_attr(not(test), allow(dead_code))]
const MS_PER_DAY: f64 = 86_400_000.0;

#[cfg_attr(not(test), allow(dead_code))]
impl JsDate {
    pub fn now() -> JsDate {
        JsDate(chrono::Utc::now().timestamp_millis() as f64)
    }

    fn offset_ms_at_utc(t: f64) -> f64 {
        use chrono::{Offset, TimeZone};
        match chrono::DateTime::from_timestamp_millis(t as i64) {
            Some(dt) => {
                chrono::Local
                    .offset_from_utc_datetime(&dt.naive_utc())
                    .fix()
                    .local_minus_utc() as f64
                    * 1000.0
            }
            None => 0.0,
        }
    }

    fn local(self) -> f64 {
        self.0 + JsDate::offset_ms_at_utc(self.0)
    }

    /// `UTC(t)`: local time value to UTC, the offset taken at the local instant (a gap moves forward).
    fn from_local(t: f64) -> JsDate {
        if !t.is_finite() {
            return JsDate(f64::NAN);
        }
        let guess = t - JsDate::offset_ms_at_utc(t);
        JsDate(t - JsDate::offset_ms_at_utc(guess))
    }

    pub fn fields(self) -> Fields {
        let t = self.local();
        let days = (t / MS_PER_DAY).floor();
        let ms_in_day = t - days * MS_PER_DAY;
        let (y, m, d) = civil_from_days(days as i64);
        Fields {
            year: y as f64,
            month: (m - 1) as f64,
            date: d as f64,
            hours: (ms_in_day / 3_600_000.0).floor(),
            minutes: ((ms_in_day / 60_000.0).floor()) % 60.0,
            seconds: ((ms_in_day / 1000.0).floor()) % 60.0,
            ms: ms_in_day % 1000.0,
        }
    }

    /// `getDay()`.
    pub fn weekday(self) -> usize {
        let days = (self.local() / MS_PER_DAY).floor() as i64;
        (days + 4).rem_euclid(7) as usize
    }

    /// `MakeDate(MakeDay(year, month, date), MakeTime(...))` in local time.
    pub fn make(f: Fields) -> JsDate {
        let values = [f.year, f.month, f.date, f.hours, f.minutes, f.seconds, f.ms];
        if values.iter().any(|v| !v.is_finite()) {
            return JsDate(f64::NAN);
        }
        let y = f.year.trunc() + (f.month.trunc() / 12.0).floor();
        let m = f.month.trunc().rem_euclid(12.0);
        let day = days_from_civil(y as i64, m as i64 + 1, 1) as f64 + f.date.trunc() - 1.0;
        let time = f.hours.trunc() * 3_600_000.0
            + f.minutes.trunc() * 60_000.0
            + f.seconds.trunc() * 1000.0
            + f.ms.trunc();
        JsDate::from_local(day * MS_PER_DAY + time)
    }

    fn set(self, change: impl FnOnce(&mut Fields)) -> JsDate {
        if self.0.is_nan() {
            return self;
        }
        let mut f = self.fields();
        change(&mut f);
        JsDate::make(f)
    }

    /// `toISOString()`.
    pub fn to_iso_string(self) -> String {
        let t = self.0;
        let days = (t / MS_PER_DAY).floor();
        let ms_in_day = t - days * MS_PER_DAY;
        let (y, m, d) = civil_from_days(days as i64);
        let year = if (0..=9999).contains(&y) {
            format!("{y:04}")
        } else if y < 0 {
            format!("-{:06}", -y)
        } else {
            format!("+{y:06}")
        };
        format!(
            "{year}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
            (ms_in_day / 3_600_000.0) as i64,
            ((ms_in_day / 60_000.0) as i64) % 60,
            ((ms_in_day / 1000.0) as i64) % 60,
            (ms_in_day as i64) % 1000
        )
    }
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
enum PartKind {
    Token,
    Milliseconds,
    Seconds,
    Minutes,
    Hours,
    Day,
    Month,
    Year,
    Meridiem,
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
pub(super) struct DatePart {
    kind: PartKind,
    pub(super) token: String,
}

#[cfg_attr(not(test), allow(dead_code))]
pub struct Locales {
    pub months: [&'static str; 12],
    pub months_short: [&'static str; 12],
    pub weekdays: [&'static str; 7],
    pub weekdays_short: [&'static str; 7],
}

#[cfg_attr(not(test), allow(dead_code))]
const DEFAULT_LOCALES: Locales = Locales {
    months: [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ],
    months_short: [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ],
    weekdays: [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ],
    weekdays_short: ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"],
};

#[cfg_attr(not(test), allow(dead_code))]
fn int_tail(value: &str, n: usize) -> f64 {
    let units: Vec<u16> = value.encode_utf16().collect();
    let tail = String::from_utf16_lossy(&units[units.len().saturating_sub(n)..]);
    js_parse_int(&tail)
}

#[cfg_attr(not(test), allow(dead_code))]
impl DatePart {
    fn is_token(&self) -> bool {
        self.kind == PartKind::Token
    }

    fn step(&self, date: JsDate, by: f64) -> JsDate {
        match self.kind {
            PartKind::Token => date,
            PartKind::Milliseconds => date.set(|f| f.ms += by),
            PartKind::Seconds => date.set(|f| f.seconds += by),
            PartKind::Minutes => date.set(|f| f.minutes += by),
            PartKind::Hours => date.set(|f| f.hours += by),
            PartKind::Day => date.set(|f| f.date += by),
            PartKind::Month => date.set(|f| f.month += by),
            PartKind::Year => date.set(|f| f.year += by),
            // increment and decrement both add 12 hours
            PartKind::Meridiem => date.set(|f| f.hours = (f.hours + 12.0) % 24.0),
        }
    }

    /// `setValue` (a token appends the value to itself).
    fn set_value(&mut self, date: JsDate, value: &str) -> JsDate {
        match self.kind {
            PartKind::Token => {
                self.token.push_str(value);
                date
            }
            PartKind::Milliseconds => {
                let v = int_tail(value, js_len(&self.token));
                date.set(|f| f.ms = v)
            }
            PartKind::Seconds => date.set(|f| f.seconds = int_tail(value, 2)),
            PartKind::Minutes => date.set(|f| f.minutes = int_tail(value, 2)),
            PartKind::Hours => date.set(|f| f.hours = int_tail(value, 2)),
            PartKind::Day => date.set(|f| f.date = int_tail(value, 2)),
            PartKind::Month => {
                let month = int_tail(value, 2) - 1.0;
                date.set(|f| f.month = if month < 0.0 { 0.0 } else { month })
            }
            PartKind::Year => date.set(|f| f.year = int_tail(value, 4)),
            PartKind::Meridiem => date,
        }
    }

    fn render(&self, date: JsDate) -> String {
        if self.kind == PartKind::Token {
            return self.token.clone();
        }
        if date.0.is_nan() {
            return "NaN".into();
        }
        let f = date.fields();
        let pad = |n: f64, w: usize| format!("{:0>w$}", js_number(n));
        let len = self.token.len();
        match self.kind {
            PartKind::Token => unreachable!(),
            PartKind::Milliseconds => {
                let s = pad(f.ms, 4);
                s[..len.min(s.len())].to_string()
            }
            PartKind::Seconds => {
                if len > 1 {
                    pad(f.seconds, 2)
                } else {
                    js_number(f.seconds)
                }
            }
            PartKind::Minutes => {
                if len > 1 {
                    pad(f.minutes, 2)
                } else {
                    js_number(f.minutes)
                }
            }
            PartKind::Hours => {
                let hours = if self.token.contains('h') {
                    if f.hours % 12.0 == 0.0 {
                        12.0
                    } else {
                        f.hours % 12.0
                    }
                } else {
                    f.hours
                };
                if len > 1 {
                    pad(hours, 2)
                } else {
                    js_number(hours)
                }
            }
            PartKind::Day => {
                let d = f.date;
                match self.token.as_str() {
                    "DD" => pad(d, 2),
                    "Do" => {
                        let n = d as i64;
                        let suffix = if (11..=13).contains(&n) {
                            "th"
                        } else {
                            match n % 10 {
                                1 => "st",
                                2 => "nd",
                                3 => "rd",
                                _ => "th",
                            }
                        };
                        format!("{n}{suffix}")
                    }
                    "d" => (date.weekday() + 1).to_string(),
                    "ddd" => DEFAULT_LOCALES.weekdays_short[date.weekday()].into(),
                    "dddd" => DEFAULT_LOCALES.weekdays[date.weekday()].into(),
                    _ => js_number(d),
                }
            }
            PartKind::Month => match len {
                2 => pad(f.month + 1.0, 2),
                3 => DEFAULT_LOCALES.months_short[f.month as usize].into(),
                4 => DEFAULT_LOCALES.months[f.month as usize].into(),
                _ => js_number(f.month + 1.0),
            },
            PartKind::Year => {
                let year = pad(f.year, 4);
                if len == 2 {
                    year[year.len() - 2..].to_string()
                } else {
                    year
                }
            }
            PartKind::Meridiem => {
                let m = if f.hours >= 12.0 { "pm" } else { "am" };
                if self.token.contains('A') {
                    m.to_uppercase()
                } else {
                    m.into()
                }
            }
        }
    }
}

/// `makeDateParts`: the mask split into editable parts and literal tokens (adjacent tokens merged).
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn make_date_parts(mask: &str) -> Vec<DatePart> {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r#"\\(.)|"((?:\\["\\]|[^"])+)"|(D[Do]?|d{3,4}|d)|(M{1,4})|(YY(?:YY)?)|([aA])|([Hh]{1,2})|(m{1,2})|(s{1,2})|(S{1,4})|."#,
        )
        .expect("constant regex")
    });
    static UNESCAPE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\\(.)").expect("constant regex"));
    let mut parts: Vec<DatePart> = vec![];
    for caps in RE.captures_iter(mask) {
        let whole = caps.get(0).expect("group 0 always matches").as_str();
        let group = (1..=10).find(|&i| caps.get(i).is_some());
        let part = match group {
            Some(2) => DatePart {
                kind: PartKind::Token,
                token: UNESCAPE
                    .replace_all(
                        caps.get(2)
                            .expect("group 2 is present in this alternation")
                            .as_str(),
                        "$1",
                    )
                    .into_owned(),
            },
            Some(g @ 3..=10) => {
                let kind = match g {
                    3 => PartKind::Day,
                    4 => PartKind::Month,
                    5 => PartKind::Year,
                    6 => PartKind::Meridiem,
                    7 => PartKind::Hours,
                    8 => PartKind::Minutes,
                    9 => PartKind::Seconds,
                    _ => PartKind::Milliseconds,
                };
                DatePart {
                    kind,
                    token: caps
                        .get(g)
                        .expect("g was chosen from a group that matched")
                        .as_str()
                        .to_string(),
                }
            }
            Some(1) => DatePart {
                kind: PartKind::Token,
                token: caps
                    .get(1)
                    .expect("group 1 is present in this alternation")
                    .as_str()
                    .to_string(),
            },
            _ => DatePart {
                kind: PartKind::Token,
                token: whole.to_string(),
            },
        };
        match parts.last_mut() {
            Some(last) if part.is_token() && last.is_token() => last.token.push_str(&part.token),
            _ => parts.push(part),
        }
    }
    parts
}

#[cfg_attr(not(test), allow(dead_code))]
pub type DateValidate = Box<dyn Fn(JsDate) -> Result<JsDate, String>>;

#[cfg_attr(not(test), allow(dead_code))]
pub struct DatePrompt {
    pub message: String,
    pub initial: JsDate,
    pub mask: String,
    pub validate: Option<DateValidate>,
    pub theme: Theme,
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug)]
pub struct DateState {
    typed: String,
    pub(super) cursor: usize,
    value: JsDate,
    parts: Vec<DatePart>,
    error: Option<String>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl DatePrompt {
    /// `Prompt.Date({ message })`: now, `YYYY-MM-DD HH:mm:ss`.
    pub fn new(message: &str, theme: &Theme) -> DatePrompt {
        DatePrompt {
            message: message.into(),
            initial: JsDate::now(),
            mask: "YYYY-MM-DD HH:mm:ss".into(),
            validate: None,
            theme: theme.clone(),
        }
    }

    fn render_parts(&self, state: &DateState, submitted: bool) -> String {
        let t = &self.theme;
        let mut doc = String::new();
        for (i, part) in state.parts.iter().enumerate() {
            let text = part.render(state.value);
            if i == state.cursor && !submitted {
                doc.push_str(&t.annotate(&text, &[ansi::UNDERLINED, t.primary_color]));
            } else {
                doc.push_str(&text);
            }
        }
        doc
    }

    fn next_part(parts: &[DatePart], cursor: usize) -> Option<usize> {
        (cursor + 1..parts.len()).find(|&i| !parts[i].is_token())
    }

    fn previous_part(parts: &[DatePart], cursor: usize) -> Option<usize> {
        (0..cursor).rev().find(|&i| !parts[i].is_token())
    }
}

#[cfg_attr(not(test), allow(dead_code))]
impl Handlers for DatePrompt {
    type State = DateState;
    type Output = JsDate;

    fn initial(&self) -> DateState {
        let parts = make_date_parts(&self.mask);
        let cursor = parts
            .iter()
            .position(|p| !p.is_token())
            .unwrap_or(usize::MAX);
        DateState {
            typed: String::new(),
            cursor,
            value: self.initial,
            parts,
            error: None,
        }
    }

    fn render(&self, state: &DateState, action: &Action<DateState, JsDate>) -> String {
        let t = &self.theme;
        match action {
            Action::Beep => ansi::BEEP.into(),
            Action::NextFrame(state) => {
                let leading = t.annotate_symbol(t.prefix, &[t.primary_color]);
                let trailing = t.annotate_symbol(t.pointer_small, &[t.muted_color]);
                let parts = self.render_parts(state, false);
                let prompt = render_prompt(&parts, &self.message, &leading, &trailing, t, false);
                format!(
                    "{}{prompt}{}",
                    ansi::CURSOR_HIDE,
                    render_error(state.error.as_deref(), t, false)
                )
            }
            Action::Submit(_) => {
                let leading = t.annotate_symbol(t.tick, &[t.success_color]);
                let trailing = t.annotate_symbol(t.ellipsis, &[t.muted_color]);
                let parts = self.render_parts(state, true);
                render_prompt(&parts, &self.message, &leading, &trailing, t, false) + "\n"
            }
        }
    }

    fn process(&self, input: &UserInput, state: &DateState) -> Action<DateState, JsDate> {
        let Some(part) = state.parts.get(state.cursor) else {
            return Action::Beep;
        };
        match input.name.as_str() {
            "left" => match DatePrompt::previous_part(&state.parts, state.cursor) {
                Some(cursor) => Action::NextFrame(DateState {
                    typed: String::new(),
                    cursor,
                    ..state.clone()
                }),
                None => Action::Beep,
            },
            "right" => match DatePrompt::next_part(&state.parts, state.cursor) {
                Some(cursor) => Action::NextFrame(DateState {
                    typed: String::new(),
                    cursor,
                    ..state.clone()
                }),
                None => Action::Beep,
            },
            "k" | "up" => Action::NextFrame(DateState {
                typed: String::new(),
                value: part.step(state.value, 1.0),
                ..state.clone()
            }),
            "j" | "down" => Action::NextFrame(DateState {
                typed: String::new(),
                value: part.step(state.value, -1.0),
                ..state.clone()
            }),
            "tab" => {
                let cursor =
                    DatePrompt::next_part(&state.parts, state.cursor).unwrap_or_else(|| {
                        state
                            .parts
                            .iter()
                            .position(|p| !p.is_token())
                            .unwrap_or(usize::MAX)
                    });
                Action::NextFrame(DateState {
                    typed: String::new(),
                    cursor,
                    ..state.clone()
                })
            }
            "enter" | "return" => {
                let checked = match &self.validate {
                    Some(v) => v(state.value),
                    None => Ok(state.value),
                };
                match checked {
                    Ok(value) => Action::Submit(value),
                    Err(error) => Action::NextFrame(DateState {
                        error: Some(error),
                        ..state.clone()
                    }),
                }
            }
            _ => {
                let value = input.text();
                if !value.chars().any(|c| c.is_ascii_digit()) {
                    return Action::Beep;
                }
                let typed = format!("{}{value}", state.typed);
                let mut parts = state.parts.clone();
                let date = parts[state.cursor].set_value(state.value, &typed);
                Action::NextFrame(DateState {
                    typed,
                    value: date,
                    parts,
                    ..state.clone()
                })
            }
        }
    }

    fn clear(
        &self,
        state: &DateState,
        action: &Action<DateState, JsDate>,
        columns: usize,
    ) -> String {
        let t = &self.theme;
        let value = match action {
            Action::NextFrame(next) => next.value,
            _ => state.value,
        };
        let parts: String = state.parts.iter().map(|p| p.render(value)).collect();
        let text = render_prompt(&parts, &self.message, t.prefix, t.pointer_small, t, true);
        let error = match &state.error {
            Some(e) => separate_symbol(t.pointer_small, &split_lines(e).join("\n")),
            None => String::new(),
        };
        clear_output_with_error(&text, columns, &error) + &reset_line()
    }
}
