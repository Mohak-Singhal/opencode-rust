//! `Date`: construction, `now`/`parse`/`UTC`, the local and UTC getters and setters, and the string forms. Port of
//! `stdlib/date.ts`.
//!
//! Upstream delegates the calendar arithmetic to the host `Date`; here it is the ECMAScript time-value algebra
//! (MakeDay/MakeTime/TimeClip, YearFromTime, ...) on `f64`, with chrono consulted only for the host's local-time
//! offset. `Date.parse` follows the host engine (Bun ships V8's date parser): ES5 ISO strings first, then the legacy
//! heuristics for RFC 2822, `toString`, `M/D/Y`, and month-name forms.

use std::cmp::Ordering;
use std::rc::Rc;

use chrono::{
    DateTime, Datelike, FixedOffset, Local, LocalResult, NaiveDate, Offset, TimeZone, Timelike,
};
use chrono_tz::Tz;
use icu_datetime::{
    DateTimeFormatter, DateTimeFormatterPreferences,
    fieldsets::builder::{DateFields, FieldSetBuilder, ZoneStyle},
    options::{Alignment, Length, SubsecondDigits, TimePrecision, YearStyle},
};
use icu_locale_core::Locale;
use writeable::Writeable;

use crate::interp::coerce::{
    Hint, coerce_to_number, coerce_to_string, obj_to_string, to_primitive,
};
use crate::interp::errors::{JsResult, range_error, type_error};
use crate::interp::function::{
    Method, NResult, NativeFn, arg, constructor, method, methods, prototype_from, receiver,
};
use crate::interp::{Rt, Site};
use crate::object::{Obj, ObjKind, get};
use crate::stdlib::number::to_number;
use crate::value::{PropKey, Value};

mod format;
mod parse;
mod zone;

pub(crate) use format::locale_has_cldr_data;
use format::{date_string, locale_string, time_string, utc_string};
pub use format::{iso_string, to_display};
pub use parse::parse;
pub use zone::{local_time, utc};
use zone::{offset_at_utc, zone_name};

// ---------------------------------------------------------------------------------------------------------------
// Time-value algebra (ECMA-262 §21.4.1).

const MS_PER_SECOND: f64 = 1000.0;
const MS_PER_MINUTE: f64 = 60_000.0;
const MS_PER_HOUR: f64 = 3_600_000.0;
const MS_PER_DAY: f64 = 86_400_000.0;
/// The largest time value magnitude: 100,000,000 days.
const MAX_TIME: f64 = 8.64e15;

fn day(t: f64) -> f64 {
    (t / MS_PER_DAY).floor()
}

fn time_within_day(t: f64) -> f64 {
    t.rem_euclid(MS_PER_DAY)
}

fn is_leap(y: f64) -> bool {
    y % 4.0 == 0.0 && (y % 100.0 != 0.0 || y % 400.0 == 0.0)
}

fn day_from_year(y: f64) -> f64 {
    365.0 * (y - 1970.0) + ((y - 1969.0) / 4.0).floor() - ((y - 1901.0) / 100.0).floor()
        + ((y - 1601.0) / 400.0).floor()
}

fn time_from_year(y: f64) -> f64 {
    MS_PER_DAY * day_from_year(y)
}

fn year_from_time(t: f64) -> f64 {
    let mut y = (t / (MS_PER_DAY * 365.2425)).floor() + 1970.0;
    while time_from_year(y) > t {
        y -= 1.0;
    }
    while time_from_year(y + 1.0) <= t {
        y += 1.0;
    }
    y
}

/// Days before the first of each month in a common year.
const CUMULATIVE_DAYS: [f64; 13] = [
    0.0, 31.0, 59.0, 90.0, 120.0, 151.0, 181.0, 212.0, 243.0, 273.0, 304.0, 334.0, 365.0,
];

fn month_start(month: usize, leap: bool) -> f64 {
    CUMULATIVE_DAYS[month] + if leap && month >= 2 { 1.0 } else { 0.0 }
}

/// The calendar fields of a finite time value.
#[derive(Debug, Clone, Copy)]
pub struct Fields {
    pub year: f64,
    /// 0-based.
    pub month: f64,
    pub date: f64,
    pub hours: f64,
    pub minutes: f64,
    pub seconds: f64,
    pub ms: f64,
    /// 0 = Sunday.
    pub weekday: f64,
}

pub fn fields(t: f64) -> Fields {
    let year = year_from_time(t);
    let leap = is_leap(year);
    let in_year = day(t) - day_from_year(year);
    let mut month = 0;
    while month < 11 && in_year >= month_start(month + 1, leap) {
        month += 1;
    }
    Fields {
        year,
        month: month as f64,
        date: in_year - month_start(month, leap) + 1.0,
        hours: (t / MS_PER_HOUR).floor().rem_euclid(24.0),
        minutes: (t / MS_PER_MINUTE).floor().rem_euclid(60.0),
        seconds: (t / MS_PER_SECOND).floor().rem_euclid(60.0),
        ms: t.rem_euclid(MS_PER_SECOND),
        weekday: (day(t) + 4.0).rem_euclid(7.0),
    }
}

fn integer(x: f64) -> f64 {
    x.trunc() + 0.0
}

pub fn make_time(hour: f64, min: f64, sec: f64, ms: f64) -> f64 {
    if !(hour.is_finite() && min.is_finite() && sec.is_finite() && ms.is_finite()) {
        return f64::NAN;
    }
    integer(hour) * MS_PER_HOUR
        + integer(min) * MS_PER_MINUTE
        + integer(sec) * MS_PER_SECOND
        + integer(ms)
}

pub fn make_day(year: f64, month: f64, date: f64) -> f64 {
    if !(year.is_finite() && month.is_finite() && date.is_finite()) {
        return f64::NAN;
    }
    let (y, m, dt) = (integer(year), integer(month), integer(date));
    let ym = y + (m / 12.0).floor();
    if !ym.is_finite() {
        return f64::NAN;
    }
    let mn = m.rem_euclid(12.0) as usize;
    day_from_year(ym) + month_start(mn, is_leap(ym)) + dt - 1.0
}

pub fn make_date(day: f64, time: f64) -> f64 {
    if !(day.is_finite() && time.is_finite()) {
        return f64::NAN;
    }
    let tv = day * MS_PER_DAY + time;
    if tv.is_finite() { tv } else { f64::NAN }
}

pub fn time_clip(t: f64) -> f64 {
    if !t.is_finite() || t.abs() > MAX_TIME {
        return f64::NAN;
    }
    integer(t)
}

// ---------------------------------------------------------------------------------------------------------------
// Construction and the built-in.

fn now() -> f64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    match since {
        Ok(d) => d.as_millis() as f64,
        Err(e) => -(e.duration().as_millis() as f64),
    }
}

/// `new Date(y, m[, d[, h[, min[, s[, ms]]]]])` or `Date.UTC(...)` from already-converted numbers.
fn from_components(parts: &[f64]) -> f64 {
    let get = |i: usize, default: f64| parts.get(i).copied().unwrap_or(default);
    let y = get(0, f64::NAN);
    let year = if y.is_nan() {
        y
    } else {
        let yi = integer(y);
        if (0.0..=99.0).contains(&yi) {
            1900.0 + yi
        } else {
            y
        }
    };
    let day = make_day(year, get(1, 0.0), get(2, 1.0));
    let time = make_time(get(3, 0.0), get(4, 0.0), get(5, 0.0), get(6, 0.0));
    make_date(day, time)
}

/// ToPrimitive(number) then ToNumber of each argument, in order, stopping at the first throw.
async fn numbers(rt: &Rt, site: Site, values: Vec<Value>) -> JsResult<Vec<f64>> {
    let mut out = Vec::with_capacity(values.len());
    for v in values {
        let p = to_primitive(rt, &v, Hint::Number, site).await?;
        out.push(to_number(&p)?);
    }
    Ok(out)
}

/// Runs `body` on the numeric values of `args`, synchronously when no argument needs program code.
fn with_numbers(
    rt: &Rt,
    site: Site,
    args: Vec<Value>,
    body: impl FnOnce(Vec<f64>) -> JsResult<Value> + 'static,
) -> NResult {
    if !args.iter().any(|v| matches!(v, Value::Object(_))) {
        return NResult::Ready(
            args.iter()
                .map(to_number)
                .collect::<JsResult<Vec<f64>>>()
                .and_then(body),
        );
    }
    let rt = rt.clone();
    NResult::future(async move { body(numbers(&rt, site, args).await?) })
}

fn new_date(proto: &Obj, time: f64) -> Value {
    Value::Object(Obj::new(
        Some(proto.clone()),
        ObjKind::Date(std::cell::Cell::new(time)),
    ))
}

fn construct_date(rt: &Rt, site: Site, args: Vec<Value>, proto: Obj) -> NResult {
    match args.len() {
        0 => NResult::Ready(Ok(new_date(&proto, now()))),
        1 => {
            let value = args.into_iter().next().unwrap();
            if let Value::Object(o) = &value
                && let ObjKind::Date(t) = o.kind()
            {
                return NResult::Ready(Ok(new_date(&proto, t.get())));
            }
            let finish = move |p: Value| -> JsResult<Value> {
                let time = match &p {
                    Value::String(s) => parse(s.units()),
                    other => time_clip(number_of(other)?),
                };
                Ok(new_date(&proto, time))
            };
            if !matches!(value, Value::Object(_)) {
                return NResult::Ready(finish(value));
            }
            let rt = rt.clone();
            NResult::future(
                async move { finish(to_primitive(&rt, &value, Hint::Default, site).await?) },
            )
        }
        _ => {
            let parts: Vec<Value> = args.into_iter().take(7).collect();
            with_numbers(rt, site, parts, move |n| {
                Ok(new_date(&proto, time_clip(utc(from_components(&n)))))
            })
        }
    }
}

/// ToNumber of a primitive (opaque values such as functions pass ToPrimitive unchanged and read as NaN).
fn number_of(value: &Value) -> JsResult<f64> {
    match value {
        Value::Object(_) | Value::Tool(_) => Ok(coerce_to_number(value)),
        other => to_number(other),
    }
}

fn this_date(this: &Value, name: &str) -> JsResult<Obj> {
    receiver(this, &format!("Date.prototype.{name}"), |o| {
        matches!(o.kind(), ObjKind::Date(_))
    })
}

fn time_of(o: &Obj) -> f64 {
    o.date_time().unwrap_or(f64::NAN)
}

fn set_time_of(o: &Obj, t: f64) {
    if let ObjKind::Date(cell) = o.kind() {
        cell.set(t);
    }
}

fn getter(name: &'static str) -> Method {
    method(name, 0, move |_, _, this, _| {
        NResult::Ready(
            this_date(&this, name).map(|o| Value::Number(get_component(name, time_of(&o)))),
        )
    })
}

fn get_component(name: &str, t: f64) -> f64 {
    if !t.is_finite() {
        return f64::NAN;
    }
    if name == "getTimezoneOffset" {
        // Whole minutes, like the host (local mean time offsets have seconds).
        return ((t - local_time(t)) / MS_PER_MINUTE).trunc() + 0.0;
    }
    let (utc_name, t) = match name.strip_prefix("getUTC") {
        Some(rest) => (rest, t),
        None => (name.strip_prefix("get").unwrap_or(name), local_time(t)),
    };
    let f = fields(t);
    match utc_name {
        "FullYear" => f.year,
        "Month" => f.month,
        "Date" => f.date,
        "Day" => f.weekday,
        "Hours" => f.hours,
        "Minutes" => f.minutes,
        "Seconds" => f.seconds,
        "Milliseconds" => f.ms,
        _ => f64::NAN,
    }
}

/// The host setter `name` applied to the time value `t` with the converted arguments (only those passed, at most the
/// setter's length); returns the new, clipped time value.
pub fn apply_setter(name: &str, t: f64, args: &[f64]) -> f64 {
    let arg = |i: usize| args.get(i).copied().unwrap_or(f64::NAN);
    let opt = |i: usize, current: f64| args.get(i).copied().unwrap_or(current);
    if name == "setTime" {
        return time_clip(arg(0));
    }
    let local = !name.starts_with("setUTC");
    let component = name.trim_start_matches("setUTC").trim_start_matches("set");
    let base = if component == "FullYear" && t.is_nan() {
        0.0
    } else if local {
        local_time(t)
    } else {
        t
    };
    if base.is_nan() {
        return f64::NAN;
    }
    let f = fields(base);
    let new = match component {
        "Milliseconds" => make_date(day(base), make_time(f.hours, f.minutes, f.seconds, arg(0))),
        "Seconds" => make_date(
            day(base),
            make_time(f.hours, f.minutes, arg(0), opt(1, f.ms)),
        ),
        "Minutes" => make_date(
            day(base),
            make_time(f.hours, arg(0), opt(1, f.seconds), opt(2, f.ms)),
        ),
        "Hours" => make_date(
            day(base),
            make_time(arg(0), opt(1, f.minutes), opt(2, f.seconds), opt(3, f.ms)),
        ),
        "Date" => make_date(make_day(f.year, f.month, arg(0)), time_within_day(base)),
        "Month" => make_date(
            make_day(f.year, arg(0), opt(1, f.date)),
            time_within_day(base),
        ),
        "FullYear" => make_date(
            make_day(arg(0), opt(1, f.month), opt(2, f.date)),
            time_within_day(base),
        ),
        _ => f64::NAN,
    };
    time_clip(if local { utc(new) } else { new })
}

fn setter(name: &'static str, length: usize) -> Method {
    method(name, length, move |rt, site, this, args| {
        let target = match this_date(&this, name) {
            Ok(o) => o,
            Err(e) => return NResult::err(e),
        };
        // Native setters read the current time before argument coercion, whose callbacks may mutate the Date.
        let hosted = time_of(&target);
        let values: Vec<Value> = args.into_iter().take(length).collect();
        with_numbers(rt, site, values, move |values| {
            // Every setter but setTime and setFullYear leaves an invalid Date untouched and answers NaN.
            if hosted.is_nan() && name != "setTime" && !name.ends_with("FullYear") {
                return Ok(Value::Number(f64::NAN));
            }
            let t = apply_setter(name, hosted, &values);
            set_time_of(&target, t);
            Ok(Value::Number(t))
        })
    })
}

fn formatter(name: &'static str, format: fn(f64, &[Value]) -> JsResult<String>) -> Method {
    method(name, 0, move |_, _, this, args| {
        NResult::Ready(
            this_date(&this, name).and_then(|o| format(time_of(&o), &args).map(Value::from)),
        )
    })
}

const GETTERS: [&str; 17] = [
    "getFullYear",
    "getMonth",
    "getDate",
    "getDay",
    "getHours",
    "getMinutes",
    "getSeconds",
    "getMilliseconds",
    "getUTCFullYear",
    "getUTCMonth",
    "getUTCDate",
    "getUTCDay",
    "getUTCHours",
    "getUTCMinutes",
    "getUTCSeconds",
    "getUTCMilliseconds",
    "getTimezoneOffset",
];

const SETTERS: [(&str, usize); 15] = [
    ("setTime", 1),
    ("setMilliseconds", 1),
    ("setUTCMilliseconds", 1),
    ("setSeconds", 2),
    ("setUTCSeconds", 2),
    ("setMinutes", 3),
    ("setUTCMinutes", 3),
    ("setHours", 4),
    ("setUTCHours", 4),
    ("setDate", 1),
    ("setUTCDate", 1),
    ("setMonth", 2),
    ("setUTCMonth", 2),
    ("setFullYear", 3),
    ("setUTCFullYear", 3),
];

pub fn date_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let proto = b.date.clone();
    let ctor = constructor(
        &b.function,
        &proto,
        "Date",
        7,
        NativeFn {
            // ISO instead of the host's locale string: date strings are deterministic and must not leak the host
            // timezone.
            call: Rc::new(|_, _, _, _| NResult::ok(iso_string(now()))),
            construct: Some(Rc::new(|rt, site, args, new_target| {
                let proto = prototype_from(&new_target, &rt.builtins.date);
                construct_date(rt, site, args, proto)
            })),
            callback: true,
        },
    );
    methods(
        &b.function,
        &ctor,
        vec![
            method("now", 0, |_, _, _, _| NResult::ok(now())),
            method("parse", 1, |_, _, _, args| {
                NResult::ok(parse(coerce_to_string(&arg(&args, 0)).units()))
            }),
            method("UTC", 7, |rt, site, _, args| {
                let parts: Vec<Value> = args.into_iter().take(7).collect();
                with_numbers(rt, site, parts, |n| {
                    Ok(Value::Number(time_clip(from_components(&n))))
                })
            }),
        ],
    );

    let mut table = vec![
        method("getTime", 0, |_, _, this, _| {
            NResult::Ready(this_date(&this, "getTime").map(|o| Value::Number(time_of(&o))))
        }),
        method("valueOf", 0, |_, _, this, _| {
            NResult::Ready(this_date(&this, "valueOf").map(|o| Value::Number(time_of(&o))))
        }),
        method("toISOString", 0, |_, _, this, _| {
            NResult::Ready(this_date(&this, "toISOString").and_then(|o| {
                let t = time_of(&o);
                if !t.is_finite() {
                    return Err(range_error("Invalid time value."));
                }
                Ok(Value::from(iso_string(t)))
            }))
        }),
        method("toJSON", 1, |_, _, this, _| {
            NResult::Ready(this_date(&this, "toJSON").map(|o| {
                let t = time_of(&o);
                if t.is_finite() {
                    Value::from(iso_string(t))
                } else {
                    Value::Null
                }
            }))
        }),
        method("toString", 0, |_, _, this, _| {
            NResult::Ready(this_date(&this, "toString").map(|o| Value::from(obj_to_string(&o))))
        }),
        formatter("toDateString", |t, _| Ok(date_string(t))),
        formatter("toTimeString", |t, _| Ok(time_string(t))),
        formatter("toUTCString", |t, _| Ok(utc_string(t))),
        formatter("toGMTString", |t, _| Ok(utc_string(t))),
        formatter("toLocaleString", |t, args| {
            locale_string("toLocaleString", t, args)
        }),
        formatter("toLocaleDateString", |t, args| {
            locale_string("toLocaleDateString", t, args)
        }),
        formatter("toLocaleTimeString", |t, args| {
            locale_string("toLocaleTimeString", t, args)
        }),
    ];
    table.extend(GETTERS.iter().map(|&name| getter(name)));
    table.extend(SETTERS.iter().map(|&(name, length)| setter(name, length)));
    methods(&b.function, &proto, table);
    Value::Object(ctor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> f64 {
        parse(&s.encode_utf16().collect::<Vec<u16>>())
    }

    #[test]
    fn calendar_round_trips() {
        for t in [
            0.0,
            -1.0,
            951782400000.0,
            -62198755200000.0,
            8.64e15,
            -8.64e15,
            253402300800000.0,
        ] {
            let f = fields(t);
            let back = make_date(
                make_day(f.year, f.month, f.date),
                make_time(f.hours, f.minutes, f.seconds, f.ms),
            );
            assert_eq!(back, t);
        }
        assert_eq!(iso_string(-62198755200000.0), "-000001-01-01T00:00:00.000Z");
        assert_eq!(iso_string(8.64e15), "+275760-09-13T00:00:00.000Z");
        assert_eq!(utc_string(0.0), "Thu, 01 Jan 1970 00:00:00 GMT");
    }

    #[test]
    fn parses_like_v8() {
        assert_eq!(p("2020-01-01T00:00:00.123Z"), 1577836800123.0);
        assert_eq!(p("Wed, 01 Jan 2020 00:00:00 +0100"), 1577833200000.0);
        assert_eq!(p("Jan 1 2020 10:00 GMT+9960"), 1577512800000.0);
        assert!(p("2020-01-01T23:59:60Z").is_nan());
        assert_eq!(p("2021-02-29"), 1614556800000.0);
    }
}
