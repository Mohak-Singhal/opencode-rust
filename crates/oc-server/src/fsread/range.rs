//! Single `bytes=` range header parsing.

use regex::Regex;
use std::sync::LazyLock;

/// Result of parsing a `Range` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    /// Serve the whole file (no / malformed / multi range).
    Full,
    Partial {
        start: u64,
        end: u64,
    },
    Unsatisfiable,
}

/// `^bytes=\s*(\d*)\s*-\s*(\d*)\s*$` (case-insensitive) on the trimmed header.
pub fn parse_range(header: &str, size: u64) -> Range {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^bytes=\s*(\d*)\s*-\s*(\d*)\s*$").expect("regex"));
    let Some(c) = RE.captures(header.trim()) else {
        return Range::Full;
    };
    let (a, b) = (&c[1], &c[2]);
    if a.is_empty() && b.is_empty() {
        return Range::Full;
    }
    let num = |s: &str| s.parse::<f64>().unwrap_or(f64::INFINITY);
    if a.is_empty() {
        let suffix = num(b);
        if suffix == 0.0 || size == 0 {
            return Range::Unsatisfiable;
        }
        let start = (size as f64 - suffix).max(0.0) as u64;
        return Range::Partial {
            start,
            end: size - 1,
        };
    }
    let start = num(a);
    let end = if b.is_empty() {
        (size as f64) - 1.0
    } else {
        num(b)
    };
    if start > end || start >= size as f64 {
        return Range::Unsatisfiable;
    }
    Range::Partial {
        start: start as u64,
        end: end.min(size as f64 - 1.0) as u64,
    }
}
