//! String and capture helpers shared by the block tokenizers, plus table cell splitting.

use super::patterns::INDENT_CODE_COMP;
use fancy_regex::Regex;

pub(super) fn exec<'a>(r: &Regex, src: &'a str) -> Option<fancy_regex::Captures<'a>> {
    r.captures(src).ok().flatten()
}

pub(super) fn cap<'a>(c: &fancy_regex::Captures<'a>, i: usize) -> Option<&'a str> {
    c.get(i).map(|m| m.as_str())
}

pub(super) fn rtrim(s: &str, c: char) -> &str {
    s.trim_end_matches(c)
}

pub(super) fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// Indentation of the first non-space character (`search(/[^ ]/)`), -1 when none.
pub(super) fn non_space(s: &str) -> i64 {
    s.find(|c| c != ' ').map(|i| i as i64).unwrap_or(-1)
}

pub(super) fn indent_code_compensation(raw: &str, text: &str) -> String {
    let Some(m) = INDENT_CODE_COMP.captures(raw) else {
        return text.to_string();
    };
    let indent = m[1].len();
    text.split('\n')
        .map(|node| {
            let lead = node.len() - node.trim_start().len();
            if lead == 0 {
                return node.to_string();
            }
            if lead >= indent {
                node[indent..].to_string()
            } else {
                node.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `splitCells(row, count)`.
pub fn split_cells(row: &str, count: Option<usize>) -> Vec<String> {
    let mut out = String::new();
    let chars: Vec<char> = row.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if *c == '|' {
            let mut escaped = false;
            let mut j = i;
            while j > 0 && chars[j - 1] == '\\' {
                escaped = !escaped;
                j -= 1;
            }
            out.push_str(if escaped { "|" } else { " |" });
        } else {
            out.push(*c);
        }
    }
    let mut cells: Vec<String> = out.split(" |").map(|s| s.to_string()).collect();
    if cells.first().is_some_and(|c| js_trim(c).is_empty()) {
        cells.remove(0);
    }
    if cells.last().is_some_and(|c| js_trim(c).is_empty()) {
        cells.pop();
    }
    if let Some(n) = count {
        if cells.len() > n {
            cells.truncate(n);
        } else {
            while cells.len() < n {
                cells.push(String::new());
            }
        }
    }
    cells
        .into_iter()
        .map(|c| js_trim(&c).replace("\\|", "|"))
        .collect()
}
