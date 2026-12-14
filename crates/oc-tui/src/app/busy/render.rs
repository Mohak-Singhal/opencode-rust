//! Renders the busy status line: elapsed time and token formatting, width-aware clipping.

use super::Status;
use crate::theme::{Rgba, Theme};
use crate::ui::text::*;
use crate::util::locale;

/// `12s`, `1m 05s`, `2h 03m`.
pub fn format_elapsed(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{}h {:02}m", s / 3600, (s % 3600) / 60)
    }
}

/// `950`, `1.2k`, `12k`, `3.4M`.
pub fn format_tokens(n: f64) -> String {
    let n = n.max(0.0).round();
    let short = |v: f64, unit: &str| {
        let s = if v >= 100.0 {
            format!("{v:.0}")
        } else {
            format!("{v:.1}")
        };
        format!("{}{unit}", s.strip_suffix(".0").unwrap_or(&s))
    };
    if n < 1000.0 {
        format!("{}", n as i64)
    } else if n < 1_000_000.0 {
        short(n / 1000.0, "k")
    } else {
        short(n / 1_000_000.0, "M")
    }
}

/// Rendering options for [`line`].
pub struct LineOpts<'a> {
    pub theme: &'a Theme,
    /// Spinner glyph (current frame, or a static glyph with animations off).
    pub spinner: &'a str,
    pub spinner_color: Rgba,
    /// Interrupt key (`""` hides the hint) and whether the first press already armed it.
    pub interrupt_key: &'a str,
    pub armed: bool,
    pub now: i64,
    pub width: usize,
}

/// The status line and, for a shell command, the command on the row below it (`  $ npm test`).
pub fn lines(st: &Status, o: &LineOpts) -> Vec<SLine> {
    let mut out = vec![line(st, o)];
    if let Some(cmd) = st.phase.detail() {
        let t = o.theme;
        let room = o.width.saturating_sub(4);
        if room > 0 {
            out.push(SLine::new(vec![
                seg("  $ ", fg(t.text.muted)),
                seg(locale::truncate_width(cmd, room), fg(t.text.muted)),
            ]));
        }
    }
    out
}

/// The status line, fitted to `o.width`: details are dropped (tokens, then the interrupt hint)
/// before the phrase is truncated; the elapsed time stays.
pub fn line(st: &Status, o: &LineOpts) -> SLine {
    let t = o.theme;
    let phrase = st.phase.phrase(o.now);
    let phrase_c = if st.phase.warning() {
        t.text.feedback.warning.base
    } else {
        t.text.base
    };
    let elapsed = st.started.map(|s| format_elapsed(o.now - s));
    let tokens = st.tokens.map(|(n, est)| {
        format!(
            "↓ {}{} tokens",
            if est { "~" } else { "" },
            format_tokens(n)
        )
    });
    let hint: Option<Vec<Seg>> = (!o.interrupt_key.is_empty()).then(|| {
        if o.armed {
            vec![seg(
                format!("{} again to interrupt", o.interrupt_key),
                fg(t.text.feedback.warning.base),
            )]
        } else {
            vec![
                seg(o.interrupt_key, fg(t.text.base)),
                seg(" to interrupt", fg(t.text.muted)),
            ]
        }
    });
    let details = |with_tokens: bool, with_hint: bool| -> Vec<Seg> {
        let mut parts: Vec<Vec<Seg>> = Vec::new();
        if let Some(e) = &elapsed {
            parts.push(vec![seg(e.clone(), fg(t.text.muted))]);
        }
        if with_tokens && let Some(k) = &tokens {
            parts.push(vec![seg(k.clone(), fg(t.text.muted))]);
        }
        if with_hint && let Some(h) = &hint {
            parts.push(h.clone());
        }
        if parts.is_empty() {
            return vec![];
        }
        let mut out = vec![seg(" (", fg(t.text.muted))];
        for (k, p) in parts.into_iter().enumerate() {
            if k > 0 {
                out.push(seg(" · ", fg(t.text.muted)));
            }
            out.extend(p);
        }
        out.push(seg(")", fg(t.text.muted)));
        out
    };
    let head = |p: String| {
        vec![
            seg(o.spinner, fg(o.spinner_color)),
            seg(" ", fg(t.text.base)),
            seg(p, fg(phrase_c)),
        ]
    };
    let width_of = |segs: &[Seg]| segs.iter().map(|s| s.width()).sum::<usize>();
    for (k, h) in [(true, true), (false, true), (true, false), (false, false)] {
        let mut segs = head(phrase.clone());
        segs.extend(details(k, h));
        if width_of(&segs) <= o.width {
            return SLine::new(segs);
        }
    }
    // Truncate the phrase, keeping the elapsed time when there is room for a few phrase cells.
    let tail = details(false, false);
    let room = o.width.saturating_sub(2 + width_of(&tail));
    let (phrase, tail) = if room >= 8 {
        (locale::truncate_width(&phrase, room), tail)
    } else {
        (
            locale::truncate_width(&phrase, o.width.saturating_sub(2)),
            vec![],
        )
    };
    if o.width < 2 {
        return SLine::new(vec![]);
    }
    let mut segs = head(phrase);
    segs.extend(tail);
    SLine::new(clip(&segs, o.width))
}
