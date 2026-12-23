//! Logo data (`src/logo.ts`, verbatim), logo rendering and the exit epilogue
//! (`src/util/presentation.ts`).

use super::text::{SLine, Seg};
use crate::theme::{Theme, tint};
use ratatui::style::{Modifier, Style};

pub const LOGO_LEFT: [&str; 4] = [
    "                   ",
    "█▀▀█ █▀▀█ █▀▀█ █▀▀▄",
    "█__█ █__█ █^^^ █__█",
    "▀▀▀▀ █▀▀▀ ▀▀▀▀ ▀~~▀",
];
pub const LOGO_RIGHT: [&str; 4] = [
    "             ▄     ",
    "█▀▀▀ █▀▀█ █▀▀█ █▀▀█",
    "█___ █__█ █__█ █^^^",
    "▀▀▀▀ ▀▀▀▀ ▀▀▀▀ ▀▀▀▀",
];
pub const GO_LEFT: [&str; 4] = ["    ", "█▀▀▀", "█_^█", "▀▀▀▀"];
pub const GO_RIGHT: [&str; 4] = ["    ", "█▀▀█", "█__█", "▀▀▀▀"];

/// Explicit `opencode-rs` block wordmark; the old upstream artwork ended in `-d`.
/// Three-row, four-cell glyphs keep the full name legible without terminal font dependencies.
fn rust_wordmark() -> [String; 3] {
    let glyph = |c| -> [&'static str; 3] {
        match c {
            'o' => ["█▀▀█", "█  █", "▀▀▀▀"],
            'p' => ["█▀▀█", "█▀▀▀", "▀   "],
            'e' => ["█▀▀▀", "█▀▀ ", "▀▀▀▀"],
            'n' => ["█▀▀█", "█  █", "▀  ▀"],
            'c' => ["█▀▀▀", "█   ", "▀▀▀▀"],
            'd' => ["█▀▀█", "█  █", "▀▀▀▀"],
            'r' => ["█▀▀█", "█▀▀ ", "▀  ▀"],
            's' => ["█▀▀▀", "▀▀▀█", "▀▀▀▀"],
            '-' => ["    ", " ▀▀ ", "    "],
            _ => ["    ", "    ", "    "],
        }
    };
    std::array::from_fn(|row| {
        "opencode-rs"
            .chars()
            .map(|c| glyph(c)[row])
            .collect::<Vec<_>>()
            .join(" ")
    })
}

pub fn logo_line(text: &str, t: &Theme, fg: crate::theme::Rgba, bold: bool) -> Vec<Seg> {
    let shadow = tint(t.background.base, fg, 0.25);
    let mut base = Style::default().fg(fg.tui());
    if bold {
        base = base.add_modifier(Modifier::BOLD);
    }
    text.chars()
        .map(|c| match c {
            '_' => Seg::new(" ", base.bg(shadow.tui())),
            '^' => Seg::new("▀", base.bg(shadow.tui())),
            '~' => Seg::new("▀", Style::default().fg(shadow.tui())),
            ',' => Seg::new("▄", Style::default().fg(shadow.tui())),
            other => Seg::new(other.to_string(), base),
        })
        .collect()
}

/// Logo lines for the terminal size (`src/component/logo.tsx` breakpoints).
pub fn logo(t: &Theme, w: u16, h: u16) -> Vec<SLine> {
    if h < 12 {
        return vec![];
    }
    let art = rust_wordmark();
    if w < 54 {
        // Never clip a word into a misleading suffix on narrow terminals.
        return vec![SLine::new(vec![Seg::new(
            "opencode-rs",
            Style::default()
                .fg(t.text.base.tui())
                .add_modifier(Modifier::BOLD),
        )])];
    }
    art.iter()
        .map(|line| SLine::new(logo_line(line, t, t.text.base, true)))
        .collect()
}

fn ansi_logo_half(line: &str, fg: &str, shadow: &str, bg: &str) -> String {
    let reset = "\x1b[0m";
    let mut out = String::new();
    for c in line.chars() {
        match c {
            '_' => out.push_str(&format!("{bg} {reset}")),
            '^' => out.push_str(&format!("{fg}{bg}▀{reset}")),
            '~' => out.push_str(&format!("{shadow}▀{reset}")),
            ' ' => out.push(' '),
            other => out.push_str(&format!("{fg}{other}{reset}")),
        }
    }
    out
}

/// `sessionEpilogue({title, sessionID})`.
pub fn session_epilogue(title: &str, session_id: &str) -> String {
    epilogue(Some((title, session_id)), None)
}

/// `epilogue({session, updatedVersion})`: the wordmark, "Run opencode-rs to use <version>" after an install, then the
/// session and how to continue it.
pub fn epilogue(session: Option<(&str, &str)>, updated_version: Option<&str>) -> String {
    let reset = "\x1b[0m";
    let bold = "\x1b[1m";
    let dim = "\x1b[90m";
    let mut lines = Vec::new();
    for line in rust_wordmark() {
        lines.push(format!("  {}", ansi_logo_half(&line, reset, reset, reset)));
    }
    lines.push(format!("  {bold}opencode-rs{reset}"));
    lines.push(String::new());
    if let Some(v) = updated_version {
        lines.push(format!(
            "  {dim}Run {reset}{bold}opencode-rs{reset}{dim} to use {reset}{bold}{v}{reset}"
        ));
        lines.push(String::new());
    }
    if let Some((title, session_id)) = session {
        lines.push(format!(
            "  {dim}{:<10}{reset}{bold}{title}{reset}",
            "Session"
        ));
        lines.push(format!(
            "  {dim}{:<10}{reset}{bold}opencode-rs -s {session_id}{reset}",
            "Continue"
        ));
        lines.push(String::new());
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    #[test]
    fn rust_wordmark_has_full_suffix_and_consistent_width() {
        let rows = super::rust_wordmark();
        assert!(rows.iter().all(|row| row.chars().count() == 54));
        assert!(rows[0].ends_with("█▀▀█ █▀▀▀"));
    }

    #[test]
    fn epilogue_format() {
        let e = super::session_epilogue("Fix bug", "ses_1");
        assert!(e.contains("\x1b[90mSession   \x1b[0m\x1b[1mFix bug\x1b[0m"));
        assert!(e.contains("Continue  \x1b[0m\x1b[1mopencode-rs -s ses_1"));
        assert!(e.contains("\x1b[1mopencode-rs\x1b[0m"));
        assert_eq!(e.lines().count(), 7);
    }
}
