//! Byte-exact port of the parts of jsdiff 8.0.4 used by upstream `file-diff.ts` and `acp/permission.ts`:
//! `createTwoFilesPatch` (default headers, context 4) and `diffLines` change counts.
//!
//! Ported from `diff/libesm/diff/base.js` (Myers diff with jsdiff's diagonal pruning and
//! tie-breaking), `diff/libesm/diff/line.js` (tokenizer, default options) and
//! `diff/libesm/patch/create.js` (`structuredPatch` + `formatPatch`). The ACP agent's file diffs
//! also use `parsePatch`, `reversePatch` and `applyPatch` (`patch/parse.js`, `patch/reverse.js`,
//! `patch/apply.js` with the default options: no fuzz, line endings converted automatically).

/// One change object as produced by `Diff.buildValues` (values are kept as token slices).
#[derive(Debug, Clone)]
struct Change<'a> {
    added: bool,
    removed: bool,
    lines: Vec<&'a str>,
}

/// Linked-list component stored in an arena (`previousComponent` = `prev`).
#[derive(Clone, Copy)]
struct Component {
    count: usize,
    added: bool,
    removed: bool,
    prev: Option<usize>,
}

#[derive(Clone, Copy)]
struct Path {
    old_pos: i64,
    last: Option<usize>,
}

/// `tokenize` from line.js with default options: split on `\n` / `\r\n`, keeping the
/// separator attached to the preceding line; a trailing empty piece is dropped.
fn tokenize(value: &str) -> Vec<&str> {
    // Equivalent of `value.split(/(\n|\r\n)/)` followed by the merge loop.
    let bytes = value.as_bytes();
    let mut tokens: Vec<&str> = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            tokens.push(&value[start..i + 1]);
            start = i + 1;
            i += 1;
        } else if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            tokens.push(&value[start..i + 2]);
            start = i + 2;
            i += 2;
        } else {
            i += 1;
        }
    }
    if start < value.len() {
        tokens.push(&value[start..]);
    }
    // `removeEmpty`: no empty tokens can be produced by the merge above.
    tokens
}

/// `Diff.diff` for LineDiff with default options (no maxEditLength, no timeout).
fn diff_tokens<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<Change<'a>> {
    let new_len = new.len() as i64;
    let old_len = old.len() as i64;
    let mut arena: Vec<Component> = Vec::new();
    let max_edit_length = new_len + old_len;

    let extract_common = |arena: &mut Vec<Component>, base: &mut Path, diagonal: i64| -> i64 {
        let mut old_pos = base.old_pos;
        let mut new_pos = old_pos - diagonal;
        let mut common = 0usize;
        while new_pos + 1 < new_len
            && old_pos + 1 < old_len
            && old[(old_pos + 1) as usize] == new[(new_pos + 1) as usize]
        {
            new_pos += 1;
            old_pos += 1;
            common += 1;
        }
        if common > 0 {
            arena.push(Component {
                count: common,
                added: false,
                removed: false,
                prev: base.last,
            });
            base.last = Some(arena.len() - 1);
        }
        base.old_pos = old_pos;
        new_pos
    };

    let add_to_path =
        |arena: &mut Vec<Component>, path: &Path, added: bool, removed: bool, inc: i64| -> Path {
            if let Some(last) = path.last {
                let l = arena[last];
                if l.added == added && l.removed == removed {
                    arena.push(Component {
                        count: l.count + 1,
                        added,
                        removed,
                        prev: l.prev,
                    });
                    return Path {
                        old_pos: path.old_pos + inc,
                        last: Some(arena.len() - 1),
                    };
                }
            }
            arena.push(Component {
                count: 1,
                added,
                removed,
                prev: path.last,
            });
            Path {
                old_pos: path.old_pos + inc,
                last: Some(arena.len() - 1),
            }
        };

    // bestPath indexed by diagonal in [-(max+1), max+1].
    let offset = max_edit_length + 1;
    let mut best: Vec<Option<Path>> = vec![None; (2 * offset + 1) as usize];
    let idx = |d: i64| (d + offset) as usize;

    let mut seed = Path {
        old_pos: -1,
        last: None,
    };
    let new_pos = extract_common(&mut arena, &mut seed, 0);
    if seed.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
        return build_values(&arena, seed.last, old, new);
    }
    best[idx(0)] = Some(seed);

    let mut min_diag = i64::MIN;
    let mut max_diag = i64::MAX;
    let mut edit_length: i64 = 1;
    while edit_length <= max_edit_length {
        let mut diagonal = min_diag.max(-edit_length);
        let upper = max_diag.min(edit_length);
        while diagonal <= upper {
            let remove_path = best[idx(diagonal - 1)];
            let add_path = best[idx(diagonal + 1)];
            if remove_path.is_some() {
                best[idx(diagonal - 1)] = None;
            }
            let mut can_add = false;
            if let Some(add) = add_path {
                let add_new_pos = add.old_pos - diagonal;
                can_add = 0 <= add_new_pos && add_new_pos < new_len;
            }
            let can_remove = remove_path.is_some_and(|r| r.old_pos + 1 < old_len);
            if !can_add && !can_remove {
                best[idx(diagonal)] = None;
                diagonal += 2;
                continue;
            }
            let mut base = if !can_remove
                || (can_add
                    && remove_path
                        .expect("can_remove implies a remove path")
                        .old_pos
                        < add_path.expect("can_add implies an add path").old_pos)
            {
                add_to_path(
                    &mut arena,
                    &add_path.expect("can_add implies an add path"),
                    true,
                    false,
                    0,
                )
            } else {
                add_to_path(
                    &mut arena,
                    &remove_path.expect("can_remove implies a remove path"),
                    false,
                    true,
                    1,
                )
            };
            let new_pos = extract_common(&mut arena, &mut base, diagonal);
            if base.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
                return build_values(&arena, base.last, old, new);
            }
            best[idx(diagonal)] = Some(base);
            if base.old_pos + 1 >= old_len {
                max_diag = max_diag.min(diagonal - 1);
            }
            if new_pos + 1 >= new_len {
                min_diag = min_diag.max(diagonal + 1);
            }
            diagonal += 2;
        }
        edit_length += 1;
    }
    // Unreachable without maxEditLength/timeout: the loop always reaches the end.
    unreachable!("jsdiff: edit graph not exhausted")
}

fn build_values<'a>(
    arena: &[Component],
    last: Option<usize>,
    old: &[&'a str],
    new: &[&'a str],
) -> Vec<Change<'a>> {
    let mut components = Vec::new();
    let mut cursor = last;
    while let Some(i) = cursor {
        components.push(arena[i]);
        cursor = arena[i].prev;
    }
    components.reverse();
    let mut new_pos = 0usize;
    let mut old_pos = 0usize;
    let mut out = Vec::with_capacity(components.len());
    for c in components {
        if !c.removed {
            let lines = new[new_pos..new_pos + c.count].to_vec();
            new_pos += c.count;
            if !c.added {
                old_pos += c.count;
            }
            out.push(Change {
                added: c.added,
                removed: false,
                lines,
            });
        } else {
            let lines = old[old_pos..old_pos + c.count].to_vec();
            old_pos += c.count;
            out.push(Change {
                added: false,
                removed: true,
                lines,
            });
        }
    }
    out
}

fn diff_lines<'a>(old: &'a str, new: &'a str) -> Vec<Change<'a>> {
    let old_tokens = tokenize(old);
    let new_tokens = tokenize(new);
    diff_tokens(&old_tokens, &new_tokens)
}

struct Hunk {
    old_start: i64,
    old_lines: i64,
    new_start: i64,
    new_lines: i64,
    lines: Vec<String>,
}

/// `structuredPatch` (context 4) hunks.
fn structured_hunks(old: &str, new: &str) -> Vec<Hunk> {
    const CONTEXT: usize = 4;
    let mut diff = diff_lines(old, new);
    // Sentinel to simplify cleanup (`{ value: '', lines: [] }`).
    diff.push(Change {
        added: false,
        removed: false,
        lines: Vec::new(),
    });
    let context_lines = |lines: &[&str]| lines.iter().map(|l| format!(" {l}")).collect::<Vec<_>>();

    let mut hunks = Vec::new();
    let mut old_range_start: i64 = 0;
    let mut new_range_start: i64 = 0;
    let mut cur_range: Vec<String> = Vec::new();
    let mut old_line: i64 = 1;
    let mut new_line: i64 = 1;
    let len = diff.len();
    for i in 0..len {
        let current = &diff[i];
        let lines = &current.lines;
        if current.added || current.removed {
            if old_range_start == 0 {
                old_range_start = old_line;
                new_range_start = new_line;
                if i > 0 {
                    let prev = &diff[i - 1].lines;
                    let from = prev.len().saturating_sub(CONTEXT);
                    cur_range = context_lines(&prev[from..]);
                    old_range_start -= cur_range.len() as i64;
                    new_range_start -= cur_range.len() as i64;
                }
            }
            let sign = if current.added { '+' } else { '-' };
            for line in lines {
                cur_range.push(format!("{sign}{line}"));
            }
            if current.added {
                new_line += lines.len() as i64;
            } else {
                old_line += lines.len() as i64;
            }
        } else {
            if old_range_start != 0 {
                if lines.len() <= CONTEXT * 2 && (i as i64) < len as i64 - 2 {
                    cur_range.extend(context_lines(lines));
                } else {
                    let context_size = lines.len().min(CONTEXT);
                    cur_range.extend(context_lines(&lines[..context_size]));
                    hunks.push(Hunk {
                        old_start: old_range_start,
                        old_lines: old_line - old_range_start + context_size as i64,
                        new_start: new_range_start,
                        new_lines: new_line - new_range_start + context_size as i64,
                        lines: std::mem::take(&mut cur_range),
                    });
                    old_range_start = 0;
                    new_range_start = 0;
                }
            }
            old_line += lines.len() as i64;
            new_line += lines.len() as i64;
        }
    }
    for hunk in &mut hunks {
        let mut out = Vec::with_capacity(hunk.lines.len());
        for line in hunk.lines.drain(..) {
            if let Some(stripped) = line.strip_suffix('\n') {
                out.push(stripped.to_string());
            } else {
                out.push(line);
                out.push("\\ No newline at end of file".to_string());
            }
        }
        hunk.lines = out;
    }
    hunks
}

/// `createTwoFilesPatch(oldFile, newFile, old, new)` with no headers and default options.
pub fn create_two_files_patch(old_file: &str, new_file: &str, old: &str, new: &str) -> String {
    let hunks = structured_hunks(old, new);
    let mut ret: Vec<String> = Vec::new();
    if old_file == new_file {
        ret.push(format!("Index: {old_file}"));
    }
    ret.push("===================================================================".to_string());
    ret.push(format!("--- {old_file}"));
    ret.push(format!("+++ {new_file}"));
    for mut hunk in hunks {
        if hunk.old_lines == 0 {
            hunk.old_start -= 1;
        }
        if hunk.new_lines == 0 {
            hunk.new_start -= 1;
        }
        ret.push(format!(
            "@@ -{},{} +{},{} @@",
            hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
        ));
        ret.extend(hunk.lines);
    }
    let mut out = ret.join("\n");
    out.push('\n');
    out
}

/// `(additions, deletions)` summed over `diffLines(old, new)` change counts.
pub fn diff_lines_counts(old: &str, new: &str) -> (u64, u64) {
    diff_lines(old, new).iter().fold((0, 0), |(a, d), c| {
        if c.added {
            (a + c.lines.len() as u64, d)
        } else if c.removed {
            (a, d + c.lines.len() as u64)
        } else {
            (a, d)
        }
    })
}

/// One hunk of a structured patch (`StructuredPatchHunk`), as `structuredPatch` builds it and
/// `parsePatch` reads it back (zero-line ranges keep the one-based start).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchHunk {
    pub old_start: i64,
    pub old_lines: i64,
    pub new_start: i64,
    pub new_lines: i64,
    pub lines: Vec<String>,
}

/// `structuredPatch(_, _, old, new).hunks` with the default context of 4.
pub fn structured_patch(old: &str, new: &str) -> Vec<PatchHunk> {
    structured_hunks(old, new)
        .into_iter()
        .map(|h| PatchHunk {
            old_start: h.old_start,
            old_lines: h.old_lines,
            new_start: h.new_start,
            new_lines: h.new_lines,
            lines: h.lines,
        })
        .collect()
}

// Parsing/applying unified diffs lives in `parse` (split for size); the
// public entry points are re-exported here so their paths are unchanged.
mod parse;

pub use parse::{apply_patch, apply_patch_str, parse_patch, reverse_patch};

#[cfg(test)]
mod tests;
