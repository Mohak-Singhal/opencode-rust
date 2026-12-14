//! Node's Win32 path algorithms: roots, `normalize`, `isAbsolute`, `join`, `dirname`, and `parse`.

use super::posix::{normalize_string, slice};
use super::{BACKSLASH, COLON, DOT, Units, at, is_device_root, is_posix_sep, is_sep, units};

// A Win32 path's root: its device (`C:` or `\\server\share`), where the root ends, and whether it is absolute
// (`win32.resolve`'s parse; `normalize` handles a bare UNC root itself).
pub(super) fn win32_root(path: &[u16], _: bool) -> (Units, usize, bool) {
    let len = path.len();
    let mut root_end = 0;
    let mut device: Units = Vec::new();
    let mut absolute = false;
    let code = at(path, 0);
    if len == 1 {
        if is_sep(code) {
            root_end = 1;
            absolute = true;
        }
    } else if is_sep(code) {
        absolute = true;
        if is_sep(at(path, 1)) {
            let mut j = 2;
            let mut last = j;
            while j < len && !is_sep(path[j]) {
                j += 1;
            }
            if j < len && j != last {
                let first = path[last..j].to_vec();
                last = j;
                while j < len && is_sep(path[j]) {
                    j += 1;
                }
                if j < len && j != last {
                    last = j;
                    while j < len && !is_sep(path[j]) {
                        j += 1;
                    }
                    if j == len || j != last {
                        device = units("\\\\");
                        device.extend(first);
                        device.push(BACKSLASH);
                        device.extend_from_slice(&path[last..j]);
                        root_end = j;
                    }
                }
            }
        } else {
            root_end = 1;
        }
    } else if is_device_root(code) && at(path, 1) == COLON {
        device = path[..2].to_vec();
        root_end = 2;
        if len > 2 && is_sep(path[2]) {
            absolute = true;
            root_end = 3;
        }
    }
    (device, root_end, absolute)
}

pub(super) fn win32_normalize(path: &[u16]) -> Units {
    let len = path.len();
    if len == 0 {
        return vec![DOT];
    }
    let mut root_end = 0;
    let mut device: Option<Units> = None;
    let mut absolute = false;
    let code = path[0];
    if len == 1 {
        return if is_posix_sep(code) {
            vec![BACKSLASH]
        } else {
            path.to_vec()
        };
    }
    if is_sep(code) {
        absolute = true;
        if is_sep(path[1]) {
            let mut j = 2;
            let mut last = j;
            while j < len && !is_sep(path[j]) {
                j += 1;
            }
            if j < len && j != last {
                let first = path[last..j].to_vec();
                last = j;
                while j < len && is_sep(path[j]) {
                    j += 1;
                }
                if j < len && j != last {
                    last = j;
                    while j < len && !is_sep(path[j]) {
                        j += 1;
                    }
                    if j == len {
                        let mut out = units("\\\\");
                        out.extend(first);
                        out.push(BACKSLASH);
                        out.extend_from_slice(&path[last..]);
                        out.push(BACKSLASH);
                        return out;
                    }
                    if j != last {
                        let mut d = units("\\\\");
                        d.extend(first);
                        d.push(BACKSLASH);
                        d.extend_from_slice(&path[last..j]);
                        device = Some(d);
                        root_end = j;
                    }
                }
            }
        } else {
            root_end = 1;
        }
    } else if is_device_root(code) && path[1] == COLON {
        device = Some(path[..2].to_vec());
        root_end = 2;
        if len > 2 && is_sep(path[2]) {
            absolute = true;
            root_end = 3;
        }
    }
    let mut tail = if root_end < len {
        normalize_string(&path[root_end..], !absolute, BACKSLASH, is_sep)
    } else {
        Vec::new()
    };
    if tail.is_empty() && !absolute {
        tail = vec![DOT];
    }
    if !tail.is_empty() && is_sep(path[len - 1]) {
        tail.push(BACKSLASH);
    }
    match device {
        None => {
            if absolute {
                tail.insert(0, BACKSLASH);
            }
            tail
        }
        Some(mut device) => {
            if absolute {
                device.push(BACKSLASH);
            }
            device.extend(tail);
            device
        }
    }
}

pub(super) fn win32_is_absolute(path: &[u16]) -> bool {
    let len = path.len();
    if len == 0 {
        return false;
    }
    let code = path[0];
    is_sep(code) || (len > 2 && is_device_root(code) && path[1] == COLON && is_sep(path[2]))
}

pub(super) fn win32_join(paths: &[Units]) -> Units {
    let mut joined: Option<Units> = None;
    let mut first_part: Units = Vec::new();
    for arg in paths {
        if arg.is_empty() {
            continue;
        }
        match &mut joined {
            None => {
                joined = Some(arg.clone());
                first_part = arg.clone();
            }
            Some(j) => {
                j.push(BACKSLASH);
                j.extend_from_slice(arg);
            }
        }
    }
    let Some(mut joined) = joined else {
        return vec![DOT];
    };
    let mut needs_replace = true;
    let mut slash_count = 0;
    if is_sep(at(&first_part, 0)) {
        slash_count += 1;
        let first_len = first_part.len();
        if first_len > 1 && is_sep(first_part[1]) {
            slash_count += 1;
            if first_len > 2 {
                if is_sep(first_part[2]) {
                    slash_count += 1;
                } else {
                    needs_replace = false;
                }
            }
        }
    }
    if needs_replace {
        while slash_count < joined.len() && is_sep(joined[slash_count]) {
            slash_count += 1;
        }
        if slash_count >= 2 {
            let mut out = vec![BACKSLASH];
            out.extend_from_slice(&joined[slash_count..]);
            joined = out;
        }
    }
    win32_normalize(&joined)
}

pub(super) fn win32_dirname(path: &[u16]) -> Units {
    let len = path.len();
    if len == 0 {
        return vec![DOT];
    }
    let mut root_end: isize = -1;
    let mut offset = 0;
    let code = path[0];
    if len == 1 {
        return if is_sep(code) {
            path.to_vec()
        } else {
            vec![DOT]
        };
    }
    if is_sep(code) {
        root_end = 1;
        offset = 1;
        if is_sep(path[1]) {
            let mut j = 2;
            let mut last = j;
            while j < len && !is_sep(path[j]) {
                j += 1;
            }
            if j < len && j != last {
                last = j;
                while j < len && is_sep(path[j]) {
                    j += 1;
                }
                if j < len && j != last {
                    last = j;
                    while j < len && !is_sep(path[j]) {
                        j += 1;
                    }
                    if j == len {
                        return path.to_vec();
                    }
                    if j != last {
                        root_end = j as isize + 1;
                        offset = j + 1;
                    }
                }
            }
        }
    } else if is_device_root(code) && path[1] == COLON {
        root_end = if len > 2 && is_sep(path[2]) { 3 } else { 2 };
        offset = root_end as usize;
    }
    let mut end: isize = -1;
    let mut matched_slash = true;
    let mut i = len as isize - 1;
    while i >= offset as isize {
        if is_sep(path[i as usize]) {
            if !matched_slash {
                end = i;
                break;
            }
        } else {
            matched_slash = false;
        }
        i -= 1;
    }
    if end == -1 {
        if root_end == -1 {
            return vec![DOT];
        }
        end = root_end;
    }
    slice(path, 0, end)
}

pub(super) fn win32_parse(path: &[u16]) -> [Units; 5] {
    let mut ret: [Units; 5] = Default::default();
    if path.is_empty() {
        return ret;
    }
    let len = path.len();
    let mut root_end = 0usize;
    let code = path[0];
    {
        let [root, dir, base, _, name] = &mut ret;
        if len == 1 {
            if is_sep(code) {
                *root = path.to_vec();
                *dir = path.to_vec();
            } else {
                *base = path.to_vec();
                *name = path.to_vec();
            }
            return ret;
        }
    }
    if is_sep(code) {
        root_end = 1;
        if is_sep(path[1]) {
            let mut j = 2;
            let mut last = j;
            while j < len && !is_sep(path[j]) {
                j += 1;
            }
            if j < len && j != last {
                last = j;
                while j < len && is_sep(path[j]) {
                    j += 1;
                }
                if j < len && j != last {
                    last = j;
                    while j < len && !is_sep(path[j]) {
                        j += 1;
                    }
                    if j == len {
                        root_end = j;
                    } else if j != last {
                        root_end = j + 1;
                    }
                }
            }
        }
    } else if is_device_root(code) && path[1] == COLON {
        if len <= 2 {
            ret[0] = path.to_vec();
            ret[1] = path.to_vec();
            return ret;
        }
        root_end = 2;
        if is_sep(path[2]) {
            if len == 3 {
                ret[0] = path.to_vec();
                ret[1] = path.to_vec();
                return ret;
            }
            root_end = 3;
        }
    }
    let [root, dir, base, ext, name] = &mut ret;
    if root_end > 0 {
        *root = path[..root_end].to_vec();
    }
    let mut start_dot: isize = -1;
    let mut start_part = root_end as isize;
    let mut end: isize = -1;
    let mut matched_slash = true;
    let mut pre_dot_state = 0;
    let mut i = len as isize - 1;
    while i >= root_end as isize {
        let code = path[i as usize];
        if is_sep(code) {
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
        if start_dot == -1
            || pre_dot_state == 0
            || (pre_dot_state == 1 && start_dot == end - 1 && start_dot == start_part + 1)
        {
            *base = slice(path, start_part, end);
            *name = base.clone();
        } else {
            *name = slice(path, start_part, start_dot);
            *base = slice(path, start_part, end);
            *ext = slice(path, start_dot, end);
        }
    }
    if start_part > 0 && start_part != root_end as isize {
        *dir = slice(path, 0, start_part - 1);
    } else {
        *dir = root.clone();
    }
    ret
}
