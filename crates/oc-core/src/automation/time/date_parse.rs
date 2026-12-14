//! A port of V8's `Date.parse`: ES5 ISO strings and the legacy fallback grammar, plus `parse_at`.

use super::{
    DAY_MS, HOUR_MS, MAX_EPOCH, MAX_TIME, MIN_EPOCH, MINUTE_MS, SECOND_MS, Zone, from_adjusted,
    make_day, time_clip, zone_make_local,
};
use crate::automation::time::lexer::{K_NONE, Kw, Scanner, Tok, between, parser_bytes};

pub(super) struct DayComposer {
    pub(super) comp: [i32; 3],
    pub(super) index: usize,
    pub(super) named_month: i32,
    pub(super) iso: bool,
}

impl DayComposer {
    pub(super) fn add(&mut self, n: i32) -> bool {
        if self.index < 3 {
            self.comp[self.index] = n;
            self.index += 1;
            true
        } else {
            false
        }
    }
    pub(super) fn write(&mut self) -> Option<(i64, i64, i64)> {
        if self.index < 1 {
            return None;
        }
        while self.index < 3 {
            self.comp[self.index] = 1;
            self.index += 1;
        }
        let mut year = 0;
        let (month, day);
        let c = self.comp;
        if self.named_month == K_NONE {
            if self.iso || (self.index == 3 && !between(c[0], 1, 31)) {
                year = c[0];
                month = c[1];
                day = c[2];
            } else {
                month = c[0];
                day = c[1];
                if self.index == 3 {
                    year = c[2];
                }
            }
        } else {
            month = self.named_month;
            if self.index == 1 {
                day = c[0];
            } else if !between(c[0], 1, 31) {
                year = c[0];
                day = c[1];
            } else {
                day = c[0];
                year = c[1];
            }
        }
        if !self.iso {
            if between(year, 0, 49) {
                year += 2000;
            } else if between(year, 50, 99) {
                year += 1900;
            }
        }
        if !(-(1 << 30)..(1 << 30)).contains(&(year as i64))
            || !between(month, 1, 12)
            || !between(day, 1, 31)
        {
            return None;
        }
        Some((year as i64, month as i64 - 1, day as i64))
    }
}

pub(super) struct TimeComposer {
    pub(super) comp: [i32; 4],
    pub(super) index: usize,
    pub(super) hour_offset: i32,
}

impl TimeComposer {
    pub(super) fn empty(&self) -> bool {
        self.index == 0
    }
    pub(super) fn expecting(&self, n: i32) -> bool {
        (self.index == 1 && between(n, 0, 59))
            || (self.index == 2 && between(n, 0, 59))
            || (self.index == 3 && between(n, 0, 999))
    }
    pub(super) fn add(&mut self, n: i32) -> bool {
        if self.index < 4 {
            self.comp[self.index] = n;
            self.index += 1;
            true
        } else {
            false
        }
    }
    pub(super) fn add_final(&mut self, n: i32) -> bool {
        if !self.add(n) {
            return false;
        }
        while self.index < 4 {
            self.comp[self.index] = 0;
            self.index += 1;
        }
        true
    }
    pub(super) fn write(&mut self) -> Option<(i64, i64, i64, i64)> {
        while self.index < 4 {
            self.comp[self.index] = 0;
            self.index += 1;
        }
        let [mut hour, minute, second, ms] = self.comp;
        if self.hour_offset != K_NONE {
            if !between(hour, 0, 12) {
                return None;
            }
            hour %= 12;
            hour += self.hour_offset;
        }
        if (!between(hour, 0, 23)
            || !between(minute, 0, 59)
            || !between(second, 0, 59)
            || !between(ms, 0, 999))
            && (hour != 24 || minute != 0 || second != 0 || ms != 0)
        {
            return None;
        }
        Some((hour as i64, minute as i64, second as i64, ms as i64))
    }
}

pub(super) struct ZoneComposer {
    pub(super) sign: i32,
    pub(super) hour: i32,
    pub(super) minute: i32,
}

impl ZoneComposer {
    pub(super) fn set(&mut self, offset_hours: i32) {
        self.sign = if offset_hours < 0 { -1 } else { 1 };
        self.hour = offset_hours * self.sign;
        self.minute = 0;
    }
    pub(super) fn set_sign(&mut self, sign: i32) {
        self.sign = if sign < 0 { -1 } else { 1 };
    }
    pub(super) fn expecting(&self, n: i32) -> bool {
        self.hour != K_NONE && self.minute == K_NONE && between(n, 0, 59)
    }
    pub(super) fn utc(&self) -> bool {
        self.hour == 0 && self.minute == 0
    }
    pub(super) fn empty(&self) -> bool {
        self.hour == K_NONE
    }
    /// `Some(None)` when there is no zone (local time).
    pub(super) fn write(&mut self) -> Option<Option<i64>> {
        if self.sign == K_NONE {
            return Some(None);
        }
        if self.hour == K_NONE {
            self.hour = 0;
        }
        if self.minute == K_NONE {
            self.minute = 0;
        }
        let total = self.hour as u32 as u64 * 3600 + self.minute as u32 as u64 * 60;
        let total = total as u32 as u64;
        if total > (1 << 30) - 1 {
            return None;
        }
        Some(Some(if self.sign < 0 {
            -(total as i64)
        } else {
            total as i64
        }))
    }
}

pub(super) fn read_milliseconds(token: Tok) -> i32 {
    let Tok::Number { value, len } = token else {
        return 0;
    };
    let mut number = value;
    let mut length = len;
    if length < 3 {
        if length == 1 {
            number *= 100;
        } else if length == 2 {
            number *= 10;
        }
    } else if length > 3 {
        if length > 9 {
            length = 9;
        }
        let mut factor = 1;
        loop {
            factor *= 10;
            length -= 1;
            if length <= 3 {
                break;
            }
        }
        number /= factor;
    }
    number
}

/// `ParseES5DateTime`: the first token it leaves to the legacy parser, `End`, or `Invalid` (no date at all).
pub(super) fn parse_es5(
    s: &mut Scanner,
    day: &mut DayComposer,
    time: &mut TimeComposer,
    tz: &mut ZoneComposer,
) -> Tok {
    if let Some(sign) = s.peek().sign() {
        let sign_token = s.next();
        if !s.peek().fixed(6) {
            return sign_token;
        }
        let year = s.next().number();
        if sign < 0 && year == 0 {
            return sign_token;
        }
        day.add(sign * year);
    } else if s.peek().fixed(4) {
        day.add(s.next().number());
    } else {
        return s.next();
    }
    if s.skip_symbol(b'-') {
        if !s.peek().fixed(2) || !between(s.peek().number(), 1, 12) {
            return s.next();
        }
        day.add(s.next().number());
        if s.skip_symbol(b'-') {
            if !s.peek().fixed(2) || !between(s.peek().number(), 1, 31) {
                return s.next();
            }
            day.add(s.next().number());
        }
    }
    if !matches!(
        s.peek(),
        Tok::Keyword {
            kind: Kw::Separator,
            ..
        }
    ) {
        if s.peek() != Tok::End {
            return s.next();
        }
    } else {
        s.next();
        if !s.peek().fixed(2) || !between(s.peek().number(), 0, 24) {
            return Tok::Invalid;
        }
        let hour_is_24 = s.peek().number() == 24;
        time.add(s.next().number());
        if !s.skip_symbol(b':') {
            return Tok::Invalid;
        }
        if !s.peek().fixed(2)
            || !between(s.peek().number(), 0, 59)
            || (hour_is_24 && s.peek().number() > 0)
        {
            return Tok::Invalid;
        }
        time.add(s.next().number());
        if s.skip_symbol(b':') {
            if !s.peek().fixed(2)
                || !between(s.peek().number(), 0, 59)
                || (hour_is_24 && s.peek().number() > 0)
            {
                return Tok::Invalid;
            }
            time.add(s.next().number());
            if s.skip_symbol(b'.') {
                if !matches!(s.peek(), Tok::Number { .. }) || (hour_is_24 && s.peek().number() > 0)
                {
                    return Tok::Invalid;
                }
                time.add(read_milliseconds(s.next()));
            }
        }
        if s.peek().keyword_z() {
            s.next();
            tz.set(0);
        } else if let Some(sign) = s.peek().sign() {
            s.next();
            tz.set_sign(sign);
            if s.peek().fixed(4) {
                let hourmin = s.next().number();
                let (hour, min) = (hourmin / 100, hourmin % 100);
                if !between(hour, 0, 23) || !between(min, 0, 59) {
                    return Tok::Invalid;
                }
                tz.hour = hour;
                tz.minute = min;
            } else {
                if !s.peek().fixed(2) || !between(s.peek().number(), 0, 23) {
                    return Tok::Invalid;
                }
                tz.hour = s.next().number();
                if !s.skip_symbol(b':') {
                    return Tok::Invalid;
                }
                if !s.peek().fixed(2) || !between(s.peek().number(), 0, 59) {
                    return Tok::Invalid;
                }
                tz.minute = s.next().number();
            }
        }
        if s.peek() != Tok::End {
            return Tok::Invalid;
        }
    }
    if tz.empty() && time.empty() {
        tz.set(0);
    }
    day.iso = true;
    Tok::End
}

/// `DateParser::Parse` + Bun's `ParseDateTimeString` + `TimeClip`: the time value `new Date(input)` holds, or `None`
/// for an invalid date. Strings without a zone are local time.
pub(super) fn js_date_parse(input: &str) -> Option<i64> {
    let bytes = parser_bytes(input);
    let mut s = Scanner::new(&bytes);
    let mut tz = ZoneComposer {
        sign: K_NONE,
        hour: K_NONE,
        minute: K_NONE,
    };
    let mut time = TimeComposer {
        comp: [0; 4],
        index: 0,
        hour_offset: K_NONE,
    };
    let mut day = DayComposer {
        comp: [0; 3],
        index: 0,
        named_month: K_NONE,
        iso: false,
    };
    let mut token = parse_es5(&mut s, &mut day, &mut time, &mut tz);
    if token == Tok::Invalid {
        return None;
    }
    let mut has_read_number = day.index != 0;
    while token != Tok::End {
        match token {
            Tok::Number { value: n, .. } => {
                has_read_number = true;
                if s.skip_symbol(b':') {
                    if s.skip_symbol(b':') {
                        if !time.empty() {
                            return None;
                        }
                        time.add(n);
                        time.add(0);
                    } else {
                        if !time.add(n) {
                            return None;
                        }
                        if s.peek() == Tok::Symbol(b'.') {
                            s.next();
                        }
                    }
                } else if s.skip_symbol(b'.') && time.expecting(n) {
                    time.add(n);
                    if !matches!(s.peek(), Tok::Number { .. }) {
                        return None;
                    }
                    let ms = read_milliseconds(s.next());
                    if ms < 0 {
                        return None;
                    }
                    time.add_final(ms);
                } else if tz.expecting(n) {
                    tz.minute = n;
                } else if time.expecting(n) {
                    time.add_final(n);
                    let peek = s.peek();
                    if peek != Tok::End
                        && peek != Tok::WhiteSpace
                        && !peek.keyword_z()
                        && peek.sign().is_none()
                    {
                        return None;
                    }
                } else {
                    if !day.add(n) {
                        return None;
                    }
                    s.skip_symbol(b'-');
                }
            }
            Tok::Keyword { kind, value, .. } => {
                if kind == Kw::AmPm && !time.empty() {
                    time.hour_offset = value;
                } else if kind == Kw::Month {
                    day.named_month = value;
                    s.skip_symbol(b'-');
                } else if kind == Kw::Zone && has_read_number {
                    tz.set(value);
                } else {
                    if has_read_number {
                        return None;
                    }
                    if matches!(s.peek(), Tok::Number { .. }) {
                        return None;
                    }
                }
            }
            Tok::Symbol(_) if token.sign().is_some() && (tz.utc() || !time.empty()) => {
                tz.set_sign(token.sign().unwrap_or(1));
                let (mut n, mut length) = (0, 0);
                if let Tok::Number { value, len } = s.peek() {
                    s.next();
                    n = value;
                    length = len;
                }
                has_read_number = true;
                if s.peek() == Tok::Symbol(b':') {
                    tz.hour = n;
                    tz.minute = K_NONE;
                } else if length == 2 || length == 1 {
                    tz.hour = n;
                    tz.minute = 0;
                } else if length == 4 || length == 3 {
                    tz.hour = n / 100;
                    tz.minute = n % 100;
                } else {
                    return None;
                }
            }
            Tok::Symbol(c) if (token.sign().is_some() || c == b')') && has_read_number => {
                return None;
            }
            _ => {}
        }
        token = s.next();
    }
    // The date is written first, then the time, then the zone; any failure makes the whole parse fail.
    let (year, month, date) = day.write()?;
    let (h, m, sec, ms) = time.write()?;
    let offset = tz.write()?;
    let value = make_day(year, month, date) as i128 * DAY_MS as i128
        + (h * HOUR_MS + m * MINUTE_MS + sec * SECOND_MS + ms) as i128;
    let value = match offset {
        None => {
            if value.abs() > (MAX_TIME + 30 * DAY_MS) as i128 {
                return None;
            }
            let wall = value as i64;
            wall as i128 - (wall - from_adjusted(wall, &zone_make_local())) as i128
        }
        Some(seconds) => {
            let utc = value - seconds as i128 * SECOND_MS as i128;
            if utc.abs() > MAX_TIME as i128 {
                return None;
            }
            utc
        }
    };
    time_clip(value)
}

// ---------------------------------------------------------------------------------------------------------------
// DateTime.make / makeZoned and automation.ts parseTime
// ---------------------------------------------------------------------------------------------------------------

/// `hasZone` of `DateTime.makeUnsafe`.
pub(super) fn has_zone(input: &str) -> bool {
    let b = input.as_bytes();
    let n = b.len();
    let digits = |r: std::ops::Range<usize>| r.clone().all(|i| b[i].is_ascii_digit());
    let sign = |i: usize| b[i] == b'+' || b[i] == b'-';
    input.contains('Z')
        || input.contains("GMT")
        || (n >= 3 && sign(n - 3) && digits(n - 2..n))
        || (n >= 5 && sign(n - 5) && digits(n - 4..n))
        || (n >= 6 && sign(n - 6) && digits(n - 5..n - 3) && b[n - 3] == b':' && digits(n - 2..n))
        || input.ends_with(']')
        || input.ends_with(['z', 'Z'])
        || (n >= 3 && input.is_char_boundary(n - 3) && input[n - 3..].eq_ignore_ascii_case("gmt"))
}

/// `DateTime.makeUnsafe(string)`: a string without a zone is read as UTC.
pub(super) fn make_from_string(input: &str) -> Option<i64> {
    if has_zone(input) {
        js_date_parse(input)
    } else {
        js_date_parse(&format!("{input}Z"))
    }
}

/// `/\d(?:z|[+-]\d{2}:?\d{2})$/i`
pub(super) fn ends_with_offset(input: &str) -> bool {
    let b = input.as_bytes();
    let n = b.len();
    let digit = |i: usize| b[i].is_ascii_digit();
    let sign = |i: usize| b[i] == b'+' || b[i] == b'-';
    (n >= 2 && (b[n - 1] == b'z' || b[n - 1] == b'Z') && digit(n - 2))
        || (n >= 6
            && digit(n - 6)
            && sign(n - 5)
            && digit(n - 4)
            && digit(n - 3)
            && digit(n - 2)
            && digit(n - 1))
        || (n >= 7
            && digit(n - 7)
            && sign(n - 6)
            && digit(n - 5)
            && digit(n - 4)
            && b[n - 3] == b':'
            && digit(n - 2)
            && digit(n - 1))
}

/// automation.ts `parseTime` (the absolute forms): an instant with an offset (`DateTime.make`), or a wall-clock time
/// in `zone` (`DateTime.makeZoned(input, {timeZone: zone, adjustForTimeZone: true})`), as epoch milliseconds.
pub fn parse_at(input: &str, zone: &Zone) -> Option<i64> {
    if ends_with_offset(input) {
        return js_date_parse(input);
    }
    let adjusted = make_from_string(input)?;
    if !(MIN_EPOCH..=MAX_EPOCH).contains(&adjusted) {
        return None;
    }
    Some(from_adjusted(adjusted, zone))
}
