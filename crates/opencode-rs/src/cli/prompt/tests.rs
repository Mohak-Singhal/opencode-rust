//! Unit tests for the prompts, driven through `ScriptTerminal`.

use super::date::make_date_parts;
use super::number::js_round;
use super::number::{js_parse_float, js_parse_int};
use super::*;

fn plain() -> Theme {
    Theme::new(false)
}

fn w(text: &str) -> String {
    platform_figures(text)
}

#[test]
fn js_numbers() {
    assert_eq!(js_parse_int("12a"), 12.0);
    assert!(js_parse_int("-").is_nan());
    assert_eq!(js_parse_int("0x1f"), 31.0);
    assert_eq!(js_number(js_parse_int("-0")), "0");
    assert_eq!(
        js_number(js_parse_int("1234567890123456789012")),
        "1.2345678901234568e+21"
    );
    assert_eq!(js_parse_int("1e+215"), 1.0);
    assert_eq!(js_parse_float("1.5e3x"), 1500.0);
    assert_eq!(js_parse_float("-.5"), -0.5);
    assert!(js_parse_float(".").is_nan());
    assert_eq!(js_round(-2.5), -2.0);
    assert_eq!(js_round(2.5), 3.0);
}

#[test]
fn confirm_frames() {
    let mut term = ScriptTerminal::new(&["x", "y"], 80);
    let value = run(
        &Confirm::new("Continue?", false, &Theme::new(true)),
        &mut term,
    )
    .unwrap();
    assert!(value);
    assert_eq!(
        term.out,
        w(
            "\x1b[?25l\x1b[96m?\x1b[0m \x1b[1mContinue?\x1b[0m \x1b[90m›\x1b[0m \x1b[90m(y/N)\x1b[0m\x07\
         \x1b[2K\x1b[G\x1b[2K\x1b[G\x1b[32m✔\x1b[0m \x1b[1mContinue?\x1b[0m \x1b[90m…\x1b[0m yes\n\x1b[?25h"
        )
    );
}

#[test]
fn confirm_regexes_and_enter() {
    for (keys, expected) in [("\r", false), ("T", true), ("f", false), ("N", false)] {
        let mut term = ScriptTerminal::new(&[keys], 80);
        assert_eq!(
            run(&Confirm::new("Q", false, &plain()), &mut term),
            Ok(expected),
            "{keys:?}"
        );
    }
    let mut term = ScriptTerminal::new(&["\x03"], 80);
    assert_eq!(
        run(&Confirm::new("Q", true, &plain()), &mut term),
        Err(Quit)
    );
    assert_eq!(term.out, w("\x1b[?25l? Q › (Y/n)\x07\x1b[?25h"));
}

#[test]
fn text_editing_and_validation() {
    let mut prompt = Text::new("Name", TextKind::Text, &plain());
    prompt.validate = Box::new(|v| {
        if v.is_empty() {
            Err("required\nnow".into())
        } else {
            Ok(v.to_string())
        }
    });
    let mut term = ScriptTerminal::new(&["\r", "ab", "\x1b[D", "c", "\x01", "\x15", "z", "\r"], 20);
    assert_eq!(run(&prompt, &mut term), Ok("z".into()));
    let frames: Vec<&str> = term.out.split("\x1b[2K\x1b[G").collect();
    assert_eq!(frames[0], w("? Name › "));
    // the error frame: saved cursor, the error lines, restored cursor
    assert!(frames[2].starts_with(&w("? Name › \x1b[s\n› required\nnow\x1b[u")));
    // clearing it moves down over the error, erases it and the prompt line
    assert!(
        term.out
            .contains("\x1b[2B\x1b[2K\x1b[1A\x1b[2K\x1b[1A\x1b[2K\x1b[G")
    );
    assert!(term.out.contains(&w("? Name › acb\x1b[1D")));
    assert!(term.out.ends_with(&w("✔ Name … z\n\x1b[?25h")));
}

#[test]
fn hidden_shows_nothing() {
    let mut term = ScriptTerminal::new(&["abc", "\r"], 80);
    assert_eq!(
        run(&Text::new("Token", TextKind::Hidden, &plain()), &mut term),
        Ok("abc".into())
    );
    assert!(
        term.out
            .starts_with(&w("? Token › \x1b[2K\x1b[G\x1b[2K\x1b[G? Token › \x1b[2K"))
    );
    assert!(term.out.ends_with(&w("✔ Token … \n\x1b[?25h")));
}

#[test]
fn password_masks_and_tab_default() {
    let mut prompt = Text::new("Secret", TextKind::Password, &plain());
    prompt.default = "pw".into();
    let mut term = ScriptTerminal::new(&["\x15", "\t", "x\r"], 80);
    assert_eq!(run(&prompt, &mut term), Ok("pwx".into()));
    assert!(term.out.starts_with(&w("? Secret › **")));
    assert!(term.out.ends_with(&w("✔ Secret … ***\n\x1b[?25h")));
}

#[test]
fn int_prompt() {
    let mut prompt = Number::int("Count", &plain());
    prompt.default = Some(1.0);
    prompt.min = 1.0;
    prompt.max = 2.0;
    let mut term = ScriptTerminal::new(
        &["k", "k", "\r", "\x7f", "a", "-", "\r", "\x15", "2", "\r"],
        80,
    );
    assert_eq!(run(&prompt, &mut term), Ok(2.0));
    assert!(term.out.contains(&w(
        "? Count › 3\x1b[s\n› 3 must be less than or equal to 2\x1b[u"
    )));
    // "a" beeps (NaN), "-" starts a negative number, which alone is no integer
    assert!(term.out.contains(&w(
        "? Count › -\x1b[s\n› Must provide an integer value\x1b[u"
    )));
    assert!(term.out.contains(&w("? Count › -\x1b[2K")));
}

#[test]
fn number_prompt_rounds() {
    let mut term = ScriptTerminal::new(&["1", ".", ".", "2", "5", "6", "\r"], 80);
    assert_eq!(run(&Number::float("N", &plain()), &mut term), Ok(1.26));
    assert!(term.out.contains(&w("? N › 1.\x07")));
    assert!(term.out.ends_with(&w("✔ N … 1.256\n\x1b[?25h")));
}

#[test]
fn select_pages_and_wraps() {
    let choices: Vec<Choice> = (0..12)
        .map(|i| Choice {
            title: format!("c{i}"),
            description: Some(format!("d{i}")),
            disabled: false,
        })
        .collect();
    let mut term = ScriptTerminal::new(&["\x1b[A", "j", "\r"], 80);
    assert_eq!(
        run(&Select::new(Some("Pick"), choices, &plain()), &mut term),
        Ok(0)
    );
    let first: Vec<&str> = term.out.split("\x1b[2K").next().unwrap().lines().collect();
    assert_eq!(first[0], w("\x1b[?25l? Pick › "));
    assert_eq!(first[1], w("❯ c0 - d0"));
    assert_eq!(first[10], "↓ c9 ");
    // the cursor on the last choice shows the last page with an up arrow
    assert!(term.out.contains(&w("? Pick › \n↑ c2 \n")));
    assert!(term.out.contains(&w("❯ c11 - d11")));
    assert!(term.out.ends_with(&w("✔ Pick …  c0\n\x1b[?25h")));
}

#[test]
fn toggle_prompt() {
    let mut term = ScriptTerminal::new(&["\x1b[C", " ", "\t", "\r"], 80);
    let toggle = Toggle {
        message: "Run?".into(),
        initial: true,
        active: "yes".into(),
        inactive: "no".into(),
        theme: Theme::new(true),
    };
    assert_eq!(run(&toggle, &mut term), Ok(true));
    assert!(term.out.contains("\x1b[4m\x1b[96mno\x1b[0m\x07"));
    assert!(
        term.out
            .ends_with("\x1b[4m\x1b[37myes\x1b[0m \x1b[90m/\x1b[0m no\n\x1b[?25h")
    );
}

#[test]
fn erase_measures_wrapped_rows() {
    assert_eq!(erase_text("abcdef\nxy", 3), ansi::erase_lines(3));
    assert_eq!(erase_text("abc", 0), "\x1b[2K\x1b[1G");
    assert_eq!(count_lines("abcd\n", 3), 2);
}

#[test]
fn date_parts_and_editing() {
    let parts = make_date_parts("YYYY-MM-DD HH:mm:ss");
    let kinds: Vec<String> = parts.iter().map(|p| p.token.clone()).collect();
    assert_eq!(
        kinds,
        [
            "YYYY", "-", "MM", "-", "DD", " ", "HH", ":", "mm", ":", "ss"
        ]
    );
    let merged = make_date_parts(r#"\a"b c"Do"#);
    assert_eq!(
        merged.iter().map(|p| p.token.as_str()).collect::<Vec<_>>(),
        ["ab c", "Do"]
    );
    let start = JsDate::make(Fields {
        year: 2024.0,
        month: 0.0,
        date: 31.0,
        hours: 23.0,
        minutes: 5.0,
        seconds: 0.0,
        ms: 0.0,
    });
    let mut prompt = DatePrompt::new("When", &plain());
    prompt.initial = start;
    // year: type 2025; tab to month, up (Jan 31 -> Mar 3 2025 by JS overflow), right to day, type
    // 0 (day 0 of March is Feb 28) and 7: Feb 7
    let mut term = ScriptTerminal::new(
        &[
            "2", "0", "2", "5", "\t", "\x1b[A", "\x1b[C", "0", "7", "x", "\r",
        ],
        80,
    );
    let date = run(&prompt, &mut term).unwrap();
    let f = date.fields();
    assert_eq!(
        (f.year, f.month, f.date, f.hours, f.minutes),
        (2025.0, 1.0, 7.0, 23.0, 5.0)
    );
    assert!(term.out.contains(&w("? When › 2025-03-03 23:05:00")));
    assert!(
        term.out
            .ends_with(&w("✔ When … 2025-02-07 23:05:00\n\x1b[?25h"))
    );
    assert_eq!(
        JsDate(1_700_000_000_123.0).to_iso_string(),
        "2023-11-14T22:13:20.123Z"
    );
    assert!(term.out.contains("\x07"));
}
