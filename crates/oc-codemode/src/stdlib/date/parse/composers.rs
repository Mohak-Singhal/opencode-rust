//! Date parser composers (split from `parse` for size): timezone, time,
//! and day composition plus millisecond tokens.

use super::{MAX_SIGNIFICANT_DIGITS, NONE, Tok, between};
pub(super) struct TimeZoneComposer {
    pub(super) sign: i32,
    pub(super) hour: i32,
    pub(super) minute: i32,
}

impl TimeZoneComposer {
    pub(super) fn set(&mut self, offset_in_hours: i32) {
        self.sign = if offset_in_hours < 0 { -1 } else { 1 };
        self.hour = offset_in_hours * self.sign;
        self.minute = 0;
    }
    pub(super) fn set_sign(&mut self, sign: i32) {
        self.sign = if sign < 0 { -1 } else { 1 };
    }
    pub(super) fn is_expecting(&self, n: i32) -> bool {
        self.hour != NONE && self.minute == NONE && is_minute(n)
    }
    pub(super) fn is_utc(&self) -> bool {
        self.hour == 0 && self.minute == 0
    }
    pub(super) fn is_empty(&self) -> bool {
        self.hour == NONE
    }
    /// The UTC offset in seconds, `Some(None)` without a zone, or `None` when it cannot be represented.
    pub(super) fn write(&mut self) -> Option<Option<i32>> {
        if self.sign == NONE {
            return Some(None);
        }
        if self.hour == NONE {
            self.hour = 0;
        }
        if self.minute == NONE {
            self.minute = 0;
        }
        let total = (self.hour as u32)
            .wrapping_mul(3600)
            .wrapping_add((self.minute as u32).wrapping_mul(60));
        if total > i32::MAX as u32 {
            return None;
        }
        let total = total as i32;
        Some(Some(if self.sign < 0 { -total } else { total }))
    }
}

pub(super) fn is_minute(x: i32) -> bool {
    between(x, 0, 59)
}
pub(super) fn is_hour(x: i32) -> bool {
    between(x, 0, 23)
}
pub(super) fn is_second(x: i32) -> bool {
    between(x, 0, 59)
}
pub(super) fn is_millisecond(x: i32) -> bool {
    between(x, 0, 999)
}
pub(super) fn is_month(x: i32) -> bool {
    between(x, 1, 12)
}
pub(super) fn is_day(x: i32) -> bool {
    between(x, 1, 31)
}

pub(super) struct TimeComposer {
    pub(super) comp: [i32; 4],
    pub(super) index: usize,
    pub(super) hour_offset: i32,
}

impl TimeComposer {
    pub(super) fn is_empty(&self) -> bool {
        self.index == 0
    }
    pub(super) fn is_expecting(&self, n: i32) -> bool {
        (self.index == 1 && is_minute(n))
            || (self.index == 2 && is_second(n))
            || (self.index == 3 && is_millisecond(n))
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
    pub(super) fn write(&mut self) -> Option<[i32; 4]> {
        while self.index < 4 {
            self.comp[self.index] = 0;
            self.index += 1;
        }
        let [mut hour, minute, second, ms] = self.comp;
        if self.hour_offset != NONE {
            if !between(hour, 0, 12) {
                return None;
            }
            hour %= 12;
            hour += self.hour_offset;
        }
        if !is_hour(hour) || !is_minute(minute) || !is_second(second) || !is_millisecond(ms) {
            // A 24th hour is allowed if minutes, seconds, and milliseconds are 0.
            if hour != 24 || minute != 0 || second != 0 || ms != 0 {
                return None;
            }
        }
        Some([hour, minute, second, ms])
    }
}

pub(super) struct DayComposer {
    pub(super) comp: [i32; 3],
    pub(super) index: usize,
    pub(super) named_month: i32,
    pub(super) is_iso_date: bool,
}

impl DayComposer {
    pub(super) fn is_empty(&self) -> bool {
        self.index == 0
    }
    pub(super) fn add(&mut self, n: i32) -> bool {
        if self.index < 3 {
            self.comp[self.index] = n;
            self.index += 1;
            true
        } else {
            false
        }
    }
    /// (year, 0-based month, day).
    pub(super) fn write(&mut self) -> Option<(i32, i32, i32)> {
        if self.index < 1 {
            return None;
        }
        while self.index < 3 {
            self.comp[self.index] = 1;
            self.index += 1;
        }
        let mut year = 0;
        let month;
        let day;
        if self.named_month == NONE {
            if self.is_iso_date || (self.index == 3 && !is_day(self.comp[0])) {
                year = self.comp[0];
                month = self.comp[1];
                day = self.comp[2];
            } else {
                month = self.comp[0];
                day = self.comp[1];
                if self.index == 3 {
                    year = self.comp[2];
                }
            }
        } else {
            month = self.named_month;
            if self.index == 1 {
                day = self.comp[0];
            } else if !is_day(self.comp[0]) {
                year = self.comp[0];
                day = self.comp[1];
            } else {
                day = self.comp[0];
                year = self.comp[1];
            }
        }
        if !self.is_iso_date {
            if between(year, 0, 49) {
                year += 2000;
            } else if between(year, 50, 99) {
                year += 1900;
            }
        }
        if !is_month(month) || !is_day(day) {
            return None;
        }
        Some((year, month - 1, day))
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
        if length > MAX_SIGNIFICANT_DIGITS {
            length = MAX_SIGNIFICANT_DIGITS;
        }
        let mut factor = 1;
        while length > 3 {
            factor *= 10;
            length -= 1;
        }
        number /= factor;
    }
    number
}
