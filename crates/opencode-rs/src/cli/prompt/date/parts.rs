//! Date mask parts: token stepping/editing/rendering and mask parsing
//! (extracted from `date.rs`; used by the prompt handlers there).

use super::super::js_len;
use super::super::number::{js_number, js_parse_int};
use super::{DEFAULT_LOCALES, DatePart, JsDate, PartKind};

#[cfg_attr(not(test), allow(dead_code))]
fn int_tail(value: &str, n: usize) -> f64 {
    let units: Vec<u16> = value.encode_utf16().collect();
    let tail = String::from_utf16_lossy(&units[units.len().saturating_sub(n)..]);
    js_parse_int(&tail)
}

#[cfg_attr(not(test), allow(dead_code))]
impl DatePart {
    pub(super) fn is_token(&self) -> bool {
        self.kind == PartKind::Token
    }

    pub(super) fn step(&self, date: JsDate, by: f64) -> JsDate {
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
    pub(super) fn set_value(&mut self, date: JsDate, value: &str) -> JsDate {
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

    pub(super) fn render(&self, date: JsDate) -> String {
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
pub(in super::super) fn make_date_parts(mask: &str) -> Vec<DatePart> {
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
