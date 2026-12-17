use super::*;

/// A five-field cron expression in words (upstream `cron_words`): phrases
/// from the fullest to the shortest. A month other than every month, and
/// hours or minutes past a short list or range, have none.
pub(super) fn cron_words(cron: &str) -> Option<Vec<String>> {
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
/// The days of a cron weekday field in words (upstream `days`), reading the
/// field as the server's cron parser does.
pub(super) fn days_words(field: &str) -> Option<String> {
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
