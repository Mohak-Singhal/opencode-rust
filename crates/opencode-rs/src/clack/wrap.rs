//! string-width 5.1.2, strip-ansi 7.1.0 and wrap-ansi 8.1.0: display width and hard wrapping of
//! ANSI-styled text.

use std::sync::LazyLock;

static ANSI: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"[\x1b\x{9b}][\[\]()#;?]*(?:(?:(?:(?:;[-a-zA-Z\d/#&.:=?%@~_]+)*|[a-zA-Z\d]+(?:;[-a-zA-Z\d/#&.:=?%@~_]*)*)?\x07)|(?:(?:\d{1,4}(?:;\d{0,4})*)?[\dA-PR-TZcf-ntqry=><~]))",
    )
    .expect("constant regex")
});

fn strip_ansi(s: &str) -> String {
    ANSI.replace_all(s, "").into_owned()
}

/// `stringWidth(s)` (ambiguous characters narrow).
pub fn string_width(s: &str) -> usize {
    use unicode_width::UnicodeWidthChar;
    strip_ansi(s)
        .chars()
        .map(|c| {
            let cp = c as u32;
            if cp <= 0x1f || (0x7f..=0x9f).contains(&cp) || (0x300..=0x36f).contains(&cp) {
                0
            } else if c.width() == Some(2) {
                2
            } else {
                1
            }
        })
        .sum()
}

const ESC: char = '\x1b';
const CSI8: char = '\u{9b}';

fn wrap_word(rows: &mut Vec<String>, word: &str, columns: usize) {
    let chars: Vec<char> = word.chars().collect();
    let mut inside_escape = false;
    let mut inside_link = false;
    let mut visible = string_width(&strip_ansi(
        rows.last().expect("rows always has at least one row"),
    ));
    for (index, &ch) in chars.iter().enumerate() {
        let len = string_width(ch.encode_utf8(&mut [0; 4]));
        if visible + len <= columns {
            rows.last_mut()
                .expect("rows always has at least one row")
                .push(ch);
        } else {
            rows.push(ch.to_string());
            visible = 0;
        }
        if ch == ESC || ch == CSI8 {
            inside_escape = true;
            inside_link = chars[index + 1..]
                .iter()
                .collect::<String>()
                .starts_with("]8;;");
        }
        if inside_escape {
            if inside_link {
                if ch == '\x07' {
                    inside_escape = false;
                    inside_link = false;
                }
            } else if ch == 'm' {
                inside_escape = false;
            }
            continue;
        }
        visible += len;
        if visible == columns && index < chars.len() - 1 {
            rows.push(String::new());
            visible = 0;
        }
    }
    if visible == 0
        && !rows
            .last()
            .expect("rows always has at least one row")
            .is_empty()
        && rows.len() > 1
    {
        let last = rows.pop().expect("rows.len() > 1 was checked");
        rows.last_mut()
            .expect("rows always has at least one row")
            .push_str(&last);
    }
}

fn trim_spaces_right(s: &str) -> String {
    let words: Vec<&str> = s.split(' ').collect();
    let mut last = words.len();
    while last > 0 && string_width(words[last - 1]) == 0 {
        last -= 1;
    }
    if last == words.len() {
        return s.to_string();
    }
    words[..last].join(" ") + &words[last..].concat()
}

/// ansi-styles' open → close code map.
fn close_code(code: u32) -> Option<u32> {
    Some(match code {
        0 => 0,
        1 | 2 => 22,
        3 => 23,
        4 => 24,
        53 => 55,
        7 => 27,
        8 => 28,
        9 => 29,
        30..=37 | 90..=97 => 39,
        40..=47 | 100..=107 => 49,
        _ => return None,
    })
}

static ESCAPE_CODE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?:\[(?<code>\d+)m|\]8;;(?<uri>.*)\x07)").expect("constant regex")
});

/// One line of `wrapAnsi(line, columns, {hard: true})`. `columns: None` is
/// `process.stdout.columns` being undefined: nothing wraps, but lines are still trimmed.
fn wrap_line(line: &str, columns: Option<usize>) -> String {
    if line.trim().is_empty() {
        return String::new();
    }
    let gt = |a: usize| columns.is_some_and(|c| a > c);
    let words: Vec<&str> = line.split(' ').collect();
    let lengths: Vec<usize> = words.iter().map(|w| string_width(w)).collect();
    let mut rows: Vec<String> = vec![String::new()];
    for (index, word) in words.iter().enumerate() {
        let trimmed = rows
            .last()
            .expect("rows always has at least one row")
            .trim_start()
            .to_string();
        *rows.last_mut().expect("rows always has at least one row") = trimmed;
        let mut row_length = string_width(rows.last().expect("rows always has at least one row"));
        if index != 0 && row_length > 0 {
            rows.last_mut()
                .expect("rows always has at least one row")
                .push(' ');
            row_length += 1;
        }
        if let Some(c) = columns
            && lengths[index] > c
        {
            let remaining = c as i64 - row_length as i64;
            let starting_this = 1 + (lengths[index] as i64 - remaining - 1).div_euclid(c as i64);
            let starting_next = (lengths[index] as i64 - 1).div_euclid(c as i64);
            if starting_next < starting_this {
                rows.push(String::new());
            }
            wrap_word(&mut rows, word, c);
            continue;
        }
        if gt(row_length + lengths[index]) && row_length > 0 && lengths[index] > 0 {
            rows.push(String::new());
        }
        rows.last_mut()
            .expect("rows always has at least one row")
            .push_str(word);
    }
    let rows: Vec<String> = rows.iter().map(|r| trim_spaces_right(r)).collect();
    let pre: Vec<char> = rows.join("\n").chars().collect();
    let mut out = String::new();
    let mut escape_code: Option<u32> = None;
    let mut escape_url: Option<String> = None;
    for (index, &ch) in pre.iter().enumerate() {
        out.push(ch);
        if ch == ESC || ch == CSI8 {
            let rest: String = pre[index..].iter().collect();
            if let Some(caps) = ESCAPE_CODE.captures(&rest) {
                if let Some(code) = caps.name("code") {
                    let code: u32 = code.as_str().parse().unwrap_or(0);
                    escape_code = if code == 39 { None } else { Some(code) };
                } else if let Some(uri) = caps.name("uri") {
                    escape_url = (!uri.as_str().is_empty()).then(|| uri.as_str().to_string());
                }
            }
        }
        let code = escape_code.and_then(close_code);
        if pre.get(index + 1) == Some(&'\n') {
            if escape_url.is_some() {
                out.push_str("\x1b]8;;\x07");
            }
            if let (Some(e), Some(c)) = (escape_code, code)
                && e != 0
            {
                out.push_str(&format!("\x1b[{c}m"));
            }
        } else if ch == '\n' {
            if let (Some(e), Some(_)) = (escape_code, code)
                && e != 0
            {
                out.push_str(&format!("\x1b[{e}m"));
            }
            if let Some(u) = &escape_url {
                out.push_str(&format!("\x1b]8;;{u}\x07"));
            }
        }
    }
    out
}

/// `wrapAnsi(s, columns, {hard: true})` (the string NFC-normalised first).
pub fn wrap(s: &str, columns: Option<usize>) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.nfc()
        .collect::<String>()
        .replace("\r\n", "\n")
        .split('\n')
        .map(|l| wrap_line(l, columns))
        .collect::<Vec<_>>()
        .join("\n")
}
