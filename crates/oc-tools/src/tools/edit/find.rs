//! Exact-match finding for the edit tool (split from `edit` for size):
//! occurrence search (plain, unicode-normalized, line-based) and
//! line-ending alignment.

use crate::patch::normalize_unicode;
use crate::util::js;

use super::Match;

pub fn find_occurrences(content: &str, search: &str) -> Vec<Match> {
    let mut result = Vec::new();
    if search.is_empty() {
        return result;
    }
    let mut offset = 0;
    while let Some(found) = content[offset..].find(search) {
        let start = offset + found;
        result.push(Match {
            start,
            end: start + search.len(),
        });
        offset = start + search.len();
    }
    result
}

/// Unicode-normalized scan; offsets are mapped back to the original (the mapping is 1:1 per char).
pub fn find_unicode_occurrences(content: &str, search: &str) -> Vec<Match> {
    let normalized = normalize_unicode(content);
    let needle = normalize_unicode(search);
    // Map normalized byte offsets → original byte offsets at char boundaries.
    let mut map = vec![0usize; normalized.len() + 1];
    let mut n = 0;
    for (o, c) in content.char_indices() {
        let nc = normalize_unicode(&c.to_string());
        map[n] = o;
        n += nc.len();
    }
    map[n] = content.len();
    find_occurrences(&normalized, &needle)
        .into_iter()
        .map(|m| Match {
            start: map[m.start],
            end: map[m.end],
        })
        .collect()
}

struct Line {
    start: usize,
    end: usize,
    text: String,
    content_end: usize,
    newline: bool,
}

/// Line-based matching that ignores trailing whitespace and unicode punctuation variants.
pub fn find_line_occurrences(content: &str, search: &str) -> Vec<Match> {
    let trailing_newline = search.ends_with('\n');
    let mut expected: Vec<&str> = search.split('\n').collect();
    if trailing_newline {
        expected.pop();
    }
    let mut lines: Vec<Line> = Vec::new();
    let mut start = 0;
    while start < content.len() {
        let (end, newline) = match content[start..].find('\n') {
            Some(i) => (start + i + 1, true),
            None => (content.len(), false),
        };
        let text = if newline {
            &content[start..end - 1]
        } else {
            &content[start..end]
        };
        lines.push(Line {
            start,
            end,
            text: text.to_string(),
            content_end: start + text.len() - usize::from(text.ends_with('\r')),
            newline,
        });
        start = end;
    }
    let mut candidates: Vec<Match> = Vec::new();
    for index in 0..lines.len() {
        if index + expected.len() > lines.len() {
            break;
        }
        let actual = &lines[index..index + expected.len()];
        if !actual.iter().zip(&expected).all(|(item, exp)| {
            normalize_unicode(js::trim_end(&item.text)) == normalize_unicode(js::trim_end(exp))
        }) {
            continue;
        }
        let Some(last) = actual.last() else { continue };
        if trailing_newline && !last.newline {
            continue;
        }
        candidates.push(Match {
            start: lines[index].start,
            end: if trailing_newline {
                last.end
            } else {
                last.content_end
            },
        });
    }
    let mut result: Vec<Match> = Vec::new();
    for candidate in candidates {
        if result
            .iter()
            .any(|m| m.end > candidate.start && m.start < candidate.end)
        {
            continue;
        }
        result.push(candidate);
    }
    result
}

/// Matcher cascade: exact, unicode-normalized, line/trailing-whitespace.
pub fn find_matches(source: &str, old: &str) -> Vec<Match> {
    let exact = find_occurrences(source, old);
    if !exact.is_empty() {
        return exact;
    }
    let unicode = find_unicode_occurrences(source, old);
    if !unicode.is_empty() {
        return unicode;
    }
    find_line_occurrences(source, old)
}

/// Apply the first match (or all) right-to-left.
pub fn apply(source: &str, matches: &[Match], replacement: &str, all: bool) -> String {
    let selected = if all {
        matches
    } else {
        &matches[..matches.len().min(1)]
    };
    let mut content = source.to_string();
    for m in selected.iter().rev() {
        content = format!(
            "{}{}{}",
            &content[..m.start],
            replacement,
            &content[m.end..]
        );
    }
    content
}

/// `lineEnding`: the dominant line ending in `text`, or `fallback` when there is none (or a tie).
pub fn line_ending<'a>(text: &str, fallback: &'a str) -> &'a str {
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count() - crlf;
    if crlf == lf {
        fallback
    } else if crlf > lf {
        "\r\n"
    } else {
        "\n"
    }
}

/// `alignLines`: for each line of `after`, the index of the `before` line it keeps (longest common
/// subsequence) or, between kept lines, the line it takes the place of; `None` for lines with no counterpart.
pub fn align_lines(before: &[String], after: &[String]) -> Vec<Option<usize>> {
    let width = after.len() + 1;
    let mut table = vec![0u32; (before.len() + 1) * width];
    for i in (0..before.len()).rev() {
        for j in (0..after.len()).rev() {
            table[i * width + j] = if before[i] == after[j] {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    let mut result: Vec<Option<usize>> = vec![None; after.len()];
    let mut gap_before: Vec<usize> = Vec::new();
    let mut gap_after: Vec<usize> = Vec::new();
    let flush = |result: &mut Vec<Option<usize>>,
                 gap_before: &mut Vec<usize>,
                 gap_after: &mut Vec<usize>| {
        for (k, j) in gap_after.iter().enumerate() {
            result[*j] = gap_before.get(k).copied();
        }
        gap_before.clear();
        gap_after.clear();
    };
    let (mut i, mut j) = (0, 0);
    while i < before.len() && j < after.len() {
        if before[i] == after[j] {
            flush(&mut result, &mut gap_before, &mut gap_after);
            result[j] = Some(i);
            i += 1;
            j += 1;
            continue;
        }
        if table[(i + 1) * width + j] >= table[i * width + j + 1] {
            gap_before.push(i);
            i += 1;
        } else {
            gap_after.push(j);
            j += 1;
        }
    }
    gap_before.extend(i..before.len());
    gap_after.extend(j..after.len());
    flush(&mut result, &mut gap_before, &mut gap_after);
    result
}

/// `withRegionEndings`: joins the replacement's lines with line endings taken from the matched source region.
/// A replacement line that keeps a region line (compared like the trailing-whitespace tier) reuses that line's
/// ending; a line that changes in place reuses the ending of the line it replaces; only lines beyond those take
/// `fallback`. Unchanged context inside a match therefore keeps its bytes even in a mixed-ending file.
pub fn with_region_endings(region: &str, replacement: &str, fallback: &str) -> String {
    let mut before: Vec<&str> = Vec::new();
    let mut endings: Vec<&str> = Vec::new();
    let mut start = 0;
    while let Some(i) = region[start..].find('\n') {
        let nl = start + i;
        let crlf = nl > start && region.as_bytes()[nl - 1] == b'\r';
        before.push(&region[start..if crlf { nl - 1 } else { nl }]);
        endings.push(if crlf { "\r\n" } else { "\n" });
        start = nl + 1;
    }
    before.push(&region[start..]);
    let after: Vec<&str> = replacement.split('\n').collect();
    let key = |line: &str| normalize_unicode(js::trim_end(line));
    let source = align_lines(
        &before.iter().map(|l| key(l)).collect::<Vec<_>>(),
        &after.iter().map(|l| key(l)).collect::<Vec<_>>(),
    );
    let mut out = String::with_capacity(replacement.len());
    for (index, line) in after.iter().enumerate() {
        out.push_str(line);
        if index + 1 < after.len() {
            out.push_str(
                source[index]
                    .and_then(|s| endings.get(s).copied())
                    .unwrap_or(fallback),
            );
        }
    }
    out
}

/// `countBefore`: number of sorted positions strictly before `offset`.
pub(super) fn count_before(positions: &[usize], offset: usize) -> usize {
    positions.partition_point(|p| *p < offset)
}
