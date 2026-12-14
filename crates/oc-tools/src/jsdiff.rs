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

static HEADER_START: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"^(---|\+\+\+|@@)\s").expect("constant regex"));
static FILE_HEADER: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"^(---|\+\+\+)\s+").expect("constant regex"));
static INDEX_END: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"^(Index:\s|diff\s|---\s|\+\+\+\s|===================================================================)").expect("constant regex")
});
static HUNK_HEADER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@").expect("constant regex")
});

/// `parsePatch(uniDiff)` (`diff/libesm/patch/parse.js`): the hunks of every file index in the
/// patch. File names and headers are not kept. `Err` carries the message jsdiff throws.
pub fn parse_patch(uni_diff: &str) -> Result<Vec<Vec<PatchHunk>>, String> {
    let lines: Vec<&str> = uni_diff.split('\n').collect();
    let mut list = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        while i < lines.len() && !HEADER_START.is_match(lines[i]) {
            i += 1;
        }
        for _ in 0..2 {
            if i < lines.len() && FILE_HEADER.is_match(lines[i]) {
                i += 1;
            }
        }
        let mut hunks = Vec::new();
        while i < lines.len() {
            let line = lines[i];
            if INDEX_END.is_match(line) {
                break;
            } else if line.starts_with("@@") {
                hunks.push(parse_hunk(&lines, &mut i)?);
            } else if !line.is_empty() {
                return Err(format!(
                    "Unknown line {} {}",
                    i + 1,
                    serde_json::to_string(line).unwrap_or_default()
                ));
            } else {
                i += 1;
            }
        }
        list.push(hunks);
    }
    Ok(list)
}

fn parse_hunk(lines: &[&str], i: &mut usize) -> Result<PatchHunk, String> {
    let header_index = *i;
    let header = lines[*i];
    *i += 1;
    let caps = HUNK_HEADER.captures(header).ok_or_else(|| {
        format!(
            "Unknown line {} {}",
            header_index + 1,
            serde_json::to_string(header).unwrap_or_default()
        )
    })?;
    let num = |n: usize| caps.get(n).map(|m| m.as_str().parse::<i64>().unwrap_or(0));
    let mut hunk = PatchHunk {
        old_start: num(1).unwrap_or(0),
        old_lines: num(2).unwrap_or(1),
        new_start: num(3).unwrap_or(0),
        new_lines: num(4).unwrap_or(1),
        lines: Vec::new(),
    };
    if hunk.old_lines == 0 {
        hunk.old_start += 1;
    }
    if hunk.new_lines == 0 {
        hunk.new_start += 1;
    }
    let (mut add, mut remove) = (0i64, 0i64);
    while *i < lines.len()
        && (remove < hunk.old_lines || add < hunk.new_lines || lines[*i].starts_with('\\'))
    {
        let line = lines[*i];
        let op = if line.is_empty() && *i != lines.len() - 1 {
            Some(' ')
        } else {
            line.chars().next()
        };
        match op {
            Some('+') => add += 1,
            Some('-') => remove += 1,
            Some(' ') => {
                add += 1;
                remove += 1;
            }
            Some('\\') => {}
            _ => {
                return Err(format!(
                    "Hunk at line {} contained invalid line {line}",
                    header_index + 1
                ));
            }
        }
        hunk.lines.push(line.to_string());
        *i += 1;
    }
    if add == 0 && hunk.new_lines == 1 {
        hunk.new_lines = 0;
    }
    if remove == 0 && hunk.old_lines == 1 {
        hunk.old_lines = 0;
    }
    if add != hunk.new_lines {
        return Err(format!(
            "Added line count did not match for hunk at line {}",
            header_index + 1
        ));
    }
    if remove != hunk.old_lines {
        return Err(format!(
            "Removed line count did not match for hunk at line {}",
            header_index + 1
        ));
    }
    Ok(hunk)
}

/// `reversePatch(patch)` for one file index.
pub fn reverse_patch(hunks: &[PatchHunk]) -> Vec<PatchHunk> {
    hunks
        .iter()
        .map(|h| PatchHunk {
            old_start: h.new_start,
            old_lines: h.new_lines,
            new_start: h.old_start,
            new_lines: h.old_lines,
            lines: h
                .lines
                .iter()
                .map(|l| {
                    if let Some(rest) = l.strip_prefix('-') {
                        format!("+{rest}")
                    } else if let Some(rest) = l.strip_prefix('+') {
                        format!("-{rest}")
                    } else {
                        l.clone()
                    }
                })
                .collect(),
        })
        .collect()
}

/// `applyPatch(source, uniDiff)` with a patch string: `Err` when jsdiff throws (unparseable or
/// more than one file), `Ok(None)` when it returns `false`.
pub fn apply_patch_str(source: &str, uni_diff: &str) -> Result<Option<String>, String> {
    let patches = parse_patch(uni_diff)?;
    if patches.len() > 1 {
        return Err("applyPatch only works with a single input.".into());
    }
    Ok(apply_patch(
        source,
        patches.first().map(Vec::as_slice).unwrap_or(&[]),
    ))
}

fn has_only_win_line_endings(s: &str) -> bool {
    let b = s.as_bytes();
    s.contains("\r\n")
        && !s.starts_with('\n')
        && !(1..b.len()).any(|i| b[i] == b'\n' && b[i - 1] != b'\r')
}

fn has_only_unix_line_endings(s: &str) -> bool {
    !s.contains("\r\n") && s.contains('\n')
}

fn is_unix(hunks: &[PatchHunk]) -> bool {
    !hunks.iter().any(|h| {
        h.lines
            .iter()
            .any(|l| !l.starts_with('\\') && l.ends_with('\r'))
    })
}

fn keeps_ending(h: &PatchHunk, i: usize) -> bool {
    let l = &h.lines[i];
    l.starts_with('\\')
        || l.ends_with('\r')
        || h.lines.get(i + 1).is_some_and(|n| n.starts_with('\\'))
}

fn is_win(hunks: &[PatchHunk]) -> bool {
    hunks
        .iter()
        .any(|h| h.lines.iter().any(|l| l.ends_with('\r')))
        && hunks
            .iter()
            .all(|h| (0..h.lines.len()).all(|i| keeps_ending(h, i)))
}

fn unix_to_win(hunks: &[PatchHunk]) -> Vec<PatchHunk> {
    hunks
        .iter()
        .map(|h| PatchHunk {
            lines: (0..h.lines.len())
                .map(|i| {
                    if keeps_ending(h, i) {
                        h.lines[i].clone()
                    } else {
                        format!("{}\r", h.lines[i])
                    }
                })
                .collect(),
            ..h.clone()
        })
        .collect()
}

fn win_to_unix(hunks: &[PatchHunk]) -> Vec<PatchHunk> {
    hunks
        .iter()
        .map(|h| PatchHunk {
            lines: h
                .lines
                .iter()
                .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
                .collect(),
            ..h.clone()
        })
        .collect()
}

/// `distance-iterator.js`: positions in `[min, max]` by growing distance from `start`.
struct Distance {
    start: i64,
    min: i64,
    max: i64,
    want_forward: bool,
    backward_exhausted: bool,
    forward_exhausted: bool,
    offset: i64,
}

impl Distance {
    fn new(start: i64, min: i64, max: i64) -> Self {
        Distance {
            start,
            min,
            max,
            want_forward: true,
            backward_exhausted: false,
            forward_exhausted: false,
            offset: 1,
        }
    }

    fn next(&mut self) -> Option<i64> {
        loop {
            if self.want_forward && !self.forward_exhausted {
                if self.backward_exhausted {
                    self.offset += 1;
                } else {
                    self.want_forward = false;
                }
                if self.start + self.offset <= self.max {
                    return Some(self.start + self.offset);
                }
                self.forward_exhausted = true;
            }
            if !self.backward_exhausted {
                if !self.forward_exhausted {
                    self.want_forward = true;
                }
                if self.min <= self.start - self.offset {
                    let at = self.start - self.offset;
                    self.offset += 1;
                    return Some(at);
                }
                self.backward_exhausted = true;
                continue;
            }
            return None;
        }
    }
}

fn line_at<'a>(lines: &[&'a str], at: i64) -> Option<&'a str> {
    usize::try_from(at).ok().and_then(|i| lines.get(i).copied())
}

/// `applyHunk` with `maxErrors` 0: the patched lines and the last old line consumed.
fn apply_hunk(
    lines: &[&str],
    hunk_lines: &[String],
    mut to_pos: i64,
) -> Option<(Vec<String>, i64)> {
    let mut patched: Vec<String> = Vec::new();
    let mut trailing_context = 0usize;
    for hunk_line in hunk_lines {
        let (op, content) = match hunk_line.chars().next() {
            None => (' ', ""),
            Some(c) => (c, &hunk_line[c.len_utf8()..]),
        };
        match op {
            '-' => {
                if line_at(lines, to_pos) != Some(content) {
                    return None;
                }
                to_pos += 1;
                trailing_context = 0;
            }
            '+' => {
                patched.push(content.to_string());
                trailing_context = 0;
            }
            ' ' => {
                trailing_context += 1;
                if line_at(lines, to_pos) != Some(content) {
                    return None;
                }
                patched.push(content.to_string());
                to_pos += 1;
            }
            _ => {}
        }
    }
    patched.truncate(patched.len() - trailing_context);
    Some((patched, to_pos - trailing_context as i64 - 1))
}

/// `applyPatch(source, structuredPatch)` with the default options (no fuzz, line endings
/// converted automatically). `None` is jsdiff's `false`.
pub fn apply_patch(source: &str, hunks: &[PatchHunk]) -> Option<String> {
    let converted;
    let hunks = if has_only_win_line_endings(source) && is_unix(hunks) {
        converted = unix_to_win(hunks);
        &converted[..]
    } else if has_only_unix_line_endings(source) && is_win(hunks) {
        converted = win_to_unix(hunks);
        &converted[..]
    } else {
        hunks
    };
    let mut lines: Vec<&str> = source.split('\n').collect();
    let Some(last_hunk) = hunks.last() else {
        return Some(source.to_string());
    };
    let (mut remove_eofnl, mut add_eofnl) = (false, false);
    let mut prev = "";
    for line in &last_hunk.lines {
        if line.starts_with('\\') {
            if prev.starts_with('+') {
                remove_eofnl = true;
            } else if prev.starts_with('-') {
                add_eofnl = true;
            }
        }
        prev = line;
    }
    let ends_empty = lines.last() == Some(&"");
    if remove_eofnl {
        if add_eofnl {
            if ends_empty {
                return None;
            }
        } else if ends_empty {
            lines.pop();
        } else {
            return None;
        }
    } else if add_eofnl {
        if ends_empty {
            return None;
        }
        lines.push("");
    }
    let mut result: Vec<String> = Vec::new();
    let mut min_line: i64 = 0;
    let mut prev_offset: i64 = 0;
    for hunk in hunks {
        let max_line = lines.len() as i64 - hunk.old_lines;
        let mut to_pos = hunk.old_start + prev_offset - 1;
        let mut positions = Distance::new(to_pos, min_line, max_line);
        let (patched, last) = loop {
            if let Some(found) = apply_hunk(&lines, &hunk.lines, to_pos) {
                break found;
            }
            to_pos = positions.next()?;
        };
        for i in min_line..to_pos {
            result.push(line_at(&lines, i).unwrap_or("").to_string());
        }
        result.extend(patched);
        min_line = last + 1;
        prev_offset = to_pos + 1 - hunk.old_start;
    }
    for i in min_line..lines.len() as i64 {
        result.push(line_at(&lines, i).unwrap_or("").to_string());
    }
    Some(result.join("\n"))
}

#[cfg(test)]
mod tests;
