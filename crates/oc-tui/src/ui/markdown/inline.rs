//! Plain-text span scanners: bare URLs (`detectLinks`) and inline math (`$…$`, `\(…\)`).

/// Bare `http(s)://` URLs in plain text as `detectLinks` (OpenTUI 0.7) finds them: up to whitespace, `<`, `>`, `"`
/// or a backtick, without trailing `.,!?;:]}'` or an unbalanced `)`. Byte ranges.
pub fn bare_urls(text: &str) -> Vec<(usize, usize)> {
    static BARE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)https?://[^\s<>"`]+"#).expect("constant regex pattern is valid")
    });
    let mut out = Vec::new();
    for m in BARE.find_iter(text) {
        let mut url = m.as_str();
        let open = url.matches('(').count();
        let mut close = url.matches(')').count();
        while let Some(last) = url.chars().last() {
            if last == ')' && close > open {
                close -= 1;
            } else if !".,!?;:]}'".contains(last) {
                break;
            }
            url = &url[..url.len() - last.len_utf8()];
        }
        if !url.is_empty() {
            out.push((m.start(), m.start() + url.len()));
        }
    }
    out
}

/// Split prose into (plain, Option<tex>) segments at `$…$` / `\(…\)` spans.
/// A `$` candidate needs a non-space after the opener and before the closer
/// (so "not $5 or $10." stays text), and non-empty content without newlines.
pub fn split_math_segments(text: &str) -> Vec<(String, Option<String>)> {
    let bytes: Vec<char> = text.chars().collect();
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    let mut plain = String::new();
    let mut i = 0usize;
    let flush = |plain: &mut String, out: &mut Vec<(String, Option<String>)>| {
        if !plain.is_empty() {
            out.push((std::mem::take(plain), None));
        }
    };
    while i < bytes.len() {
        if bytes[i] == '$'
            && i + 1 < bytes.len()
            && !bytes[i + 1].is_whitespace()
            && bytes[i + 1] != '$'
        {
            // find closing $
            let mut j = i + 1;
            let mut end: Option<usize> = None;
            while j < bytes.len() {
                if bytes[j] == '\n' {
                    break;
                }
                if bytes[j] == '$' && !bytes[j - 1].is_whitespace() {
                    end = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(e) = end.filter(|e| *e > i + 1) {
                let tex: String = bytes[i + 1..e].iter().collect();
                flush(&mut plain, &mut out);
                out.push((bytes[i..=e].iter().collect(), Some(tex)));
                i = e + 1;
                continue;
            }
        }
        if bytes[i] == '\\' && i + 1 < bytes.len() && bytes[i + 1] == '(' {
            let mut j = i + 2;
            let mut end: Option<usize> = None;
            while j + 1 < bytes.len() {
                if bytes[j] == '\\' && bytes[j + 1] == ')' {
                    end = Some(j);
                    break;
                }
                if bytes[j] == '\n' {
                    break;
                }
                j += 1;
            }
            if let Some(e) = end.filter(|e| *e > i + 2) {
                let tex: String = bytes[i + 2..e].iter().collect();
                flush(&mut plain, &mut out);
                out.push((bytes[i..e + 2].iter().collect(), Some(tex)));
                i = e + 2;
                continue;
            }
        }
        plain.push(bytes[i]);
        i += 1;
    }
    flush(&mut plain, &mut out);
    if out.is_empty() {
        out.push((String::new(), None));
    }
    out
}
