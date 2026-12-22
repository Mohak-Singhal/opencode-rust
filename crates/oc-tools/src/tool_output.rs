//! Generic output bounding (`core/src/tool-output.ts`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use oc_schema::ToolContent;
use serde_json::Value;

use crate::tool::ToolResult;

pub const MAX_LINES: usize = 2_000;
pub const MAX_BYTES: usize = 50 * 1024;
pub const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
pub const DIRECTORY: &str = "tool-output";

pub fn file_name() -> String {
    format!("tool_{}", oc_schema::id::create(false, None))
}

pub fn directory(data: &Path) -> PathBuf {
    data.join(DIRECTORY)
}

/// `ToolOutput.save`: writes bytes the model cannot receive inline to a retained file and returns its path.
pub fn save(data: &Path, bytes: &[u8], extension: &str) -> std::io::Result<PathBuf> {
    let dir = directory(data);
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(format!("{}{extension}", file_name()));
    std::fs::write(&file, bytes)?;
    Ok(file)
}

/// `ToolOutput.truncate`. Applied by the session runner after every local tool execution. When the full output
/// can't be saved, the preview is kept and the marker says why; `outputPath` is then left out.
pub fn truncate(result: ToolResult, max_lines: usize, max_bytes: usize, data: &Path) -> ToolResult {
    if result
        .metadata
        .as_ref()
        .is_some_and(|m| m.contains_key("truncated"))
    {
        return result;
    }
    // A line break joins text parts unless the text before already ends in one.
    let mut text = String::new();
    for item in &result.content {
        let ToolContent::Text { text: part } = item else {
            continue;
        };
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(part);
    }
    let total_lines = count_lines(&text);
    if total_lines <= max_lines && text.len() <= max_bytes {
        let mut metadata = result.metadata.clone().unwrap_or_default();
        metadata.insert("truncated".into(), Value::Bool(false));
        return ToolResult {
            metadata: Some(metadata),
            ..result
        };
    }

    let bytes = text.as_bytes();
    let dir = directory(data);
    let file = dir.join(file_name());
    let failure = match std::fs::create_dir_all(&dir) {
        Err(error) => Some(node_error(&error, "mkdir", &dir)),
        Ok(()) => std::fs::write(&file, &text)
            .err()
            .map(|error| node_error(&error, "open", &file)),
    };
    if let Some(failure) = &failure {
        tracing::warn!(file = %file.display(), cause = %failure, "failed to save full tool output");
    }
    let saved = match &failure {
        None => format!("full output saved to {}", file.to_string_lossy()),
        Some(failure) => format!("full output could not be saved: {failure}"),
    };
    let ends = keep_ends(bytes, bytes, 0, bytes.len(), max_bytes, Some(max_lines));
    let note = cut_note(&ends, Some(total_lines), &saved);
    let start_text = String::from_utf8_lossy(ends.start);
    let end_text = String::from_utf8_lossy(ends.end);
    let shown = [start_text.as_ref(), note.as_str(), end_text.as_ref()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .map(strip_trailing_eol)
        .collect::<Vec<_>>()
        .join("\n\n");
    // The text parts become one, where the first was; files keep their places.
    let first = result
        .content
        .iter()
        .position(|item| matches!(item, ToolContent::Text { .. }));
    let bounded: Vec<ToolContent> = match first {
        None => {
            let mut content = result.content;
            content.push(ToolContent::Text { text: shown });
            content
        }
        Some(first_idx) => result
            .content
            .into_iter()
            .enumerate()
            .filter_map(|(index, item)| match item {
                ToolContent::Text { .. } => (index == first_idx).then(|| ToolContent::Text {
                    text: shown.clone(),
                }),
                other => Some(other),
            })
            .collect(),
    };
    let mut metadata = result.metadata.clone().unwrap_or_default();
    metadata.insert("truncated".into(), Value::Bool(true));
    if failure.is_none() {
        metadata.insert(
            "outputPath".into(),
            Value::String(file.to_string_lossy().into_owned()),
        );
    }
    ToolResult {
        output: result.output,
        content: bounded,
        metadata: Some(metadata),
    }
}

fn strip_trailing_eol(part: &str) -> &str {
    part.strip_suffix("\r\n")
        .or_else(|| part.strip_suffix('\n'))
        .unwrap_or(part)
}

/// Kept start and end slices of an oversized output (`ToolOutput.keepEnds`).
pub struct KeptEnds<'a> {
    pub start: &'a [u8],
    pub end: &'a [u8],
    pub end_cuts_line: bool,
    pub cut: usize,
}

/// Find a UTF-8 character crossing `cut`. A valid prefix at a live EOF has `end: None`.
pub fn split_character(bytes: &[u8], cut: usize, running: bool) -> Option<(usize, Option<usize>)> {
    let lower = cut.saturating_sub(3);
    for start in (lower..cut).rev() {
        let lead = bytes[start];
        if (lead & 0xc0) == 0x80 {
            continue;
        }
        if !(0xc2..=0xf4).contains(&lead) {
            return None;
        }
        let width = if lead < 0xe0 {
            2
        } else if lead < 0xf0 {
            3
        } else {
            4
        };
        let end = start + width;
        if end <= cut {
            return None;
        }
        if end <= bytes.len() {
            return std::str::from_utf8(&bytes[start..end])
                .is_ok()
                .then_some((start, Some(end)));
        }
        if running {
            // Incomplete prefix is valid if no invalid byte has been seen yet.
            let prefix = &bytes[start..];
            if let Err(err) = std::str::from_utf8(prefix)
                && err.error_len().is_none()
            {
                return Some((start, None));
            }
        }
        return None;
    }
    None
}

/// Human-readable byte size (`ToolOutput.formatSize`).
pub fn format_size(bytes: usize) -> String {
    let kb = bytes as f64 / 1024.0;
    if kb < 1.0 {
        return if bytes == 1 {
            "1 byte".to_string()
        } else {
            format!("{bytes} bytes")
        };
    }
    if kb > 1024.0 {
        let mb = kb / 1024.0;
        let tie = (mb * 4.0).fract() == 0.0 && (mb * 2.0).fract() != 0.0;
        if tie {
            format!("{:.1} MB", (mb * 10.0).ceil() / 10.0)
        } else {
            format!("{mb:.1} MB")
        }
    } else {
        format!("{} KB", (kb + 0.5).floor())
    }
}

/// The start and end of an output too long for the limits, each up to half of both.
pub fn keep_ends<'a>(
    head: &'a [u8],
    tail: &'a [u8],
    tail_from: usize,
    size: usize,
    max_bytes: usize,
    max_lines: Option<usize>,
) -> KeptEnds<'a> {
    let head_size = size.min(max_bytes.div_ceil(2));
    let tail_start = size.saturating_sub(max_bytes / 2);
    let start_bound = start_end(
        head,
        head_size,
        max_lines.map(|m| m.div_ceil(2)),
        head_size == size,
        tail_start,
    );
    let start = &head[..start_bound];
    let from = end_start(
        tail,
        tail_start.saturating_sub(tail_from),
        max_lines.map(|m| m / 2),
    );
    let end = &tail[from..];
    let end_cuts_line = !end.is_empty() && tail_from + from > 0 && tail[from - 1] != b'\n';
    KeptEnds {
        start,
        end,
        end_cuts_line,
        cut: size.saturating_sub(start.len() + end.len()),
    }
}

/// `"[lines 1001-2000 of 3000 cut (10 KB); ...]"`, or `"part of ..."` when a cut falls inside a line.
pub fn cut_note(ends: &KeptEnds<'_>, total: Option<usize>, saved: &str) -> String {
    let size = format_size(ends.cut);
    let Some(total) = total else {
        return format!("[{size} cut; {saved}]");
    };
    let first = newlines_in(ends.start) + 1;
    let end_lines = newlines_in(ends.end)
        + usize::from(!ends.end.is_empty() && ends.end.last() != Some(&b'\n'));
    let last = total.saturating_sub(end_lines) + usize::from(ends.end_cuts_line);
    let partly =
        (!ends.start.is_empty() && ends.start.last() != Some(&b'\n')) || ends.end_cuts_line;
    let range = if first == last {
        format!("line {first}")
    } else {
        format!("lines {first}-{last}")
    };
    let prefix = if partly { "part of " } else { "" };
    format!("[{prefix}{range} of {total} cut ({size}); {saved}]")
}

pub fn newlines_in(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\n').count()
}

fn start_end(
    bytes: &[u8],
    limit: usize,
    count: Option<usize>,
    whole: bool,
    tail_start: usize,
) -> usize {
    let bound = limit.min(bytes.len());
    if bound == 0 {
        return 0;
    }
    if let Some(count) = count {
        let mut end = 0;
        for _ in 0..count {
            match bytes[end..].iter().position(|&b| b == b'\n') {
                Some(rel) if end + rel < bound => end += rel + 1,
                _ => return snap_start(bytes, bound, whole, tail_start),
            }
        }
        return end;
    }
    snap_start(bytes, bound, whole, tail_start)
}

fn snap_start(bytes: &[u8], bound: usize, whole: bool, tail_start: usize) -> usize {
    if whole {
        return bound;
    }
    if bytes.get(bound) == Some(&b'\n') && bound + 1 < tail_start {
        return bound + 1;
    }
    let line_end = bytes[..bound]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |i| i + 1);
    if line_end * 2 > bound {
        return line_end;
    }
    if bound > 0 && bytes[bound - 1] == b'\r' && bytes.get(bound) == Some(&b'\n') {
        return bound - 1;
    }
    split_character(bytes, bound, false)
        .map(|(start, _)| start)
        .unwrap_or(bound)
}

fn end_start(bytes: &[u8], from: usize, count: Option<usize>) -> usize {
    let min_from = from.min(bytes.len());
    if count == Some(0) || min_from >= bytes.len() {
        return bytes.len();
    }
    if let Some(count) = count {
        let mut start = bytes.len() - usize::from(bytes.last() == Some(&b'\n'));
        for _ in 0..count {
            let previous = if start > 0 {
                bytes[..start].iter().rposition(|&b| b == b'\n')
            } else {
                None
            };
            match previous {
                Some(pos) if pos + 1 >= min_from => start = pos,
                None if min_from == 0 => return 0,
                _ => return snap_end(bytes, min_from),
            }
        }
        return start + 1;
    }
    snap_end(bytes, min_from)
}

fn snap_end(bytes: &[u8], min_from: usize) -> usize {
    if min_from == 0 || bytes[min_from - 1] == b'\n' {
        return min_from;
    }
    if let Some(rel) = bytes[min_from..].iter().position(|&b| b == b'\n') {
        let line_start = min_from + rel + 1;
        if line_start < bytes.len() && (line_start - min_from) * 2 < bytes.len() - min_from {
            return line_start;
        }
    }
    split_character(bytes, min_from, false)
        .and_then(|(_, end)| end)
        .unwrap_or(min_from)
}

/// How many lines `text` has, not counting an empty one after a final line break.
fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let breaks = text.matches('\n').count();
    1 + breaks - usize::from(text.ends_with('\n'))
}

/// Node's text for a failed `fs` call: `<CODE>: <description>, <syscall> '<path>'`.
fn node_error(error: &std::io::Error, syscall: &str, path: &Path) -> String {
    #[cfg(unix)]
    let known = match error.raw_os_error() {
        Some(libc::EEXIST) => Some(("EEXIST", "file already exists")),
        Some(libc::ENOTDIR) => Some(("ENOTDIR", "not a directory")),
        Some(libc::ENOENT) => Some(("ENOENT", "no such file or directory")),
        Some(libc::EACCES) => Some(("EACCES", "permission denied")),
        Some(libc::EPERM) => Some(("EPERM", "operation not permitted")),
        Some(libc::ENOSPC) => Some(("ENOSPC", "no space left on device")),
        Some(libc::EDQUOT) => Some(("EDQUOT", "disk quota exceeded")),
        Some(libc::EROFS) => Some(("EROFS", "read-only file system")),
        Some(libc::EISDIR) => Some(("EISDIR", "illegal operation on a directory")),
        Some(libc::ENAMETOOLONG) => Some(("ENAMETOOLONG", "name too long")),
        Some(libc::EMFILE) => Some(("EMFILE", "too many open files")),
        _ => None,
    };
    #[cfg(unix)]
    let (code, description) = known.unwrap_or(match error.kind() {
        std::io::ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
        std::io::ErrorKind::PermissionDenied => ("EPERM", "operation not permitted"),
        std::io::ErrorKind::AlreadyExists => ("EEXIST", "file already exists"),
        _ => ("EIO", "i/o error"),
    });
    #[cfg(not(unix))]
    let (code, description) = match error.kind() {
        std::io::ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
        std::io::ErrorKind::PermissionDenied => ("EPERM", "operation not permitted"),
        std::io::ErrorKind::AlreadyExists => ("EEXIST", "file already exists"),
        _ => ("EIO", "i/o error"),
    };
    format!("{code}: {description}, {syscall} '{}'", path.display())
}

/// `FileRetention.cleanup` over files matching `pattern`.
pub fn retention_cleanup(files: &[PathBuf], retention: Duration) {
    let Some(cutoff) = std::time::SystemTime::now().checked_sub(retention) else {
        return;
    };
    for file in files {
        let Ok(meta) = std::fs::metadata(file) else {
            continue;
        };
        let Ok(mtime) = meta.modified() else { continue };
        if mtime >= cutoff {
            continue;
        }
        let _ = std::fs::remove_file(file);
    }
}

/// Hourly cleanup body: delete `tool_[0-9a-f]{12}*` files older than 7 days.
pub fn cleanup(data: &Path) {
    let dir = directory(data);
    let re = regex::Regex::new(r"^tool_[0-9a-f]{12}").expect("constant regex");
    let files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| re.is_match(&e.file_name().to_string_lossy()))
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();
    retention_cleanup(&files, RETENTION);
}

/// Spawn the hourly cleanup loop (runs immediately, then every hour).
pub fn spawn_cleanup(data: PathBuf) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let dir = data.clone();
            let _ = tokio::task::spawn_blocking(move || cleanup(&dir)).await;
            tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::meta;

    fn text(t: &str) -> ToolContent {
        ToolContent::Text {
            text: t.to_string(),
        }
    }

    fn marker(result: &ToolResult) -> String {
        match result.content.last() {
            Some(ToolContent::Text { text }) => text.clone(),
            other => panic!("no marker: {other:?}"),
        }
    }

    fn path_of(result: &ToolResult) -> String {
        result
            .metadata
            .as_ref()
            .unwrap()
            .get("outputPath")
            .unwrap()
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn writes_oversized_text_and_keeps_both_ends() {
        let dir = tempfile::tempdir().unwrap();
        let output = serde_json::json!({ "items": [1, 2, 3] });
        let input = ToolResult {
            output: Some(output.clone()),
            ..ToolResult::text("one\ntwo\nthree\nfour")
        };
        let result = truncate(input, 2, 1_000, dir.path());
        assert_eq!(result.output, Some(output));
        let path = path_of(&result);
        assert_eq!(
            result.metadata.as_ref().unwrap().get("truncated"),
            Some(&Value::Bool(true))
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "one\ntwo\nthree\nfour"
        );
        assert_eq!(
            result.content,
            vec![text(&format!(
                "one\n\n[lines 2-3 of 4 cut (10 bytes); full output saved to {path}]\n\nfour"
            ))]
        );
    }

    #[test]
    fn keeps_the_preview_when_the_full_output_cannot_be_saved() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(DIRECTORY), "not a directory").unwrap();
        let result = truncate(ToolResult::text("one\ntwo\nthree"), 2, 1_000, dir.path());
        assert_eq!(
            result.metadata,
            Some(meta(vec![("truncated", Value::Bool(true))]))
        );
        let expected = format!(
            "one\n\n[line 2 of 3 cut (4 bytes); full output could not be saved: EEXIST: file already exists, mkdir '{}']\n\nthree",
            dir.path().join(DIRECTORY).display()
        );
        assert_eq!(result.content, vec![text(&expected)]);
    }

    #[test]
    fn cuts_inside_a_single_line_and_keeps_both_ends() {
        let dir = tempfile::tempdir().unwrap();
        let line = serde_json::json!({ "items": (0..50).collect::<Vec<_>>() }).to_string();
        let result = truncate(ToolResult::text(line.clone()), 100, 40, dir.path());
        assert_eq!(result.content.len(), 1);
        let body = marker(&result);
        assert!(body.starts_with(&line[..20]), "body={body}");
        assert!(body.ends_with(&line[line.len() - 20..]), "body={body}");
        assert!(body.contains("[part of line 1 of 1 cut ("), "body={body}");
    }

    #[test]
    fn never_splits_a_multibyte_utf8_character() {
        let dir = tempfile::tempdir().unwrap();
        let input = format!("a{}z", "✓".repeat(20));
        let result = truncate(ToolResult::text(input), 100, 14, dir.path());
        let body = marker(&result);
        assert!(body.contains("cut ("), "body={body}");
        let bytes = "ab✓".as_bytes();
        assert_eq!(split_character(bytes, 3, false), Some((2, Some(5))));
        assert_eq!(split_character(bytes, 2, false), None);
    }

    #[test]
    fn formats_sizes_like_upstream() {
        assert_eq!(format_size(1), "1 byte");
        assert_eq!(format_size(42), "42 bytes");
        assert_eq!(format_size(1024), "1 KB");
        assert_eq!(format_size(50 * 1024), "50 KB");
        assert_eq!(format_size(2 * 1024 * 1024), "2.0 MB");
    }

    #[test]
    fn preserves_mixed_content_ordering_with_first_text_slot() {
        let dir = tempfile::tempdir().unwrap();
        let file = ToolContent::File {
            uri: "file:///image.png".into(),
            mime: "image/png".into(),
            name: None,
        };
        let input = ToolResult {
            output: None,
            content: vec![text("before"), file.clone(), text("middle\nafter")],
            metadata: None,
        };
        let result = truncate(input, 2, 1_000, dir.path());
        assert_eq!(result.content.len(), 2);
        assert_eq!(result.content[1], file);
        let ToolContent::Text { text: merged } = &result.content[0] else {
            panic!("expected merged text");
        };
        assert!(merged.starts_with("before\n\n[line 2 of 3 cut (7 bytes); full output saved to "));
        assert!(merged.ends_with("\n\nafter"));
    }

    #[test]
    fn skips_results_that_report_a_truncation_state() {
        let dir = tempfile::tempdir().unwrap();
        for state in [true, false] {
            let input = ToolResult::text("one\ntwo").with_metadata(meta(vec![
                ("truncated", Value::Bool(state)),
                ("source", Value::String("tool".into())),
            ]));
            assert_eq!(truncate(input.clone(), 2_000, 51_200, dir.path()), input);
        }
    }

    #[test]
    fn marks_results_that_fit_without_changing_their_content() {
        let dir = tempfile::tempdir().unwrap();
        let result = truncate(ToolResult::text("small"), MAX_LINES, MAX_BYTES, dir.path());
        assert_eq!(
            result.metadata,
            Some(meta(vec![("truncated", Value::Bool(false))]))
        );
        assert_eq!(result.content, vec![text("small")]);
    }

    #[test]
    fn does_not_count_a_trailing_newline_as_another_line() {
        let dir = tempfile::tempdir().unwrap();
        let result = truncate(ToolResult::text("one\ntwo\n"), 2, 1_000, dir.path());
        assert_eq!(
            result.metadata,
            Some(meta(vec![("truncated", Value::Bool(false))]))
        );
        assert_eq!(result.content, vec![text("one\ntwo\n")]);
    }

    #[test]
    fn cleanup_removes_old_files() {
        let dir = tempfile::tempdir().unwrap();
        let out = directory(dir.path());
        std::fs::create_dir_all(&out).unwrap();
        let old = out.join("tool_0123456789abXYZ");
        let other = out.join("keep.txt");
        std::fs::write(&old, "x").unwrap();
        std::fs::write(&other, "x").unwrap();
        let past = std::time::SystemTime::now() - Duration::from_secs(8 * 24 * 3600);
        std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(past)
            .unwrap();
        std::fs::File::options()
            .write(true)
            .open(&other)
            .unwrap()
            .set_modified(past)
            .unwrap();
        cleanup(dir.path());
        assert!(!old.exists());
        assert!(other.exists());
    }
}
