//! Reading captured output files: byte-cursor pages split at UTF-8 boundaries, line counts, and
//! daemon-run captures.

use std::path::{Path, PathBuf};

use crate::shell::daemon::Run;
use crate::shell::result::{Tail, capture_start, capture_tail_of};

/// One page of output from `bytes`, the file's bytes from `offset` (up to three bytes before the cursor `start`) to at
/// most three bytes past `start + limit`: the decoded page and the cursor after it.
pub(super) fn output_page(
    bytes: &[u8],
    offset: u64,
    start: u64,
    limit: u64,
    running: bool,
) -> (String, u64) {
    let from = ((start - offset) as usize).min(bytes.len());
    let to = bytes
        .len()
        .min(from.saturating_add(limit.min(usize::MAX as u64) as usize));
    let first = split_character(bytes, from, running)
        .and_then(|split| split.end)
        .unwrap_or(from);
    let last = split_character(bytes, to, running);
    // Keep the usual limit unless even the first complete character would not fit.
    let end = match last {
        Some(Split {
            start,
            end: Some(end),
        }) if start == first => end,
        Some(split) => split.start,
        None => to,
    };
    let output = if end > first {
        String::from_utf8_lossy(&bytes[first..end]).into_owned()
    } else {
        String::new()
    };
    (output, offset + first.max(end) as u64)
}

/// A UTF-8 character crossing a byte offset: where it starts, and where it ends (none for a valid prefix at a live
/// end of output).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Split {
    start: usize,
    end: Option<usize>,
}

/// `splitCharacter`: the character crossing `cut`, if a well-formed one does.
fn split_character(bytes: &[u8], cut: usize, running: bool) -> Option<Split> {
    for start in (cut.saturating_sub(3)..cut).rev() {
        let lead = bytes[start];
        if lead & 0xc0 == 0x80 {
            continue;
        }
        if !(0xc2..=0xf4).contains(&lead) {
            return None;
        }
        let end = start
            + if lead < 0xe0 {
                2
            } else if lead < 0xf0 {
                3
            } else {
                4
            };
        if end <= cut {
            return None;
        }
        if end <= bytes.len() {
            return std::str::from_utf8(&bytes[start..end])
                .is_ok()
                .then_some(Split {
                    start,
                    end: Some(end),
                });
        }
        // A valid prefix of a character: what a streaming decoder holds back without a replacement.
        let prefix = &bytes[start..];
        let valid = match std::str::from_utf8(prefix) {
            Ok(_) => true,
            Err(error) => error.valid_up_to() == 0 && error.error_len().is_none(),
        };
        return (running && valid).then_some(Split { start, end: None });
    }
    None
}

/// `path.resolve(directory, cwd)`: lexical, no symlinks resolved.
pub(super) fn resolve(directory: &str, cwd: &str) -> String {
    let joined = Path::new(directory).join(cwd);
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::ParentDir => {
                if out.parent().is_some() {
                    out.pop();
                }
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out.to_string_lossy().into_owned()
}

pub(super) fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// `countNewlines`: only for a command whose exit report is missing (still running, or lost with the daemon). Gives
/// up on files over [`crate::shell::daemon::COUNT_NEWLINES_LIMIT`].
fn count_newlines(path: &Path, size: u64) -> Option<u64> {
    if size == 0 {
        return Some(0);
    }
    if size > crate::shell::daemon::COUNT_NEWLINES_LIMIT {
        return None;
    }
    let bytes = read_range(path, 0, size).unwrap_or_default();
    Some(bytes.iter().filter(|b| **b == b'\n').count() as u64)
}

/// `lineStartsOf`: where the last two lines start, read back from the end; a start further back than the scan limit
/// is unknown.
fn line_starts_of(path: &Path, size: u64) -> [Option<u64>; 2] {
    let mut starts: Vec<u64> = Vec::new();
    let mut end = size;
    let floor = size.saturating_sub(crate::shell::result::LINE_START_SCAN_LIMIT);
    while end > floor && starts.len() < 2 {
        let from = floor.max(end.saturating_sub(65536));
        let chunk = read_range(path, from, end - from).unwrap_or_default();
        for index in (0..chunk.len()).rev() {
            if starts.len() >= 2 {
                break;
            }
            if chunk[index] == b'\n' {
                starts.push(from + index as u64 + 1);
            }
        }
        if chunk.is_empty() {
            break;
        }
        end = from;
    }
    let unknown = if floor > 0 { None } else { Some(0) };
    [
        starts.get(1).copied().or(unknown),
        starts.first().copied().or(unknown),
    ]
}

/// The bounded tail of a daemon command's file: the daemon's line count when it reported one, the file's size, and
/// why it was killed when nothing of its own tells.
pub(super) fn daemon_capture(
    run: &Run,
    file: &str,
    max_lines: usize,
    max_bytes: usize,
) -> crate::shell::result::Capture {
    let path = Path::new(file);
    let size = file_size(path);
    let before = capture_start(size, max_bytes).saturating_sub(1);
    let window = read_range(path, before, size - before).unwrap_or_default();
    let newlines = run.output_lines().or_else(|| count_newlines(path, size));
    let start = capture_start(size, max_bytes);
    let partial = start > 0 && window.first() != Some(&b'\n');
    // Only a single cut-off line needs the line starts.
    let page = &window[1.min(window.len())..];
    let newlines_in_page = page.iter().filter(|b| **b == b'\n').count();
    let single = newlines_in_page == 0 || (newlines_in_page == 1 && page.ends_with(b"\n"));
    let line_starts = if partial && single {
        line_starts_of(path, size)
    } else {
        [None, None]
    };
    let tail = Tail {
        size,
        newlines,
        line_starts,
        stopped_early: run.output_error(),
    };
    let mut capture = capture_tail_of(&window, &tail, max_lines, max_bytes, file);
    capture.killed = run.killed();
    capture
}

pub(super) fn read_range(path: &Path, start: u64, length: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut buffer = Vec::with_capacity(length as usize);
    file.take(length).read_to_end(&mut buffer)?;
    Ok(buffer)
}

/// shell-daemon.test.ts (2.3.1, #63984): pages keep UTF-8 characters whole on both edges.
#[cfg(test)]
mod page_tests {
    use super::output_page;

    /// `shell.output(id, {cursor, limit})` over a file holding `file`.
    fn page(file: &[u8], cursor: u64, limit: u64, running: bool) -> (String, u64) {
        let size = file.len() as u64;
        if cursor >= size {
            return (String::new(), size);
        }
        if limit == 0 {
            return (String::new(), cursor);
        }
        let offset = cursor.saturating_sub(3);
        let end = size.min(cursor + limit + 3);
        output_page(
            &file[offset as usize..end as usize],
            offset,
            cursor,
            limit,
            running,
        )
    }

    #[test]
    fn pages_at_utf8_boundaries_with_byte_cursors() {
        let prefix = "a".repeat(65535);
        for c in ["é", "€", "😀"] {
            let text = format!("{prefix}{c}\u{FEFF}z");
            let bytes = text.as_bytes();
            let (first, cursor) = page(bytes, 0, 65536, true);
            assert_eq!(cursor, prefix.len() as u64);
            let (rest, end) = page(bytes, cursor, 65536, true);
            assert_eq!(format!("{first}{rest}"), text);
            assert_eq!(end, bytes.len() as u64);
            assert_eq!(
                page(bytes, cursor, 1, true),
                (c.to_string(), cursor + c.len() as u64)
            );
            assert_eq!(
                page(bytes, cursor + 1, 65536, true),
                ("\u{FEFF}z".to_string(), bytes.len() as u64)
            );
        }
        assert_eq!(page(&[b'a'; 65537], 65536, 0, true), (String::new(), 65536));
    }

    #[test]
    fn retries_an_incomplete_live_character_and_consumes_malformed_bytes_at_exit() {
        let start = [0xff, 0xf0, 0x9f];
        assert_eq!(page(&start, 0, 65536, true), ("\u{FFFD}".to_string(), 1));
        assert_eq!(page(&start, 1, 1, true), (String::new(), 1));
        let more = [0xff, 0xf0, 0x9f, 0x98, 0x80, 0xe0, 0x80, 0xe2];
        assert_eq!(
            page(&more, 1, 65536, true),
            ("😀\u{FFFD}\u{FFFD}".to_string(), 7)
        );
        assert_eq!(page(&more, 7, 65536, false), ("\u{FFFD}".to_string(), 8));
    }
}
