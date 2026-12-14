//! Shell command scanning for permissions (`core/src/shell/parse.ts`): turns the portable scanner's
//! (`super::scan`) commands into permission resources, saved prefixes and directory changes.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::scan::{self, Dialect, ScanOutcome};

mod arity;
mod directory;
#[cfg(test)]
mod tests;
mod words;

pub use arity::prefix;

use arity::PREFIX_LENGTH;
use directory::directory_args;
use words::{
    bash_parts, is_foreach_head, powershell_parts, unwrap_directory_command, wildcard_match,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanCommand {
    pub resource: String,
    pub save: String,
}

/// `ShellParse.OpaqueError`: a command the portable scanner cannot analyze, with the scanner's reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpaqueError {
    pub reason: String,
}

impl std::fmt::Display for OpaqueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Portable shell scanner cannot analyze command: {}",
            self.reason
        )
    }
}

impl std::error::Error for OpaqueError {}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScanResult {
    pub commands: Vec<ScanCommand>,
    pub directories: Vec<String>,
}

/// JavaScript `\s` as a regex character-class body.
const JS_SPACE: &str = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

const CWD: &[&str] = &[
    "cd",
    "chdir",
    "popd",
    "pushd",
    "push-location",
    "set-location",
];

static POWERSHELL_PATH_FLAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^-(?:p(?:ath|at|a)?|lp|l(?:i(?:t(?:e(?:r(?:a(?:l(?:p(?:a(?:t(?:h)?)?)?)?)?)?)?)?)?)?|psp(?:a(?:t(?:h)?)?)?):?$")
        .expect("constant regex")
});
static POWERSHELL_LITERAL_FLAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^-(?:lp|l(?:i(?:t(?:e(?:r(?:a(?:l(?:p(?:a(?:t(?:h)?)?)?)?)?)?)?)?)?)?|psp(?:a(?:t(?:h)?)?)?):?$").expect("constant regex")
});
static POWERSHELL_STACK_FLAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^-(?:stack(?:name|nam|na|n)?|st):?$").expect("constant regex")
});

/// `ShellSelect.name`
pub fn shell_name(shell: &str) -> String {
    if cfg!(windows) {
        let normalized = windows_path(shell).replace('\\', "/");
        let base = normalized.rsplit('/').next().unwrap_or("");
        let stem = match base.rfind('.') {
            Some(dot) if dot > 0 => &base[..dot],
            _ => base,
        };
        return stem.to_lowercase();
    }
    let trimmed = shell.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or("").to_lowercase()
}

/// `ShellSelect.ps`
pub fn is_powershell(shell: &str) -> bool {
    matches!(shell_name(shell).as_str(), "powershell" | "pwsh")
}

fn windows_path(p: &str) -> String {
    static DRIVE_COLON: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^/([a-zA-Z]):(?:[\\/]|$)").expect("constant regex"));
    static DRIVE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^/([a-zA-Z])(?:/|$)").expect("constant regex"));
    static CYGDRIVE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^/cygdrive/([a-zA-Z])(?:/|$)").expect("constant regex"));
    static MNT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^/mnt/([a-zA-Z])(?:/|$)").expect("constant regex"));
    let mut out = p.to_string();
    for re in [&*DRIVE_COLON, &*DRIVE, &*CYGDRIVE, &*MNT] {
        out = re
            .replace(&out, |c: &regex::Captures| {
                format!("{}:/", c[1].to_uppercase())
            })
            .into_owned();
    }
    out
}

/// Mirrors `ShellParse.scan`: the portable scanner's commands, with permission resources, saved prefixes and the
/// directories that directory commands change to. `shell` = full shell path; `home` = `os.homedir()`.
/// `Err` is the model-visible message.
pub fn scan(command: &str, shell: &str, cwd: &str, home: &Path) -> Result<ScanResult, OpaqueError> {
    let powershell = is_powershell(shell);
    let name = shell_name(shell);
    let outcome = if powershell {
        scan::scan_powershell(command)
    } else {
        let dialect = match name.as_str() {
            "bash" => Dialect::Bash,
            "zsh" => Dialect::Zsh,
            _ => Dialect::Posix,
        };
        scan::scan(command, dialect)
    };
    let commands = match outcome {
        ScanOutcome::Opaque(reason) => {
            return Err(OpaqueError {
                reason: reason.as_str().to_string(),
            });
        }
        ScanOutcome::Scanned(commands) => commands,
    };

    let mut output = ScanResult::default();
    for item in commands {
        // Declarations are skipped as standalone permission resources, while nested substitutions remain.
        if item.declaration {
            continue;
        }
        if let Some(prefix_end) = item.redirect_prefix_end {
            let head: String = item.resource.chars().take(prefix_end).collect();
            let separator = item
                .resource
                .chars()
                .nth(prefix_end)
                .filter(|next| matches!(next, '\t' | '\n'))
                .unwrap_or(' ');
            output.commands.push(ScanCommand {
                save: format!("{head}{separator}*"),
                resource: item.resource,
            });
            continue;
        }
        let words: Vec<String> = match item.redirect_word_count {
            None => item.raw_words.clone(),
            Some(count) => item.raw_words.iter().take(count).cloned().collect(),
        };
        // Bare statement-head foreach blocks act as PowerShell control flow rather than cmdlet invocations.
        if powershell
            && item.statement_head
            && words.first().is_some_and(|w| is_foreach_head(w))
            && words.len() > 1
            && words[1..].iter().all(|word| word.starts_with('{'))
        {
            continue;
        }
        let parts = if powershell {
            powershell_parts(&words, &item.words)
        } else {
            bash_parts(&item)
        };
        let unwrapped = unwrap_directory_command(
            if powershell { &words } else { &item.raw_words },
            powershell,
        );
        if let Some(offset) = unwrapped {
            let command = &parts[offset.min(parts.len())..];
            let (directories, complete) = directory_args(command, powershell, cwd, shell, home);
            output.directories.extend(directories);
            // Wrapped directory commands (`builtin cd`, `command cd`) stay permission resources.
            if offset == 0 && complete {
                continue;
            }
        }
        let head: Vec<String> = words.iter().take(PREFIX_LENGTH).cloned().collect();
        let selected = prefix(&head);
        let conventional = format!("{} *", selected.join(" "));
        let end = if selected.is_empty() {
            None
        } else {
            item.word_ends
                .as_ref()
                .and_then(|ends| ends.get(selected.len() - 1))
                .copied()
        };
        // Keep existing grants stable unless normalized spacing loses the original source boundary.
        let save = match end {
            Some(end) if powershell && !wildcard_match(&item.resource, &conventional) => {
                let resource = &item.resource;
                if resource.get(end..).and_then(|rest| rest.chars().next()) == Some('(') {
                    format!("{}(*", &resource[..end])
                } else {
                    let boundary = item
                        .word_ends
                        .as_ref()
                        .and_then(|ends| {
                            ends.iter().copied().find(|&value| {
                                value >= end
                                    && (value >= resource.len()
                                        || resource
                                            .get(value..)
                                            .and_then(|rest| rest.chars().next())
                                            .is_some_and(scan::js_space))
                            })
                        })
                        .unwrap_or(end)
                        .min(resource.len());
                    static SEPARATOR: LazyLock<Regex> = LazyLock::new(|| {
                        Regex::new(&format!(
                            "^[{JS_SPACE}]+(?:`(?:\\r\\n|\\r|\\n)[{JS_SPACE}]*)?"
                        ))
                        .expect("constant regex")
                    });
                    let rest = resource.get(boundary..).unwrap_or("");
                    let separator = SEPARATOR.find(rest).map(|m| m.as_str()).unwrap_or(" ");
                    format!(
                        "{}{}*",
                        resource.get(..boundary).unwrap_or(resource),
                        separator
                    )
                }
            }
            _ => conventional,
        };
        output.commands.push(ScanCommand {
            resource: item.resource,
            save,
        });
    }
    Ok(output)
}
