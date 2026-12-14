//! Collapsing long tool output and shell commands to a line/char budget.

use crate::util::locale;
use crate::util::locale::width as sw;

/// Shell output collapsing (`collapse-tool-output.ts`).
pub fn collapse_tool_output(output: &str, max_lines: usize, max_chars: usize) -> (String, bool) {
    let lines: Vec<&str> = output.split('\n').collect();
    if lines.len() <= max_lines && output.chars().count() <= max_chars {
        return (output.to_string(), false);
    }
    let mut visible: Vec<String> = lines
        .iter()
        .take(max_lines)
        .map(|s| s.to_string())
        .collect();
    if lines.len() > max_lines
        && let Some(l) = visible.last_mut()
    {
        l.push('…');
    }
    let preview = visible.join("\n");
    if preview.chars().count() > max_chars {
        let cut: String = preview.chars().take(max_chars.saturating_sub(1)).collect();
        return (format!("{cut}…"), true);
    }
    (preview, true)
}

fn collapse_tail(output: &str, max_lines: usize, max_chars: usize) -> String {
    let lines: Vec<&str> = output.split('\n').collect();
    if lines.len() <= max_lines && output.chars().count() <= max_chars {
        return output.to_string();
    }
    let count = (lines.len() as isize - (max_lines as isize - 1).max(0)).max(1);
    let label = format!(
        "({count} earlier {})",
        if count == 1 { "line" } else { "lines" }
    );
    if max_lines <= 1 {
        return label;
    }
    let preview: Vec<char> = lines[lines.len().saturating_sub(max_lines - 1)..]
        .join("\n")
        .chars()
        .collect();
    let available = max_chars as isize - label.chars().count() as isize - 1;
    if available <= 0 {
        return label;
    }
    let tail: String = preview[preview.len().saturating_sub(available as usize)..]
        .iter()
        .collect();
    format!("{label}\n{tail}")
}

fn collapse_command(input: &str, max_lines: usize, line_w: usize) -> (String, bool, usize) {
    let mut visible: Vec<&str> = Vec::new();
    let mut lines = 1;
    let mut w = 0;
    let mut overflow = false;
    for g in locale::graphemes(input) {
        if g == "\n" {
            if lines >= max_lines {
                overflow = true;
                break;
            }
            visible.push(g);
            lines += 1;
            w = 0;
            continue;
        }
        let n = sw(g);
        if w + n > line_w {
            if lines >= max_lines {
                overflow = true;
                break;
            }
            lines += 1;
            w = 0;
        }
        visible.push(g);
        w += n;
    }
    if !overflow {
        return (input.to_string(), false, lines);
    }
    if w >= line_w
        && let Some(r) = visible.pop()
        && r != "\n"
    {
        let _ = r;
    }
    (format!("{}…", visible.concat()), true, lines)
}

/// `collapseShellOutput`: returns (input, output, overflow).
pub fn collapse_shell(
    input: &str,
    output: &str,
    max_lines: usize,
    max_chars: usize,
) -> (String, String, bool) {
    if input.is_empty() {
        let (_, of) = collapse_tool_output(output, max_lines, max_chars);
        return (
            String::new(),
            if of {
                collapse_tail(output, max_lines, max_chars)
            } else {
                output.to_string()
            },
            of,
        );
    }
    let cmd_lines = max_lines.min(2);
    let line_chars = (max_chars / max_lines.max(1)).max(1);
    let (cmd, cmd_of, used) = collapse_command(input, cmd_lines, line_chars);
    if output.is_empty() {
        return (cmd, String::new(), cmd_of);
    }
    let lines = max_lines.saturating_sub(used + 1).max(1);
    let chars = max_chars.saturating_sub(cmd.chars().count() + 2).max(1);
    let (_, of) = collapse_tool_output(output, lines, chars);
    (
        cmd,
        if of {
            collapse_tail(output, lines, chars)
        } else {
            output.to_string()
        },
        cmd_of || of,
    )
}
