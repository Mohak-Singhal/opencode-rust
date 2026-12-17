use super::*;

/// The video types `<video>` opens: MP4, MOV and M4V (upstream `PLAYABLE_EXTENSION` mimes).
pub(super) const PLAYABLE_MIMES: [&str; 3] = ["video/mp4", "video/quicktime", "video/x-m4v"];

fn reply_media_mime(name: &str, flavor: Flavor) -> Option<&'static str> {
    let base = flavor.basename(name).to_ascii_lowercase();
    match base.rsplit_once('.') {
        Some((_, ext)) if !base.starts_with('.') || base[1..].contains('.') => match ext {
            "mp4" => Some("video/mp4"),
            "mov" => Some("video/quicktime"),
            "m4v" => Some("video/x-m4v"),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a line names a playable video extension anywhere, in any case.
fn names_video(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    [".mp4", ".mov", ".m4v"]
        .iter()
        .any(|ext| lower.contains(ext))
}

/// JavaScript's `\s` under the `u` flag.
fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
    ) || matches!(
        c,
        '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

fn word_char(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

fn delimiter(c: char) -> bool {
    js_space(c) || matches!(c, '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>')
}

fn mention_at(chars: &[char], at: usize) -> Option<(usize, Result<String, String>)> {
    let text = |from: usize, to: usize| chars[from..to].iter().collect::<String>();
    let line_end = |from: usize, stop: &dyn Fn(char) -> bool| {
        chars[from..]
            .iter()
            .position(|c| stop(*c) || *c == '\n')
            .map(|n| from + n)
    };
    let c = chars[at];
    if c == '`'
        && let Some(close) = line_end(at + 1, &|c| c == '`')
            .filter(|close| chars.get(*close) == Some(&'`') && *close > at + 1)
    {
        return Some((close + 1, Ok(text(at + 1, close))));
    }
    for quote in ['"', '\''] {
        if c == quote && (at == 0 || !word_char(chars[at - 1])) {
            let close = line_end(at + 1, &|c| c == quote)
                .filter(|close| chars.get(*close) == Some(&quote) && *close > at + 1);
            if let Some(close) =
                close.filter(|close| chars.get(close + 1).is_none_or(|next| !word_char(*next)))
            {
                return Some((close + 1, Ok(text(at + 1, close))));
            }
        }
    }
    if c == '['
        && let Some(close) = line_end(at + 1, &|c| c == '[' || c == ']')
            .filter(|close| chars.get(*close) == Some(&']'))
        && chars.get(close + 1) == Some(&'(')
        && let Some((end, target, angle)) = link_target(chars, close + 2)
    {
        let target = if angle {
            target
        } else {
            strip_title(&target).to_owned()
        };
        return Some((end, Err(target)));
    }
    word_at(chars, at).map(|(end, word)| (end, Ok(word)))
}

fn link_target(chars: &[char], from: usize) -> Option<(usize, String, bool)> {
    if chars.get(from) == Some(&'<') {
        let close = chars[from + 1..]
            .iter()
            .position(|c| matches!(c, '<' | '>' | '\n'))
            .map(|n| from + 1 + n);
        if let Some(close) =
            close.filter(|close| chars.get(*close) == Some(&'>') && *close > from + 1)
            && chars.get(close + 1) == Some(&')')
        {
            return Some((close + 2, chars[from + 1..close].iter().collect(), true));
        }
    }
    let mut index = from;
    loop {
        match chars.get(index)? {
            ')' => return Some((index + 1, chars[from..index].iter().collect(), false)),
            '\n' => return None,
            '(' => {
                let close = chars[index + 1..]
                    .iter()
                    .position(|c| matches!(c, '(' | ')' | '\n'))
                    .map(|n| index + 1 + n)?;
                if chars[close] != ')' {
                    return None;
                }
                index = close + 1;
            }
            _ => index += 1,
        }
    }
}

fn word_at(chars: &[char], at: usize) -> Option<(usize, String)> {
    let body = |start: usize| -> Option<usize> {
        let mut index = start;
        loop {
            match chars.get(index) {
                Some(c) if !delimiter(*c) => index += 1,
                Some('(') => {
                    let close = chars[index + 1..]
                        .iter()
                        .position(|c| delimiter(*c))
                        .map(|n| index + 1 + n);
                    match close {
                        Some(close) if chars[close] == ')' => index = close + 1,
                        _ => break,
                    }
                }
                _ => break,
            }
        }
        (index > start).then_some(index)
    };
    let (start, end) = match (chars[at] == '(').then(|| body(at + 1)).flatten() {
        Some(end) => (at + 1, end),
        None => (at, body(at)?),
    };
    let word = chars[start..end].iter().collect();
    let end = if chars.get(end) == Some(&')') {
        end + 1
    } else {
        end
    };
    Some((end, word))
}

fn mentions(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut found = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let Some((end, mention)) = mention_at(&chars, at) else {
            at += 1;
            continue;
        };
        at = end.max(at + 1);
        match mention {
            Err(target) => {
                let target = target.trim_matches(js_space).to_owned();
                let file = target
                    .get(..5)
                    .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"));
                found.push(if file {
                    target
                } else {
                    percent_decode(&target).unwrap_or(target)
                });
            }
            Ok(span) => {
                let span = span.trim_matches(js_space).to_owned();
                if !span.chars().any(js_space) {
                    found.push(word(&span));
                    continue;
                }
                let words: Vec<char> = span.chars().collect();
                let mut parts = vec![span.clone()];
                let mut index = 0;
                while index < words.len() {
                    match word_at(&words, index) {
                        Some((end, part)) => {
                            parts.push(word(&part));
                            index = end.max(index + 1);
                        }
                        None => index += 1,
                    }
                }
                found.extend(parts);
            }
        }
    }
    found
}

fn strip_title(target: &str) -> &str {
    let Some(rest) = target.strip_suffix('"') else {
        return target;
    };
    let Some(open) = rest.rfind('"') else {
        return target;
    };
    let before = &rest[..open];
    match before.chars().last() {
        Some(c) if js_space(c) && !rest[open + 1..].contains('\n') => {
            &before[..before.len() - c.len_utf8()]
        }
        _ => target,
    }
}

fn word(text: &str) -> String {
    const PUNCTUATION: &[char] = &[
        '.', ',', ';', ':', '!', '?', '。', '、', '，', '．', '；', '：', '！', '？', '…',
    ];
    let bare = text.trim_end_matches(PUNCTUATION);
    let bare = bare.trim_end_matches('*');
    let stars = bare.len() - bare.trim_start_matches('*').len();
    let bare = match bare[stars..].chars().next() {
        Some(next) if stars > 0 && !matches!(next, '*' | '/' | '.' | '\\') => &bare[stars..],
        _ => bare,
    };
    let key = bare
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .count();
    if key > 0 && bare[key..].starts_with('=') {
        bare[key + 1..].to_owned()
    } else {
        bare.to_owned()
    }
}

pub(super) fn has_file_scheme(uri: &str) -> bool {
    uri.get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"))
}

pub(super) fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = text.get(index + 1..index + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// A local `file:` URL's path, without a fragment or another host (upstream `fileURLPath`).
pub(super) fn reply_file_url_path(mention: &str) -> Option<String> {
    if !has_file_scheme(mention) {
        return None;
    }
    let rest = &mention[5..];
    let (rest, fragment) = match rest.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (rest, None),
    };
    if fragment.is_some_and(|fragment| !fragment.is_empty()) {
        return None;
    }
    let path = if let Some(after_slashes) = rest.strip_prefix("//") {
        // `file://host/path`: only an empty host (file:///path) names a local file here.
        match after_slashes.find('/') {
            Some(0) => after_slashes,
            _ => return None,
        }
    } else {
        rest
    };
    // WHATWG URL parsing treats backslash as a path separator for special
    // schemes (`file:` included) before the pathname is percent-decoded.
    let path = percent_decode(&path.replace('\\', "/"))?;
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 4
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && bytes[3] == b'/';
    Some(if drive { path[1..].to_owned() } else { path })
}

fn mention_path(mention: &str, flavor: Flavor, home: Option<&str>) -> Option<String> {
    if mention.contains(['*', '?']) {
        return None;
    }
    let file = if has_file_scheme(mention) {
        reply_file_url_path(mention)?
    } else {
        mention.to_owned()
    };
    let bytes = file.as_bytes();
    if file.is_empty()
        || (bytes.len() >= 2
            && matches!(bytes[0], b'\\' | b'/')
            && matches!(bytes[1], b'\\' | b'/'))
    {
        return None;
    }
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
    {
        return (flavor == Flavor::Windows).then_some(file);
    }
    let scheme = bytes
        .iter()
        .position(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-')));
    if bytes[0].is_ascii_alphabetic() && scheme.is_some_and(|end| end > 0 && bytes[end] == b':') {
        return None;
    }
    if bytes.len() >= 2 && bytes[0] == b'~' && matches!(bytes[1], b'\\' | b'/') {
        return home.map(|home| flavor.join(&[home, &file[2..]]));
    }
    Some(file)
}

/// The playable videos `text` names, deduplicated with the first mention first, resolved
/// against `directory` (upstream `mentionedVideos`).
pub fn mentioned_videos(
    text: &str,
    directory: &str,
    home: Option<&str>,
) -> Vec<(String, &'static str)> {
    let flavor = Flavor::of(directory);
    let mut files: Vec<String> = Vec::new();
    for line in text.split('\n').filter(|line| names_video(line)) {
        for mention in mentions(line) {
            if let Some(file) = mention_path(&mention, flavor, home) {
                let file = flavor.resolve_from(directory, &file);
                if !files.contains(&file) {
                    files.push(file);
                }
            }
        }
    }
    files
        .into_iter()
        .filter_map(|file| {
            let mime =
                reply_media_mime(&file, flavor).filter(|mime| PLAYABLE_MIMES.contains(mime))?;
            (!file.starts_with("\\\\")).then_some((file, mime))
        })
        .collect()
}

/// The existing videos a finished reply's text parts name, each file once at its first
/// mention, with ids `<message>:text:<part>:<mention>` (upstream `replyMedia`).
/// `exists` answers for a resolved server path (the caller owns listing/check state).
pub fn reply_media(
    message: &Message,
    directory: &str,
    home: Option<&str>,
    exists: &dyn Fn(&str) -> bool,
) -> Vec<MediaItem> {
    if message.kind != "assistant" || message.time.completed.is_none() {
        return Vec::new();
    }
    let flavor = Flavor::of(directory);
    let mut named = std::collections::HashSet::new();
    let mut items = Vec::new();
    for (part, content) in message.content.iter().enumerate() {
        let Content::Text { text, .. } = content else {
            continue;
        };
        for (index, (file, mime)) in mentioned_videos(text, directory, home)
            .into_iter()
            .enumerate()
        {
            if !named.insert(file.clone()) || !exists(&file) {
                continue;
            }
            items.push(MediaItem {
                id: format!("{}:text:{part}:{index}", message.id),
                kind: MediaKind::Video,
                mime: mime.to_owned(),
                uri: crate::util::paths::path_to_file_url(&file),
                name: Some(flavor.basename(&file).to_owned()),
                path: None,
                source: None,
                directory: Some(directory.to_string()),
            });
        }
    }
    items
}
