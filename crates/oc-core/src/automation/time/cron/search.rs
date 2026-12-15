//! Next-matching-time search for cron expressions (`Cron::next` and its
//! helpers; extracted from `cron.rs`).

use super::super::{
    MAX_EPOCH, MIN_EPOCH, Parts, Set, Zone, civil_from_days, from_adjusted, make_day, parts, set,
    time_clip, to_date, true_offset, zone_make_local,
};
use super::Cron;

pub(super) fn days_in_month(t: i64) -> i64 {
    let p = parts(t);
    let last = make_day(p.year, p.month + 1, 0);
    civil_from_days(last).2
}

impl Cron {
    /// `cron.seconds.size`.
    pub fn seconds_len(&self) -> usize {
        self.seconds.len()
    }

    /// `Cron.next(cron, new Date(from))`: the first matching instant strictly after `from` (whole seconds), or
    /// `None` where upstream throws (no match within its search budget, or out of range).
    pub fn next(&self, from: i64) -> Option<i64> {
        let zone = match &self.tz {
            Some(zone) => zone.clone(),
            None => Zone::Offset(true_offset(&zone_make_local(), from)),
        };
        if !(MIN_EPOCH..=MAX_EPOCH).contains(&from) {
            return None;
        }
        let start = from;
        let utc = matches!(&zone, Zone::Named { id, .. } if id == "UTC");
        let search = Search { zone, utc, start };
        let mut cur = to_date(&search.zone, start);
        let p = parts(cur);
        cur = set(
            cur,
            Set {
                seconds: Some(p.seconds + 1),
                ms: Some(0),
                ..Default::default()
            },
        )?;
        let mut i = 0;
        loop {
            if i >= 10_000 {
                return None;
            }
            i += 1;
            let p = parts(cur);
            if let Some(moved) = self.step(cur, p, &search)? {
                cur = moved;
                continue;
            }
            if search.before_start(cur)? {
                cur = set(
                    cur,
                    Set {
                        seconds: Some(p.seconds + 1),
                        ..Default::default()
                    },
                )?;
                i = 0;
                continue;
            }
            return Some(from_adjusted(cur, &search.zone));
        }
    }

    /// The next candidate after `cur` when one of its fields doesn't match (checked from seconds up to months),
    /// `Some(None)` when all match, `None` where upstream throws.
    fn step(&self, cur: i64, p: Parts, search: &Search) -> Option<Option<i64>> {
        if let Some(moved) = self.second_step(cur, p, search)? {
            return Some(Some(moved));
        }
        if let Some(moved) = self.minute_step(cur, p, search)? {
            return Some(Some(moved));
        }
        if let Some(moved) = self.hour_step(cur, p, search)? {
            return Some(Some(moved));
        }
        if let Some(moved) = self.day_step(cur, p, search)? {
            return Some(Some(moved));
        }
        if let Some(moved) = self.month_step(cur, p, search)? {
            return Some(Some(moved));
        }
        Some(None)
    }

    fn second_step(&self, cur: i64, p: Parts, search: &Search) -> Option<Option<i64>> {
        if self.seconds.is_empty() {
            return Some(None);
        }
        let first = &self.first;
        match self.next.second[p.seconds as usize] {
            None => Some(Some(search.adjust_dst(set(
                cur,
                Set {
                    minutes: Some(p.minutes + 1),
                    seconds: Some(first.second),
                    ..Default::default()
                },
            )?)?)),
            Some(next) if next > p.seconds => Some(Some(search.adjust_dst(set(
                cur,
                Set {
                    seconds: Some(next),
                    ..Default::default()
                },
            )?)?)),
            _ => Some(None),
        }
    }

    fn minute_step(&self, cur: i64, p: Parts, search: &Search) -> Option<Option<i64>> {
        if self.minutes.is_empty() {
            return Some(None);
        }
        let first = &self.first;
        match self.next.minute[p.minutes as usize] {
            None => Some(Some(search.adjust_dst(set(
                cur,
                Set {
                    hours: Some(p.hours + 1),
                    minutes: Some(first.minute),
                    seconds: Some(first.second),
                    ..Default::default()
                },
            )?)?)),
            Some(next) if next > p.minutes => Some(Some(search.adjust_dst(set(
                cur,
                Set {
                    minutes: Some(next),
                    seconds: Some(first.second),
                    ..Default::default()
                },
            )?)?)),
            _ => Some(None),
        }
    }

    fn hour_step(&self, cur: i64, p: Parts, search: &Search) -> Option<Option<i64>> {
        if self.hours.is_empty() {
            return Some(None);
        }
        let first = &self.first;
        match self.next.hour[p.hours as usize] {
            None => {
                let moved = set(
                    cur,
                    Set {
                        date: Some(p.date + 1),
                        ..Default::default()
                    },
                )?;
                Some(Some(search.adjust_dst(set(
                    moved,
                    Set {
                        hours: Some(first.hour),
                        minutes: Some(first.minute),
                        seconds: Some(first.second),
                        ..Default::default()
                    },
                )?)?))
            }
            Some(next) if next > p.hours => Some(Some(search.adjust_dst(set(
                cur,
                Set {
                    hours: Some(next),
                    minutes: Some(first.minute),
                    seconds: Some(first.second),
                    ..Default::default()
                },
            )?)?)),
            _ => Some(None),
        }
    }

    /// The first second of the day `add` days after `t`'s.
    fn start_of_day(&self, t: i64, add: i64) -> Option<i64> {
        let first = &self.first;
        let moved = set(
            t,
            Set {
                date: Some(parts(t).date + add),
                ..Default::default()
            },
        )?;
        set(
            moved,
            Set {
                hours: Some(first.hour),
                minutes: Some(first.minute),
                seconds: Some(first.second),
                ..Default::default()
            },
        )
    }

    /// Days of the month and weekdays: both must match with `and`, else the nearer of the two wins.
    fn day_step(&self, cur: i64, p: Parts, search: &Search) -> Option<Option<i64>> {
        if self.weekdays.is_empty() && self.days.is_empty() {
            return Some(None);
        }
        let first = &self.first;
        let table = &self.next;
        if self.and {
            let day_ok = self.days.is_empty() || self.days.contains(&(p.date as u32));
            let weekday_ok =
                self.weekdays.is_empty() || self.weekdays.contains(&(p.weekday as u32));
            if !day_ok || !weekday_ok {
                return Some(Some(search.adjust_dst(self.start_of_day(cur, 1)?)?));
            }
        } else {
            let mut a = i64::MAX;
            let mut b = i64::MAX;
            if !self.weekdays.is_empty() {
                a = match table.weekday[p.weekday as usize] {
                    None => 7 - p.weekday + first.weekday,
                    Some(next) => next - p.weekday,
                };
            }
            if !self.days.is_empty() && a != 0 {
                let dim = days_in_month(cur);
                b = match table.day[p.date as usize] {
                    None => dim - p.date + first.day,
                    Some(next) if next > dim => dim - p.date + first.day,
                    Some(next) => next - p.date,
                };
            }
            let add = a.min(b);
            if add != 0 {
                return Some(Some(search.adjust_dst(self.start_of_day(cur, add)?)?));
            }
        }
        Some(None)
    }

    fn month_step(&self, cur: i64, p: Parts, search: &Search) -> Option<Option<i64>> {
        if self.months.is_empty() {
            return Some(None);
        }
        let first = &self.first;
        let month = p.month + 1;
        // `clampBoundaryDay` going forward: the first allowed day when only days of the month are set.
        let boundary_day = if !self.days.is_empty() && self.weekdays.is_empty() {
            first.day
        } else {
            1
        };
        match self.next.month[month as usize] {
            None => {
                let moved = set(
                    cur,
                    Set {
                        year: Some(p.year + 1),
                        ..Default::default()
                    },
                )?;
                let moved = set(
                    moved,
                    Set {
                        month: Some(first.month),
                        date: Some(boundary_day),
                        ..Default::default()
                    },
                )?;
                Some(Some(search.adjust_dst(set(
                    moved,
                    Set {
                        hours: Some(first.hour),
                        minutes: Some(first.minute),
                        seconds: Some(first.second),
                        ..Default::default()
                    },
                )?)?))
            }
            Some(next) if next > month => {
                let moved = set(
                    cur,
                    Set {
                        month: Some(next - 1),
                        date: Some(boundary_day),
                        ..Default::default()
                    },
                )?;
                Some(Some(search.adjust_dst(set(
                    moved,
                    Set {
                        hours: Some(first.hour),
                        minutes: Some(first.minute),
                        seconds: Some(first.second),
                        ..Default::default()
                    },
                )?)?))
            }
            _ => Some(None),
        }
    }
}

fn in_range(t: i64) -> Option<i64> {
    (MIN_EPOCH..=MAX_EPOCH).contains(&t).then_some(t)
}

/// The zone and start instant of one [`Cron::next`] search.
struct Search {
    zone: Zone,
    utc: bool,
    start: i64,
}

impl Search {
    /// Moves a candidate past a DST gap the zone skipped.
    fn adjust_dst(&self, current: i64) -> Option<i64> {
        if self.utc {
            return Some(current);
        }
        let current = in_range(current)?;
        let adjusted = to_date(&self.zone, from_adjusted(current, &self.zone));
        let drift = current - adjusted;
        if drift > 0 {
            time_clip(current as i128 + drift as i128)
        } else {
            Some(current)
        }
    }

    fn before_start(&self, current: i64) -> Option<bool> {
        if self.utc {
            return Some(false);
        }
        Some(from_adjusted(in_range(current)?, &self.zone) <= self.start)
    }
}
