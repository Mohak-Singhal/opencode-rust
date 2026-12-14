//! Unit tests for `automation::time`.

use super::date_parse::js_date_parse;
use super::*;

fn named(id: &str) -> Zone {
    zone_make_named(id).unwrap()
}

#[test]
fn durations() {
    let cases: [(&str, Option<f64>); 22] = [
        ("90 seconds", Some(90_000.0)),
        ("1.5 hours", Some(5_400_000.0)),
        ("0.5 minutes", Some(30_000.0)),
        ("-1 days", Some(-86_400_000.0)),
        ("-0 seconds", Some(0.0)),
        ("1 week", Some(604_800_000.0)),
        ("1.5 millis", Some(1.5)),
        ("1.0000001 seconds", Some(1000.0001)),
        ("0.0000001 seconds", Some(0.0001)),
        ("3.333333333333 nanos", Some(3e-6)),
        ("1.4999999 nanos", Some(1e-6)),
        ("-2.5 micros", Some(-0.0025)),
        ("5\u{3000}minutes", Some(300_000.0)),
        ("1\u{FEFF}hours", Some(3_600_000.0)),
        ("Infinity", Some(f64::INFINITY)),
        ("1\u{85}hours", None),
        ("5minutes", None),
        ("5 Minutes", None),
        ("5 mins", None),
        ("5. minutes", None),
        ("+5 minutes", None),
        ("infinity", None),
    ];
    for (input, want) in cases {
        assert_eq!(duration_millis(input), want, "{input:?}");
    }
}

#[test]
fn zones() {
    let named_cases = [
        ("utc", Some("UTC")),
        ("AMERICA/NEW_YORK", Some("America/New_York")),
        ("US/Eastern", Some("US/Eastern")),
        ("etc/gmt-14", Some("Etc/GMT-14")),
        ("US/Pacific-New", Some("US/Pacific-New")),
        ("+0500", Some("+05:00")),
        ("+05", Some("+05:00")),
        ("-00:00", Some("+00:00")),
        ("-23", Some("-23:00")),
        ("+5", None),
        ("+24:00", None),
        ("GMT+05:00", None),
        (" UTC", None),
        ("Etc/GMT+13", None),
        ("Factory", None),
        ("", None),
    ];
    for (input, want) in named_cases {
        assert_eq!(
            zone_make_named(input)
                .map(|z| zone_to_string(&z))
                .as_deref(),
            want,
            "{input:?}"
        );
    }
    let string_cases = [
        ("+05", None),
        ("-23", None),
        ("+24:00", Some("+24:00")),
        ("+05:60", Some("+06:00")),
        ("+99:99", Some("+100:39")),
        ("GMT-0800", Some("-08:00")),
        ("GMT+5", None),
        ("x+05:00", None),
        ("-0000", Some("+00:00")),
        ("Europe/Kiev", Some("Europe/Kiev")),
    ];
    for (input, want) in string_cases {
        assert_eq!(
            zone_from_string(input)
                .map(|z| zone_to_string(&z))
                .as_deref(),
            want,
            "{input:?}"
        );
    }
}

#[test]
fn dates() {
    let cases: [(&str, Option<i64>); 26] = [
        ("2026-10-27T09:00Z", Some(1793091600000)),
        ("2026-10-27t09:00Z", Some(1793091600000)),
        ("2026-10-27 09:00Z", Some(1793091600000)),
        ("2026-10-27T09:00:00.1234567891234Z", Some(1793091600123)),
        ("2026-10-27T24:00Z", Some(1793145600000)),
        ("2026-02-29T00:00Z", Some(1772323200000)),
        ("2026-10-27T09:00-0530", Some(1793111400000)),
        ("2026-10-27 09:00+02", Some(1793084400000)),
        ("2026/10/27 09:00Z", Some(1793091600000)),
        ("Tue, 27 Oct 2026 09:00:00 +0200", Some(1793084400000)),
        ("Oct 27, 2026 9:00 AM GMT", Some(1793091600000)),
        ("(x) 2026-10-27 09:00Z", Some(1793091600000)),
        ("+002026-10-27T09:00Z", Some(1793091600000)),
        ("-000001-01-01T00:00Z", Some(-62198755200000)),
        ("+275760-09-13T00:00Z", Some(8640000000000000)),
        ("2026Z", Some(1767225600000)),
        ("2026-10-27T09:00+02", None),
        ("2026-10-27T9:00Z", None),
        ("2026-10-27T24:01Z", None),
        ("2026-10-27T09:00:60Z", None),
        ("2026-10-27T09:00:00.Z", None),
        ("-000000-01-01T00:00Z", None),
        ("+275760-09-14T00:00Z", None),
        ("Jan 5 2026 13:00 pm GMT", None),
        ("2026-10-27T0900Z", None),
        ("tomorrowZ", None),
    ];
    for (input, want) in cases {
        assert_eq!(js_date_parse(input), want, "{input:?}");
    }
}

#[test]
fn parse_at_times() {
    let cases: [(&str, &str, Option<i64>); 24] = [
        ("2026-10-27T09:00", "America/New_York", Some(1793106000000)),
        ("2026-10-27", "America/New_York", Some(1793073600000)),
        ("2026-10-27 9:5", "America/New_York", Some(1793106300000)),
        (
            "2026-10-27T09:00:00.000+05:30",
            "America/New_York",
            Some(1793071800000),
        ),
        (
            "2026-10-27 09:00+02",
            "America/New_York",
            Some(1793098800000),
        ),
        ("2026-10-27T09:00z", "Europe/Berlin", Some(1793091600000)),
        ("2026-10-27T09:00GMT", "Europe/Berlin", None),
        ("2026-10-27T09:00[America/New_York]", "Europe/Berlin", None),
        ("2026-10-27T9:00", "UTC", None),
        // New York springs forward at 02:00 on 2026-03-08 and falls back at 02:00 on 2026-11-01.
        ("2026-03-08T01:59", "America/New_York", Some(1772953140000)),
        ("2026-03-08T02:30", "America/New_York", Some(1772955000000)),
        ("2026-03-08T03:00", "America/New_York", Some(1772953200000)),
        ("2026-11-01T01:30", "America/New_York", Some(1793511000000)),
        ("2026-11-01T02:00", "America/New_York", Some(1793516400000)),
        // Berlin: 2026-03-29 02:00 -> 03:00, 2026-10-25 03:00 -> 02:00.
        ("2026-03-29T02:30", "Europe/Berlin", Some(1774747800000)),
        ("2026-10-25T02:30", "Europe/Berlin", Some(1792888200000)),
        // Lord Howe moves by 30 minutes.
        (
            "2026-04-05T01:30",
            "Australia/Lord_Howe",
            Some(1775313000000),
        ),
        (
            "2026-10-04T02:15",
            "Australia/Lord_Howe",
            Some(1791042300000),
        ),
        ("Oct 27 2026", "Asia/Kolkata", Some(1793039400000)),
        ("10/27/2026 9:00 PM", "Asia/Kolkata", None),
        ("2026-1-5 09:00", "UTC", Some(1767603600000)),
        ("2026-10-27T09:00", "+05:30", Some(1793071800000)),
        ("2026-10-27T09:00", "Pacific/Chatham", Some(1793042100000)),
        ("tomorrow", "UTC", None),
    ];
    for (input, zone, want) in cases {
        assert_eq!(parse_at(input, &named(zone)), want, "{input:?} in {zone}");
    }
    assert_eq!(
        parse_at("2026-10-27T09:00", &Zone::Offset(-14_400_000)),
        Some(1793106000000)
    );
}

#[test]
fn formatting() {
    assert_eq!(format_iso(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(format_iso(-62198755200001), "-000002-12-31T23:59:59.999Z");
    assert_eq!(format_iso(253402300800000), "+010000-01-01T00:00:00.000Z");
    let cases = [
        (
            1793512800000,
            "America/New_York",
            "2026-11-01T01:00:00.000-05:00",
        ),
        (
            1793509200000,
            "America/New_York",
            "2026-11-01T01:00:00.000-04:00",
        ),
        (
            1774746000000,
            "Europe/Berlin",
            "2026-03-29T03:00:00.000+02:00",
        ),
        (
            1793091600000,
            "Asia/Kolkata",
            "2026-10-27T14:30:00.000+05:30",
        ),
        (1793091600000, "+05:30", "2026-10-27T14:30:00.000+05:30"),
        (0, "UTC", "1970-01-01T00:00:00.000+00:00"),
    ];
    for (ms, zone, want) in cases {
        assert_eq!(format_iso_offset(ms, &named(zone)), want);
    }
    assert_eq!(
        format_iso_offset(1793091600000, &Zone::Offset(30_000)),
        "2026-10-27T09:00:30.000+00:01"
    );
    assert_eq!(
        format_iso_offset(1793091600000, &Zone::Offset(-2_700_000)),
        "2026-10-27T08:15:00.000-00:45"
    );
}

#[test]
fn cron_errors() {
    let cases = [
        ("0 9 * *", "Invalid number of segments in cron expression"),
        ("", "Invalid number of segments in cron expression"),
        ("61 * * * *", "Expected a value between 0 and 59"),
        ("0 0 0 * *", "Expected a value between 1 and 31"),
        ("0 0 * * 8", "Expected a value between 0 and 7"),
        ("5-1 * * * *", "Invalid value range"),
        ("*/0 * * * *", "Expected step value to be greater than 0"),
        (
            "*/61 * * * *",
            "Expected step value to be less than or equal to 59",
        ),
        (
            "*/x * * * *",
            "Expected step value to be a positive integer",
        ),
        ("0 12 L * *", "Expected a positive integer"),
        ("1,,2 * * * *", "Expected a positive integer"),
        ("0 9 * * -1", "Expected a positive integer"),
    ];
    for (expr, want) in cases {
        assert_eq!(
            cron_parse(expr, Some(&named("UTC"))).err().as_deref(),
            Some(want),
            "{expr:?}"
        );
    }
    assert_eq!(
        cron_parse_tz("0 9 * * *", "Nope/Zone").err().as_deref(),
        Some("Invalid time zone in cron expression")
    );
    assert_eq!(
        cron_parse_tz("bad", "Nope/Zone").err().as_deref(),
        Some("Invalid number of segments in cron expression")
    );
    assert_eq!(
        cron_parse("*/10 * * * * *", None).map(|c| c.seconds_len()),
        Ok(6)
    );
    assert_eq!(
        cron_parse("* 0 9 * * *", None).map(|c| c.seconds_len()),
        Ok(0)
    );
    assert_eq!(
        cron_parse("0 9 * * 1-5", None).map(|c| c.seconds_len()),
        Ok(1)
    );
    assert_eq!(cron_parse("0 9 */2 * 1", None).map(|c| c.and), Ok(true));
    assert_eq!(cron_parse("0 9 1-7 * 1", None).map(|c| c.and), Ok(false));
}

fn sequence(expr: &str, zone: &str, from: i64) -> Vec<Option<i64>> {
    let cron = cron_parse(expr, Some(&named(zone))).unwrap();
    let mut at = from;
    let mut out = Vec::new();
    for _ in 0..4 {
        let next = cron.next(at);
        out.push(next);
        match next {
            Some(n) => at = n,
            None => break,
        }
    }
    out
}

#[test]
fn cron_next() {
    let ny = "America/New_York";
    // 2026-03-08T03:00Z (Saturday evening in New York, the night clocks spring forward).
    let spring = 1772938800000;
    // 2026-11-01T04:00Z (midnight in New York, the night clocks fall back).
    let fall = 1793505600000;
    let s = |v: &[i64]| v.iter().map(|&x| Some(x)).collect::<Vec<_>>();
    assert_eq!(
        sequence("0 9 * * 1-5", ny, spring),
        s(&[1773061200000, 1773147600000, 1773234000000, 1773320400000])
    );
    assert_eq!(
        sequence("30 2 * * *", ny, spring),
        s(&[1772955000000, 1773037800000, 1773124200000, 1773210600000])
    );
    assert_eq!(
        sequence("0 */2 * * *", ny, spring),
        s(&[1772946000000, 1772953200000, 1772956800000, 1772964000000])
    );
    assert_eq!(
        sequence("30 1 * * *", ny, fall),
        s(&[1793511000000, 1793601000000, 1793687400000, 1793773800000])
    );
    assert_eq!(
        sequence("0 0 * * * *", ny, fall),
        s(&[1793509200000, 1793516400000, 1793520000000, 1793523600000])
    );
    assert_eq!(
        sequence("0 0/30 * * * *", ny, fall),
        s(&[1793507400000, 1793509200000, 1793511000000, 1793516400000])
    );
    assert_eq!(
        sequence("0 9 31 * *", ny, spring),
        s(&[1774962000000, 1780232400000, 1785502800000, 1788181200000])
    );
    assert_eq!(
        sequence("0 9 29 2 *", ny, spring),
        s(&[1835445600000, 1961676000000, 2087906400000, 2214136800000])
    );
    assert_eq!(sequence("0 0 30 2 *", ny, spring), vec![None]);
    assert_eq!(
        sequence("0 9 * * 0,7", ny, fall),
        s(&[1793541600000, 1794146400000, 1794751200000, 1795356000000])
    );
    assert_eq!(
        sequence("0 12 1,15 * *", ny, fall),
        s(&[1793552400000, 1794762000000, 1796144400000, 1797354000000])
    );
    assert_eq!(
        sequence("0 9 */2 * 1", ny, spring),
        s(&[1773061200000, 1774270800000, 1776085200000, 1777294800000])
    );
    assert_eq!(
        sequence("*/10 * * * * *", ny, spring),
        s(&[1772938810000, 1772938820000, 1772938830000, 1772938840000])
    );
    assert_eq!(
        sequence("0 9 * * sun", "Australia/Lord_Howe", spring),
        s(&[1773525600000, 1774130400000, 1774735200000, 1775341800000])
    );
    assert_eq!(
        sequence("0 9 * JAN *", ny, spring),
        s(&[1798812000000, 1798898400000, 1798984800000, 1799071200000])
    );
    // A string zone, as stored on the row.
    let cron = cron_parse_tz("0 2 * * *", "-05:00").unwrap();
    assert_eq!(cron.next(spring), Some(1772953200000));
}
