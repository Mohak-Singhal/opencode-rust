//! Directory changes: the operands of `cd`-like commands resolved against the cwd, `~user` homes,
//! known directory variables, and the environment.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use super::words::{Part, has_powershell_dot_wildcard};
use super::{POWERSHELL_LITERAL_FLAG_RE, POWERSHELL_PATH_FLAG_RE, POWERSHELL_STACK_FLAG_RE};

/// The directories a directory command changes to, and whether they are all it can change to (a dynamic or
/// unresolvable operand, `cd -`, `popd`, or a missing operand leaves the command as a permission resource).
pub(super) fn directory_args(
    command: &[Part],
    powershell: bool,
    cwd: &str,
    shell: &str,
    home: &Path,
) -> (Vec<String>, bool) {
    let head = command
        .first()
        .map(|part| part.text.to_lowercase())
        .unwrap_or_default();
    if head == "popd" || head == "pop-location" {
        return (vec![], false);
    }

    if !powershell {
        let mut end_of_options = false;
        let operands: Vec<&Part> = command
            .iter()
            .skip(1)
            .filter(|part| {
                if end_of_options {
                    return true;
                }
                if part.text == "--" {
                    end_of_options = true;
                    return false;
                }
                part.text == "-" || !part.text.starts_with('-')
            })
            .collect();
        if operands.is_empty() {
            return (vec![], false);
        }
        let directories: Vec<String> = operands
            .iter()
            .filter(|part| part.text != "-")
            .filter_map(|part| {
                directory_argument(&part.text, false, cwd, shell, home, part.unquoted_tilde)
            })
            .collect();
        let complete = directories.len() == operands.len();
        return (directories, complete);
    }

    let mut directories = vec![];
    let mut path_flag = false;
    let mut literal_flag = false;
    let mut end_of_parameters = false;
    let mut saw_operand = false;
    let mut complete = true;
    for part in command.iter().skip(1) {
        if !end_of_parameters && part.text == "--" {
            end_of_parameters = true;
            continue;
        }
        if path_flag {
            saw_operand = true;
            let value = if !literal_flag
                && (has_powershell_dot_wildcard(&part.raw) || part.text == "-" || part.text == "+")
            {
                None
            } else {
                directory_argument(&part.text, true, cwd, shell, home, false)
            };
            match value {
                Some(value) => directories.push(value),
                None => complete = false,
            }
            path_flag = false;
            literal_flag = false;
            continue;
        }
        if !end_of_parameters && part.parameter {
            if POWERSHELL_STACK_FLAG_RE.is_match(&part.text) {
                return (directories, false);
            }
            path_flag = POWERSHELL_PATH_FLAG_RE.is_match(&part.text);
            literal_flag = POWERSHELL_LITERAL_FLAG_RE.is_match(&part.text);
            continue;
        }
        saw_operand = true;
        let stack_shortcut = !end_of_parameters && (part.raw == "-" || part.raw == "+");
        let value = if has_powershell_dot_wildcard(&part.raw) || stack_shortcut {
            None
        } else {
            directory_argument(&part.text, true, cwd, shell, home, false)
        };
        match value {
            Some(value) => directories.push(value),
            None => complete = false,
        }
    }
    (directories, saw_operand && complete)
}

fn directory_argument(
    value: &str,
    powershell: bool,
    cwd: &str,
    shell: &str,
    home: &Path,
    unquoted_tilde: bool,
) -> Option<String> {
    if !powershell {
        return expand_known_directory(value, false, cwd, home, unquoted_tilde);
    }
    let quote = value.chars().next();
    let text = match quote {
        Some(q @ ('"' | '\'')) if value.ends_with(q) => {
            // `value.slice(1, -1)`; a lone quote character yields "".
            let inner: Vec<char> = value.chars().collect();
            if inner.len() >= 2 {
                inner[1..inner.len() - 1].iter().collect()
            } else {
                String::new()
            }
        }
        _ => value.to_string(),
    };
    // PowerShell exposes environment variables through $env:NAME and provides these
    // automatic directory variables. Expand only values we can determine without executing code.
    static BRACED_ENV: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\$\{env:([^}]+)\}").expect("constant regex"));
    static ENV: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\$env:([A-Za-z_][A-Za-z0-9_]*)").expect("constant regex")
    });
    static AUTOMATIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\$(?:\{(HOME|PWD|PSHOME)\}|(HOME|PWD|PSHOME))").expect("constant regex")
    });
    let text = BRACED_ENV.replace_all(&text, |c: &regex::Captures| {
        environment(&c[1]).unwrap_or_default()
    });
    let text = ENV.replace_all(&text, |c: &regex::Captures| {
        environment(&c[1]).unwrap_or_default()
    });
    // `(?=$|[\\/])` after the bare form is checked by hand (the regex crate has no lookahead).
    let mut expanded = String::new();
    let mut last_end = 0;
    for captures in AUTOMATIC.captures_iter(&text) {
        let whole = captures.get(0).expect("group 0 always matches");
        if captures.get(2).is_some() {
            let after = &text[whole.end()..];
            if !(after.is_empty() || after.starts_with('/') || after.starts_with('\\')) {
                continue;
            }
        }
        let key = captures
            .get(1)
            .or(captures.get(2))
            .map(|m| m.as_str().to_uppercase())
            .unwrap_or_default();
        expanded.push_str(&text[last_end..whole.start()]);
        expanded.push_str(&match key.as_str() {
            "HOME" => home.to_string_lossy().into_owned(),
            "PWD" => cwd.to_string(),
            _ => dirname(shell),
        });
        last_end = whole.end();
    }
    expanded.push_str(&text[last_end..]);
    expand_known_directory(&expanded, true, cwd, home, false)
}

fn dirname(path: &str) -> String {
    match Path::new(path).parent() {
        Some(parent) if parent.as_os_str().is_empty() => ".".to_string(),
        Some(parent) => parent.to_string_lossy().into_owned(),
        None => path.to_string(),
    }
}

fn expand_known_directory(
    value: &str,
    powershell: bool,
    cwd: &str,
    home: &Path,
    unquoted_tilde: bool,
) -> Option<String> {
    // Unknown shell expressions cannot be resolved safely during permission analysis.
    if value.contains('$') || value.contains('`') || (powershell && value.starts_with('(')) {
        return None;
    }
    let resolved = value.replace('\0', "$");
    let home_text = home.to_string_lossy();
    if resolved == "~" {
        return Some(home_text.into_owned());
    }
    if resolved.starts_with("~/") || (cfg!(windows) && resolved.starts_with("~\\")) {
        return Some(join(&home_text, &resolved[2..]));
    }
    if unquoted_tilde && !cfg!(windows) {
        if resolved == "~+" {
            return Some(cwd.to_string());
        }
        if let Some(rest) = resolved.strip_prefix("~+/") {
            return Some(join(cwd, rest));
        }
        // `~-`, `~+N`, `~-N` and `~N` name directory-stack entries.
        static STACK: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^~(?:[-+][0-9]*|[0-9]+)").expect("constant regex"));
        static USER: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^~([A-Za-z_][A-Za-z0-9._-]*)").expect("constant regex"));
        let bounded = |end: usize| resolved[end..].is_empty() || resolved[end..].starts_with('/');
        if STACK.find(&resolved).is_some_and(|m| bounded(m.end())) {
            return None;
        }
        if let Some(user) = USER
            .captures(&resolved)
            .and_then(|c| c.get(1))
            .filter(|m| bounded(m.end()))
        {
            let user_home = resolve_user_home(user.as_str(), &home_text)?;
            return Some(join(&user_home, &resolved[user.end()..]));
        }
    }
    Some(resolved)
}

/// `/etc/passwd` login names to home directories (later lines win, like `new Map(entries)`).
fn passwd_homes() -> &'static std::collections::HashMap<String, String> {
    static HOMES: std::sync::OnceLock<std::collections::HashMap<String, String>> =
        std::sync::OnceLock::new();
    HOMES.get_or_init(|| {
        let content = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
        content
            .split('\n')
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .filter_map(|line| {
                let fields: Vec<&str> = line.split(':').collect();
                let name = fields.first().copied().unwrap_or("");
                let home = fields.get(5).copied().unwrap_or("");
                (!name.is_empty() && !home.is_empty()).then(|| (name.to_string(), home.to_string()))
            })
            .collect()
    })
}

/// `os.userInfo()` under Bun: the effective user's login name, with `os.homedir()` as the home.
fn current_username() -> Option<String> {
    #[cfg(unix)]
    {
        let mut buffer = vec![0 as libc::c_char; 16 * 1024];
        // SAFETY: `passwd` is a plain C struct of integers and pointers, for which all-zero bytes is a valid value.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: getpwuid_r writes into `entry` and `buffer`, which outlive the call and the reads below.
        let status = unsafe {
            libc::getpwuid_r(
                libc::geteuid(),
                &mut entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut found,
            )
        };
        if status != 0 || found.is_null() || entry.pw_name.is_null() {
            return None;
        }
        // SAFETY: pw_name points into `buffer` as a NUL-terminated string.
        let name = unsafe { std::ffi::CStr::from_ptr(entry.pw_name) };
        Some(name.to_string_lossy().into_owned())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn resolve_user_home(user: &str, home: &str) -> Option<String> {
    if !home.is_empty() && current_username().as_deref() == Some(user) {
        return Some(home.to_string());
    }
    if let Some(home) = passwd_homes().get(user) {
        return Some(home.clone());
    }
    if cfg!(target_os = "macos") {
        let candidate = format!("/Users/{user}");
        if Path::new(&candidate).is_dir() {
            return Some(candidate);
        }
    }
    None
}

/// `path.join(base, rest)`: joins and normalizes `.`/`..` segments and duplicate separators.
fn join(base: &str, rest: &str) -> String {
    if rest.is_empty() {
        return normalize(base);
    }
    normalize(&format!("{base}/{rest}"))
}

fn normalize(path: &str) -> String {
    let absolute = path.starts_with('/');
    let trailing = path.ends_with('/') && path.len() > 1;
    let mut parts: Vec<&str> = vec![];
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let mut out = parts.join("/");
    if absolute {
        out.insert(0, '/');
    }
    if trailing && !out.ends_with('/') {
        out.push('/');
    }
    if out.is_empty() {
        out.push('.');
    }
    PathBuf::from(out).to_string_lossy().into_owned()
}

fn environment(key: &str) -> Option<String> {
    if !cfg!(windows) {
        return std::env::var(key).ok();
    }
    std::env::vars()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value)
}
