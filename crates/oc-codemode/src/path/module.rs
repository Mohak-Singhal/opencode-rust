//! [`Module`] dispatch: each path function by name, `format`, and the Win32 methods that need the session directory.

use super::posix::{
    basename, extname, normalize_string, posix_dirname, posix_join, posix_normalize, posix_parse,
    posix_relative, posix_resolve,
};
use super::values::{node_string_arg, string_arg, to_js_string, truthy, type_error, type_name};
use super::win32::{
    win32_dirname, win32_is_absolute, win32_join, win32_normalize, win32_parse, win32_root,
};
use super::{
    BACKSLASH, COLON, DOT, Flavour, Module, QUESTION, SLASH, Units, at, is_device_root, is_sep,
    text, units,
};
use crate::host::HostValue;

impl Module {
    pub fn new(flavour: Flavour, cwd: impl Into<String>) -> Module {
        Module {
            flavour,
            cwd: cwd.into(),
        }
    }

    fn win32(&self) -> bool {
        self.flavour == Flavour::Win32
    }

    /// Calls the module's function `name` (`resolve`, `normalize`, `isAbsolute`, `join`, `relative`,
    /// `toNamespacedPath`, `dirname`, `basename`, `extname`, `format`, `parse`, `matchesGlob`) as a program would,
    /// with Bun's checks; `Err` is the error it throws.
    pub fn call(&self, name: &str, args: &[HostValue]) -> Result<HostValue, HostValue> {
        let arg = |i: usize| args.get(i).cloned().unwrap_or(HostValue::Undefined);
        let s = |u: Units| HostValue::String(text(&u));
        Ok(match name {
            "resolve" => {
                let mut paths = Vec::with_capacity(args.len());
                // POSIX stops at the first absolute path from the end, so earlier arguments aren't checked.
                for (i, value) in args.iter().enumerate().rev() {
                    let path = string_arg(value, &format!("paths[{i}]"))?;
                    let absolute = at(&path, 0) == SLASH;
                    paths.push(path);
                    if !self.win32() && absolute {
                        break;
                    }
                }
                paths.reverse();
                s(if self.win32() {
                    self.win32_resolve(&paths)
                } else {
                    posix_resolve(&paths, &self.cwd)
                })
            }
            "normalize" => {
                let path = string_arg(&arg(0), "path")?;
                s(if self.win32() {
                    win32_normalize(&path)
                } else {
                    posix_normalize(&path)
                })
            }
            "isAbsolute" => {
                let path = string_arg(&arg(0), "path")?;
                HostValue::Bool(if self.win32() {
                    win32_is_absolute(&path)
                } else {
                    at(&path, 0) == SLASH
                })
            }
            "join" => {
                let mut paths = Vec::with_capacity(args.len());
                for (i, value) in args.iter().enumerate() {
                    paths.push(string_arg(value, &format!("paths[{i}]"))?);
                }
                s(if self.win32() {
                    win32_join(&paths)
                } else {
                    posix_join(&paths)
                })
            }
            "relative" => {
                let from = string_arg(&arg(0), "from")?;
                let to = string_arg(&arg(1), "to")?;
                s(if self.win32() {
                    self.win32_relative(&from, &to)
                } else {
                    posix_relative(&from, &to, &self.cwd)
                })
            }
            "toNamespacedPath" => match arg(0) {
                HostValue::String(path) if self.win32() && !path.is_empty() => {
                    s(self.win32_to_namespaced(&units(&path)))
                }
                other => other,
            },
            "dirname" => {
                let path = string_arg(&arg(0), "path")?;
                s(if self.win32() {
                    win32_dirname(&path)
                } else {
                    posix_dirname(&path)
                })
            }
            "basename" => {
                let suffix = match arg(1) {
                    HostValue::Undefined => None,
                    other => Some(string_arg(&other, "ext")?),
                };
                let path = string_arg(&arg(0), "path")?;
                s(basename(&path, suffix.as_deref(), self.win32()))
            }
            "extname" => {
                let path = string_arg(&arg(0), "path")?;
                s(extname(&path, self.win32()))
            }
            "format" => self.format(&arg(0))?,
            "parse" => {
                let path = string_arg(&arg(0), "path")?;
                let parsed = if self.win32() {
                    win32_parse(&path)
                } else {
                    posix_parse(&path)
                };
                HostValue::Object(
                    ["root", "dir", "base", "ext", "name"]
                        .iter()
                        .zip(parsed)
                        .map(|(key, value)| (key.to_string(), s(value)))
                        .collect(),
                )
            }
            "matchesGlob" => {
                let path = node_string_arg(&arg(0), "path")?;
                let pattern = node_string_arg(&arg(1), "pattern")?;
                // Bun matches a Windows path and pattern with every backslash as `/` (so nothing is escaped).
                let (path, pattern) = if self.win32() {
                    (path.replace('\\', "/"), pattern.replace('\\', "/"))
                } else {
                    (path, pattern)
                };
                HostValue::Bool(crate::glob::matches(&pattern, &path))
            }
            other => return Err(type_error(format!("path.{other} is not a function"))),
        })
    }

    // `_format`: `${dir}${sep}${base}`, where `dir` is `dir || root` and `base` is `base || name + ext`.
    fn format(&self, object: &HostValue) -> Result<HostValue, HostValue> {
        let fields: &[(String, HostValue)] = match object {
            HostValue::Object(fields) => fields,
            HostValue::Undefined
            | HostValue::Null
            | HostValue::Bool(_)
            | HostValue::Number(_)
            | HostValue::String(_)
            | HostValue::Array(_)
            | HostValue::SparseArray { .. }
            | HostValue::Function(_) => {
                return Err(type_error(format!(
                    "The \"pathObject\" property must be of type object, got {}",
                    type_name(object)
                )));
            }
            HostValue::Unrepresentable(what) if what == "a symbol" || what == "a bigint" => {
                return Err(type_error(format!(
                    "The \"pathObject\" property must be of type object, got {}",
                    type_name(object)
                )));
            }
            // Other objects have none of the fields.
            _ => &[],
        };
        let field = |key: &str| {
            fields
                .iter()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
                .unwrap_or(HostValue::Undefined)
        };
        let root = field("root");
        let dir = match field("dir") {
            dir if truthy(&dir) => dir,
            _ => root.clone(),
        };
        let base = match field("base") {
            base if truthy(&base) => to_js_string(&base),
            _ => {
                let name = field("name");
                let name = if truthy(&name) {
                    to_js_string(&name)
                } else {
                    String::new()
                };
                let ext = field("ext");
                let ext = if truthy(&ext) {
                    let dotted = match &ext {
                        HostValue::String(s) => s.starts_with('.'),
                        HostValue::Array(items) => {
                            matches!(items.first(), Some(HostValue::String(s)) if s == ".")
                        }
                        _ => false,
                    };
                    format!("{}{}", if dotted { "" } else { "." }, to_js_string(&ext))
                } else {
                    String::new()
                };
                format!("{name}{ext}")
            }
        };
        if !truthy(&dir) {
            return Ok(HostValue::String(base));
        }
        let same = match (&dir, &root) {
            (HostValue::String(a), HostValue::String(b)) => a == b,
            (HostValue::Number(a), HostValue::Number(b)) => a == b,
            (HostValue::Bool(a), HostValue::Bool(b)) => a == b,
            _ => false,
        };
        let dir = to_js_string(&dir);
        Ok(HostValue::String(if same {
            format!("{dir}{base}")
        } else {
            format!("{dir}{}{base}", self.flavour.sep())
        }))
    }

    fn win32_cwd(&self) -> Units {
        units(&self.cwd)
    }

    fn win32_resolve(&self, args: &[Units]) -> Units {
        let mut resolved_device: Units = Vec::new();
        let mut resolved_tail: Units = Vec::new();
        let mut resolved_absolute = false;
        let mut i = args.len() as isize - 1;
        while i >= -1 {
            let path: Units = if i >= 0 {
                let path = args[i as usize].clone();
                if path.is_empty() {
                    i -= 1;
                    continue;
                }
                path
            } else if resolved_device.is_empty() {
                self.win32_cwd()
            } else {
                // No per-drive working directories here (`process.env["=C:"]`): the working directory, unless it
                // is on another drive.
                let cwd = self.win32_cwd();
                let lower = |u: &[u16]| text(u).to_lowercase();
                if lower(&cwd[..cwd.len().min(2)]) != lower(&resolved_device)
                    && at(&cwd, 2) == BACKSLASH
                {
                    let mut device = resolved_device.clone();
                    device.push(BACKSLASH);
                    device
                } else {
                    cwd
                }
            };
            let (device, root_end, is_absolute) = win32_root(&path, false);
            if !device.is_empty() {
                if !resolved_device.is_empty() {
                    if text(&device).to_lowercase() != text(&resolved_device).to_lowercase() {
                        i -= 1;
                        continue;
                    }
                } else {
                    resolved_device = device;
                }
            }
            if resolved_absolute {
                if !resolved_device.is_empty() {
                    break;
                }
            } else {
                let mut tail = path[root_end..].to_vec();
                tail.push(BACKSLASH);
                tail.extend_from_slice(&resolved_tail);
                resolved_tail = tail;
                resolved_absolute = is_absolute;
                if is_absolute && !resolved_device.is_empty() {
                    break;
                }
            }
            i -= 1;
        }
        let tail = normalize_string(&resolved_tail, !resolved_absolute, BACKSLASH, is_sep);
        let mut out = resolved_device;
        if resolved_absolute {
            out.push(BACKSLASH);
            out.extend_from_slice(&tail);
            out
        } else {
            out.extend_from_slice(&tail);
            if out.is_empty() { vec![DOT] } else { out }
        }
    }

    fn win32_relative(&self, from: &[u16], to: &[u16]) -> Units {
        if from == to {
            return Vec::new();
        }
        let from_orig = self.win32_resolve(&[from.to_vec()]);
        let to_orig = self.win32_resolve(&[to.to_vec()]);
        if from_orig == to_orig {
            return Vec::new();
        }
        let from = units(&text(&from_orig).to_lowercase());
        let to = units(&text(&to_orig).to_lowercase());
        if from == to {
            return Vec::new();
        }
        let mut from_start = 0;
        while from_start < from.len() && from[from_start] == BACKSLASH {
            from_start += 1;
        }
        let mut from_end = from.len();
        while from_end > from_start + 1 && from[from_end - 1] == BACKSLASH {
            from_end -= 1;
        }
        let from_len = from_end - from_start;
        let mut to_start = 0;
        while to_start < to.len() && to[to_start] == BACKSLASH {
            to_start += 1;
        }
        let mut to_end = to.len();
        while to_end > to_start + 1 && to[to_end - 1] == BACKSLASH {
            to_end -= 1;
        }
        let to_len = to_end - to_start;
        let length = from_len.min(to_len);
        let mut last_common_sep: isize = -1;
        let mut i = 0;
        while i < length {
            let code = from[from_start + i];
            if code != to[to_start + i] {
                break;
            } else if code == BACKSLASH {
                last_common_sep = i as isize;
            }
            i += 1;
        }
        let slice = |s: &[u16], a: usize, b: usize| -> Units {
            s[a.min(s.len())..b.min(s.len()).max(a.min(s.len()))].to_vec()
        };
        if i != length {
            if last_common_sep == -1 {
                return to_orig;
            }
        } else {
            if to_len > length {
                if at(&to, to_start + i) == BACKSLASH {
                    return slice(&to_orig, to_start + i + 1, to_orig.len());
                }
                if i == 2 {
                    return slice(&to_orig, to_start + i, to_orig.len());
                }
            }
            if from_len > length {
                if at(&from, from_start + i) == BACKSLASH {
                    last_common_sep = i as isize;
                } else if i == 2 {
                    last_common_sep = 3;
                }
            }
            if last_common_sep == -1 {
                last_common_sep = 0;
            }
        }
        let mut out: Units = Vec::new();
        let mut j = (from_start as isize + last_common_sep + 1) as usize;
        while j <= from_end {
            if j == from_end || from[j] == BACKSLASH {
                if out.is_empty() {
                    out.extend_from_slice(&[DOT, DOT]);
                } else {
                    out.extend_from_slice(&[BACKSLASH, DOT, DOT]);
                }
            }
            j += 1;
        }
        let mut to_start = (to_start as isize + last_common_sep) as usize;
        if !out.is_empty() {
            out.extend(slice(&to_orig, to_start, to_end));
            return out;
        }
        if at(&to_orig, to_start) == BACKSLASH {
            to_start += 1;
        }
        slice(&to_orig, to_start, to_end)
    }

    fn win32_to_namespaced(&self, path: &[u16]) -> Units {
        let resolved = self.win32_resolve(&[path.to_vec()]);
        if resolved.len() <= 2 {
            return path.to_vec();
        }
        if resolved[0] == BACKSLASH {
            if resolved[1] == BACKSLASH {
                let code = resolved[2];
                if code != QUESTION && code != DOT {
                    let mut out = units("\\\\?\\UNC\\");
                    out.extend_from_slice(&resolved[2..]);
                    return out;
                }
            }
        } else if is_device_root(resolved[0]) && resolved[1] == COLON && resolved[2] == BACKSLASH {
            let mut out = units("\\\\?\\");
            out.extend_from_slice(&resolved);
            return out;
        }
        resolved
    }
}
