//! Node's POSIX path algorithms, plus `normalizeString`, `basename`, and `extname`, which both flavours share.

use super::{COLON, DOT, SLASH, Units, is_device_root, is_posix_sep, is_sep, last_index_of, units};

// `normalizeString`: resolves `.` and `..` segments.
pub(super) fn normalize_string(
    path: &[u16],
    allow_above_root: bool,
    separator: u16,
    is_separator: fn(u16) -> bool,
) -> Units {
    let mut res: Units = Vec::new();
    let mut last_segment_length: isize = 0;
    let mut last_slash: isize = -1;
    let mut dots: i32 = 0;
    let mut code: u16 = 0;
    let mut i: isize = 0;
    while i <= path.len() as isize {
        if (i as usize) < path.len() {
            code = path[i as usize];
        } else if is_separator(code) {
            break;
        } else {
            code = SLASH;
        }
        if is_separator(code) {
            if last_slash == i - 1 || dots == 1 {
                // A repeated separator or a `.` segment.
            } else if dots == 2 {
                let n = res.len();
                if n < 2 || last_segment_length != 2 || res[n - 1] != DOT || res[n - 2] != DOT {
                    if n > 2 {
                        let last_slash_index = last_index_of(&res, separator);
                        if last_slash_index == -1 {
                            res.clear();
                            last_segment_length = 0;
                        } else {
                            res.truncate(last_slash_index as usize);
                            last_segment_length =
                                res.len() as isize - 1 - last_index_of(&res, separator);
                        }
                        last_slash = i;
                        dots = 0;
                        i += 1;
                        continue;
                    } else if n != 0 {
                        res.clear();
                        last_segment_length = 0;
                        last_slash = i;
                        dots = 0;
                        i += 1;
                        continue;
                    }
                }
                if allow_above_root {
                    if !res.is_empty() {
                        res.push(separator);
                    }
                    res.extend_from_slice(&[DOT, DOT]);
                    last_segment_length = 2;
                }
            } else {
                if !res.is_empty() {
                    res.push(separator);
                }
                res.extend_from_slice(&path[(last_slash + 1) as usize..i as usize]);
                last_segment_length = i - last_slash - 1;
            }
            last_slash = i;
            dots = 0;
        } else if code == DOT && dots != -1 {
            dots += 1;
        } else {
            dots = -1;
        }
        i += 1;
    }
    res
}

pub(super) fn posix_resolve(args: &[Units], cwd: &str) -> Units {
    let mut resolved: Units = Vec::new();
    let mut absolute = false;
    let cwd = units(cwd);
    let mut i = args.len() as isize - 1;
    while i >= -1 && !absolute {
        let path: &[u16] = if i >= 0 { &args[i as usize] } else { &cwd };
        i -= 1;
        if path.is_empty() {
            continue;
        }
        let mut next = path.to_vec();
        next.push(SLASH);
        next.extend_from_slice(&resolved);
        resolved = next;
        absolute = path[0] == SLASH;
    }
    let normalized = normalize_string(&resolved, !absolute, SLASH, is_posix_sep);
    if absolute {
        let mut out = vec![SLASH];
        out.extend(normalized);
        out
    } else if normalized.is_empty() {
        vec![DOT]
    } else {
        normalized
    }
}

pub(super) fn posix_normalize(path: &[u16]) -> Units {
    if path.is_empty() {
        return vec![DOT];
    }
    let absolute = path[0] == SLASH;
    let trailing = path[path.len() - 1] == SLASH;
    let mut out = normalize_string(path, !absolute, SLASH, is_posix_sep);
    if out.is_empty() {
        if absolute {
            return vec![SLASH];
        }
        return if trailing { units("./") } else { vec![DOT] };
    }
    if trailing {
        out.push(SLASH);
    }
    if absolute {
        out.insert(0, SLASH);
    }
    out
}

pub(super) fn posix_join(paths: &[Units]) -> Units {
    let parts: Vec<&Units> = paths.iter().filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return vec![DOT];
    }
    let joined = parts
        .iter()
        .enumerate()
        .fold(Vec::new(), |mut out, (i, p)| {
            if i > 0 {
                out.push(SLASH);
            }
            out.extend_from_slice(p);
            out
        });
    posix_normalize(&joined)
}

pub(super) fn posix_relative(from: &[u16], to: &[u16], cwd: &str) -> Units {
    if from == to {
        return Vec::new();
    }
    let from = posix_resolve(&[from.to_vec()], cwd);
    let to = posix_resolve(&[to.to_vec()], cwd);
    if from == to {
        return Vec::new();
    }
    let from_start = 1;
    let from_end = from.len();
    let from_len = from_end - from_start;
    let to_start = 1;
    let to_len = to.len() - to_start;
    let length = from_len.min(to_len);
    let mut last_common_sep: isize = -1;
    let mut i = 0;
    while i < length {
        let code = from[from_start + i];
        if code != to[to_start + i] {
            break;
        } else if code == SLASH {
            last_common_sep = i as isize;
        }
        i += 1;
    }
    if i == length {
        if to_len > length {
            if to[to_start + i] == SLASH {
                return to[to_start + i + 1..].to_vec();
            }
            if i == 0 {
                return to[to_start + i..].to_vec();
            }
        } else if from_len > length {
            if from[from_start + i] == SLASH {
                last_common_sep = i as isize;
            } else if i == 0 {
                last_common_sep = 0;
            }
        }
    }
    let mut out: Units = Vec::new();
    let mut j = (from_start as isize + last_common_sep + 1) as usize;
    while j <= from_end {
        if j == from_end || from[j] == SLASH {
            if out.is_empty() {
                out.extend_from_slice(&[DOT, DOT]);
            } else {
                out.extend_from_slice(&[SLASH, DOT, DOT]);
            }
        }
        j += 1;
    }
    out.extend_from_slice(&to[(to_start as isize + last_common_sep) as usize..]);
    out
}

pub(super) fn posix_dirname(path: &[u16]) -> Units {
    if path.is_empty() {
        return vec![DOT];
    }
    let has_root = path[0] == SLASH;
    let mut end: isize = -1;
    let mut matched_slash = true;
    let mut i = path.len() - 1;
    while i >= 1 {
        if path[i] == SLASH {
            if !matched_slash {
                end = i as isize;
                break;
            }
        } else {
            matched_slash = false;
        }
        i -= 1;
    }
    if end == -1 {
        return if has_root { vec![SLASH] } else { vec![DOT] };
    }
    if has_root && end == 1 {
        return vec![SLASH, SLASH];
    }
    path[..end as usize].to_vec()
}

pub(super) fn basename(path: &[u16], suffix: Option<&[u16]>, win32: bool) -> Units {
    let sep: fn(u16) -> bool = if win32 { is_sep } else { is_posix_sep };
    let mut start: usize = 0;
    let mut end: isize = -1;
    let mut matched_slash = true;
    if win32 && path.len() >= 2 && is_device_root(path[0]) && path[1] == COLON {
        start = 2;
    }
    if let Some(suffix) = suffix
        && !suffix.is_empty()
        && suffix.len() <= path.len()
    {
        if suffix == path {
            return Vec::new();
        }
        let mut ext_idx = suffix.len() as isize - 1;
        let mut first_non_slash_end: isize = -1;
        let mut i = path.len() as isize - 1;
        while i >= start as isize {
            let code = path[i as usize];
            if sep(code) {
                if !matched_slash {
                    start = i as usize + 1;
                    break;
                }
            } else {
                if first_non_slash_end == -1 {
                    matched_slash = false;
                    first_non_slash_end = i + 1;
                }
                if ext_idx >= 0 {
                    if code == suffix[ext_idx as usize] {
                        ext_idx -= 1;
                        if ext_idx == -1 {
                            end = i;
                        }
                    } else {
                        ext_idx = -1;
                        end = first_non_slash_end;
                    }
                }
            }
            i -= 1;
        }
        if start as isize == end {
            end = first_non_slash_end;
        } else if end == -1 {
            end = path.len() as isize;
        }
        return slice(path, start as isize, end);
    }
    let mut i = path.len() as isize - 1;
    while i >= start as isize {
        if sep(path[i as usize]) {
            if !matched_slash {
                start = i as usize + 1;
                break;
            }
        } else if end == -1 {
            matched_slash = false;
            end = i + 1;
        }
        i -= 1;
    }
    if end == -1 {
        return Vec::new();
    }
    slice(path, start as isize, end)
}

// `String.prototype.slice` with non-negative bounds.
pub(super) fn slice(s: &[u16], start: isize, end: isize) -> Units {
    let len = s.len() as isize;
    let start = start.clamp(0, len) as usize;
    let end = end.clamp(0, len) as usize;
    if start >= end {
        Vec::new()
    } else {
        s[start..end].to_vec()
    }
}

pub(super) fn extname(path: &[u16], win32: bool) -> Units {
    let sep: fn(u16) -> bool = if win32 { is_sep } else { is_posix_sep };
    let mut start = 0usize;
    let mut start_dot: isize = -1;
    let mut start_part: isize = 0;
    let mut end: isize = -1;
    let mut matched_slash = true;
    let mut pre_dot_state = 0;
    if win32 && path.len() >= 2 && path[1] == COLON && is_device_root(path[0]) {
        start = 2;
        start_part = 2;
    }
    let mut i = path.len() as isize - 1;
    while i >= start as isize {
        let code = path[i as usize];
        if sep(code) {
            if !matched_slash {
                start_part = i + 1;
                break;
            }
            i -= 1;
            continue;
        }
        if end == -1 {
            matched_slash = false;
            end = i + 1;
        }
        if code == DOT {
            if start_dot == -1 {
                start_dot = i;
            } else if pre_dot_state != 1 {
                pre_dot_state = 1;
            }
        } else if start_dot != -1 {
            pre_dot_state = -1;
        }
        i -= 1;
    }
    if start_dot == -1
        || end == -1
        || pre_dot_state == 0
        || (pre_dot_state == 1 && start_dot == end - 1 && start_dot == start_part + 1)
    {
        return Vec::new();
    }
    slice(path, start_dot, end)
}

// `[root, dir, base, ext, name]`.
pub(super) fn posix_parse(path: &[u16]) -> [Units; 5] {
    let mut ret: [Units; 5] = Default::default();
    let [root, dir, base, ext, name] = &mut ret;
    if path.is_empty() {
        return ret;
    }
    let absolute = path[0] == SLASH;
    let start: isize = if absolute {
        *root = vec![SLASH];
        1
    } else {
        0
    };
    let mut start_dot: isize = -1;
    let mut start_part: isize = 0;
    let mut end: isize = -1;
    let mut matched_slash = true;
    let mut pre_dot_state = 0;
    let mut i = path.len() as isize - 1;
    while i >= start {
        let code = path[i as usize];
        if code == SLASH {
            if !matched_slash {
                start_part = i + 1;
                break;
            }
            i -= 1;
            continue;
        }
        if end == -1 {
            matched_slash = false;
            end = i + 1;
        }
        if code == DOT {
            if start_dot == -1 {
                start_dot = i;
            } else if pre_dot_state != 1 {
                pre_dot_state = 1;
            }
        } else if start_dot != -1 {
            pre_dot_state = -1;
        }
        i -= 1;
    }
    if end != -1 {
        let start = if start_part == 0 && absolute {
            1
        } else {
            start_part
        };
        if start_dot == -1
            || pre_dot_state == 0
            || (pre_dot_state == 1 && start_dot == end - 1 && start_dot == start_part + 1)
        {
            *base = slice(path, start, end);
            *name = base.clone();
        } else {
            *name = slice(path, start, start_dot);
            *base = slice(path, start, end);
            *ext = slice(path, start_dot, end);
        }
    }
    if start_part > 0 {
        *dir = slice(path, 0, start_part - 1);
    } else if absolute {
        *dir = vec![SLASH];
    }
    ret
}
