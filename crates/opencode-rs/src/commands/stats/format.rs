//! Number, text and color formatting shared by the stats renderers.

use super::*;

pub(super) struct Palette {
    pub(super) primary: &'static str,
    pub(super) activity: [&'static str; 4],
}

pub(super) fn palette() -> Palette {
    let bg = std::env::var("COLORFGBG").ok().and_then(|v| {
        v.rsplit(';')
            .next()
            .and_then(|s| s.trim().parse::<f64>().ok())
    });
    match bg {
        Some(b) if b >= 7.0 => Palette {
            primary: "38;2;59;125;216",
            activity: [
                "38;2;153;169;192",
                "38;2;122;155;200",
                "38;2;90;140;208",
                "38;2;59;125;216",
            ],
        },
        Some(_) => Palette {
            primary: "38;2;250;178;131",
            activity: [
                "38;2;117;99;87",
                "38;2;161;125;102",
                "38;2;206;152;116",
                "38;2;250;178;131",
            ],
        },
        None => Palette {
            primary: "36",
            activity: ["2;36", "36", "1;36", "1;96"],
        },
    }
}

pub(super) fn style(v: &str, code: &str, color: bool) -> String {
    if color {
        format!("\x1b[{code}m{v}\x1b[0m")
    } else {
        v.to_string()
    }
}

fn trim_decimal(v: f64) -> String {
    let s = format!("{v:.1}");
    s.strip_suffix(".0").map(String::from).unwrap_or(s)
}

/// `toLocaleString("en-US")` for integers.
pub fn grouped(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

pub fn format_number(v: f64) -> String {
    if v >= 1e9 {
        format!("{}b", trim_decimal(v / 1e9))
    } else if v >= 1e6 {
        format!("{}m", trim_decimal(v / 1e6))
    } else if v >= 1e3 {
        format!("{}k", trim_decimal(v / 1e3))
    } else {
        grouped(v.round() as i64)
    }
}

pub fn format_percent(v: f64) -> String {
    if v >= 10.0 {
        format!("{v:.1}%")
    } else {
        format!("{v:.2}%")
    }
}

pub(super) fn format_duration(v: f64) -> String {
    if v < 1000.0 {
        format!("{}ms", v.round() as i64)
    } else {
        format!("{}s", trim_decimal(v / 1000.0))
    }
}

pub(super) fn n(v: &Value, p: &str) -> f64 {
    v.pointer(p).and_then(Value::as_f64).unwrap_or(0.0)
}

pub(super) fn total_tokens(t: &Value) -> f64 {
    n(t, "/input")
        + n(t, "/output")
        + n(t, "/reasoning")
        + n(t, "/cache/read")
        + n(t, "/cache/write")
}

pub(super) fn metric(v: f64, noun: &str, p: &Palette, color: bool) -> String {
    format!(
        "{} {noun}{}",
        style(&format_number(v), &format!("1;{}", p.primary), color),
        if v == 1.0 { "" } else { "s" }
    )
}

pub(super) fn truncate(v: &str, w: usize) -> String {
    let units: Vec<u16> = v.encode_utf16().collect();
    if units.len() <= w {
        v.to_string()
    } else {
        format!(
            "{}…",
            String::from_utf16_lossy(&units[..w.saturating_sub(1)])
        )
    }
}

fn pad_start(s: &str, w: usize) -> String {
    format!(
        "{}{s}",
        " ".repeat(w.saturating_sub(s.encode_utf16().count()))
    )
}

pub(super) fn table_row(a: &str, b: &str, c: &str, d: &str) -> String {
    format!(
        "{}{}{}{}",
        super::super::auth::pad(&truncate(a, 34), 34),
        pad_start(b, 10),
        pad_start(c, 12),
        pad_start(d, 12)
    )
}
