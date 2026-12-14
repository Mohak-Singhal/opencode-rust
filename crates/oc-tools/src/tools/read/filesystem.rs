//! Filesystem reads (`read-filesystem.ts`): line paging of text files, directory
//! listings, and the in-memory `VirtualFiles` a `skill://` read sees.

use std::path::Path;

use super::{
    FIRST_CHUNK, ListType, MAX_LINE_LENGTH, MAX_LINE_SUFFIX, MAX_MEDIA_INGEST_BYTES,
    MAX_READ_BYTES, MAX_READ_LINES, MAX_SCAN_CHUNK, MEDIA_MIMES, Page, ReadError, ReadOutput,
};
use crate::util::js;

/// `clampLine`: the cut never splits a surrogate pair (#62575), since `utf16_prefix` keeps whole characters.
fn clamp_line(line: &str) -> String {
    if js::utf16_len(line) > MAX_LINE_LENGTH {
        format!(
            "{}{MAX_LINE_SUFFIX}",
            js::utf16_prefix(line, MAX_LINE_LENGTH)
        )
    } else {
        line.to_string()
    }
}

/// `new TextDecoder().decode(bytes)`: lossy, strips one leading BOM.
fn text_decode(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.strip_prefix('\u{FEFF}')
        .map(String::from)
        .unwrap_or_else(|| text.into_owned())
}

fn nth_newline(bytes: &[u8], count: usize) -> Option<usize> {
    let mut found = 0;
    for (index, &byte) in bytes.iter().enumerate() {
        if byte != b'\n' {
            continue;
        }
        found += 1;
        if found == count {
            return Some(index + 1);
        }
    }
    None
}

/// `textOffset(tree, newline)`: the byte after the `newline`-th newline, or the end.
fn text_offset(bytes: &[u8], newline: usize) -> usize {
    if newline == 0 {
        0
    } else {
        nth_newline(bytes, newline).unwrap_or(bytes.len())
    }
}

/// A trailing newline ends the last line instead of starting an empty one.
fn line_count(newlines: usize, last: Option<u8>) -> usize {
    newlines + usize::from(!(last.is_none() || last == Some(b'\n')))
}

struct PageResult {
    entries: Vec<String>,
    offset: usize,
    next: Option<usize>,
    consumed: usize,
}

fn text_page(bytes: &[u8], eof: bool, page: Page) -> Option<PageResult> {
    let offset = page.start().max(1) as usize;
    let limit = page.lines();
    let decoded = text_decode(bytes);
    let split: Vec<&str> = decoded.split('\n').collect();
    let complete: &[&str] = if eof {
        if split.last() == Some(&"") {
            &split[..split.len() - 1]
        } else {
            &split[..]
        }
    } else {
        &split[..split.len() - 1]
    };
    let available: Vec<&str> = complete
        .iter()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();

    let mut entries: Vec<String> = Vec::new();
    let mut size = 0usize;
    // An offset past the end returns the file's last lines that fit, ending at the last line.
    if eof && offset > available.len().max(1) {
        let from = available.len().saturating_sub(page.tail());
        for value in available[from..].iter().rev() {
            let text = clamp_line(value);
            size += text.len() + usize::from(!entries.is_empty());
            if size > MAX_READ_BYTES {
                break;
            }
            entries.insert(0, text);
        }
        let offset = available.len() - entries.len() + 1;
        return Some(PageResult {
            entries,
            offset,
            next: None,
            consumed: bytes.len(),
        });
    }
    let mut next: Option<usize> = None;
    for (index, value) in available.iter().enumerate().skip(offset - 1) {
        let line = index + 1;
        if entries.len() >= limit || size >= MAX_READ_BYTES {
            next = Some(line);
            break;
        }
        let text = clamp_line(value);
        let line_size = text.len() + usize::from(!entries.is_empty());
        if size + line_size > MAX_READ_BYTES {
            next = Some(line);
            break;
        }
        entries.push(text);
        size += line_size;
    }
    if next.is_none()
        && entries.len() >= limit
        && (!eof || offset - 1 + entries.len() < available.len())
    {
        next = Some(offset + entries.len());
    }
    if !eof && next.is_none() {
        return None;
    }
    let consumed_lines = match next {
        None => available.len(),
        Some(n) => n - 1,
    };
    let consumed = if consumed_lines == 0 {
        0
    } else {
        nth_newline(bytes, consumed_lines).unwrap_or(bytes.len())
    };
    Some(PageResult {
        entries,
        offset,
        next,
        consumed,
    })
}

fn make_text_page(
    resource: &str,
    result: PageResult,
    binary: bool,
) -> Result<ReadOutput, ReadError> {
    if binary {
        return Err(ReadError::Binary {
            resource: resource.to_string(),
        });
    }
    Ok(ReadOutput::Text {
        content: result.entries.join("\n"),
        offset: result.offset,
        line_count: result.entries.len(),
        next: result.next,
    })
}

fn io_error(error: std::io::Error) -> ReadError {
    if error.kind() == std::io::ErrorKind::NotFound {
        ReadError::NotFound
    } else {
        ReadError::Failed(error.to_string())
    }
}

/// Directory listing entries (lstat types, `other` dropped).
pub fn list_dir(path: &Path) -> Result<Vec<(String, ListType)>, ReadError> {
    let entries = std::fs::read_dir(path).map_err(io_error)?;
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let kind = if kind.is_symlink() {
            ListType::Symlink
        } else if kind.is_dir() {
            ListType::Directory
        } else if kind.is_file() {
            ListType::File
        } else {
            continue;
        };
        out.push((entry.file_name().to_string_lossy().into_owned(), kind));
    }
    Ok(out)
}

/// `list(items, page, sep)`: directories end in `sep` (`path.sep`, or `/` for `skill://` files).
fn list(items: Vec<(String, ListType)>, page: Page, sep: char) -> ReadOutput {
    let offset = page.start().max(1) as usize;
    let limit = page.lines();
    let mut visible: Vec<(String, bool)> = items
        .into_iter()
        .map(|(name, kind)| {
            let directory = kind == ListType::Directory;
            (
                if directory {
                    format!("{name}{sep}")
                } else {
                    name
                },
                directory,
            )
        })
        .collect();
    visible.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| js::locale_compare(&a.0, &b.0)));
    let start = (offset - 1).min(visible.len());
    let end = (offset - 1 + limit).min(visible.len());
    let entries: Vec<String> = visible[start..end]
        .iter()
        .map(|(name, _)| name.clone())
        .collect();
    let next = (offset - 1 + entries.len() < visible.len()).then_some(offset + entries.len());
    ReadOutput::Directory { entries, next }
}

pub(super) fn file_uri(path: &Path) -> String {
    url::Url::from_file_path(path)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| format!("file://{}", path.to_string_lossy()))
}

fn read_range(file: &mut impl std::io::Read, length: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut buffer = Vec::with_capacity(length);
    file.take(length as u64).read_to_end(&mut buffer)?;
    Ok(buffer)
}

/// How a read file names itself in [`ReadOutput::Media`]: its `uri` and `name`.
pub(super) struct FileName {
    pub(super) uri: String,
    pub(super) name: String,
}

/// `ReadToolFileSystem.read`.
pub fn read(path: &Path, resource: &str, page: Page) -> Result<ReadOutput, ReadError> {
    let metadata = std::fs::metadata(path).map_err(io_error)?;
    if metadata.is_dir() {
        if page.offset.is_some_and(|o| o < 0) {
            return Err(ReadError::DirectoryOffset {
                resource: resource.to_string(),
            });
        }
        return Ok(list(list_dir(path)?, page, std::path::MAIN_SEPARATOR));
    }
    if !metadata.is_file() {
        return Err(ReadError::PathKind {
            resource: resource.to_string(),
            expected: "a file or directory",
        });
    }
    let file = std::fs::File::open(path).map_err(io_error)?;
    let name = FileName {
        uri: file_uri(path),
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    let mut file = file;
    read_file(
        |length| read_range(&mut file, length),
        metadata.len(),
        || std::fs::read(path).map_err(io_error),
        name,
        resource,
        page,
    )
}

/// The file half of `ReadToolFileSystem.read`: `range(length)` reads the next `length` bytes of the file in order
/// and `size` is its length.
pub(super) fn read_file(
    mut range: impl FnMut(usize) -> std::io::Result<Vec<u8>>,
    size: u64,
    whole: impl FnOnce() -> Result<Vec<u8>, ReadError>,
    name: FileName,
    resource: &str,
    page: Page,
) -> Result<ReadOutput, ReadError> {
    let first = range(FIRST_CHUNK).map_err(io_error)?;
    if let Some(media) =
        crate::mime::detect_media(&first).filter(|media| {
            MEDIA_MIMES.contains(media) || crate::mime_inline::is_audio_video(media)
        })
    {
        if size > MAX_MEDIA_INGEST_BYTES {
            return Err(ReadError::MediaLimit {
                resource: resource.to_string(),
            });
        }
        return Ok(ReadOutput::Media {
            uri: name.uri,
            mime: media.to_string(),
            name: name.name,
            bytes: whole()?,
        });
    }
    let paged = size as usize > MAX_READ_BYTES || page.offset.is_some() || page.limit.is_some();
    if !paged {
        if first.contains(&0) {
            return Err(ReadError::Binary {
                resource: resource.to_string(),
            });
        }
        // Small files are whole unless they exceed the default line or byte limit (#63810); a final separator ends
        // the last physical line and stays in the content.
        let decoded = text_decode(&first);
        let lines: Vec<&str> = decoded.split('\n').collect();
        let count = if lines.last() == Some(&"") {
            lines.len() - 1
        } else {
            lines.len()
        };
        if count <= MAX_READ_LINES {
            let content = lines
                .into_iter()
                .map(clamp_line)
                .collect::<Vec<_>>()
                .join("\n");
            if content.len() <= MAX_READ_BYTES {
                return Ok(ReadOutput::Text {
                    content,
                    offset: 1,
                    line_count: count,
                    next: None,
                });
            }
        }
    }
    if first.len() as u64 >= size {
        return complete_page(resource, &first, page);
    }

    let offset = page.start();
    let limit = page.lines();
    let mut chunk = first.len();
    let mut bytes = first;
    let mut newlines = bytes.iter().filter(|&&b| b == b'\n').count();
    let mut ended = false;
    loop {
        let eof = ended || bytes.len() as u64 >= size;
        let total = line_count(newlines, bytes.last().copied());
        if eof && offset > total as i64 {
            let skipped = total.saturating_sub(page.tail());
            // Decode from the newline ending the last skipped line, so a byte order mark starting the tail stays
            // content. That empty first line is never in the tail.
            let start = text_offset(&bytes, skipped).saturating_sub(1);
            let Some(tail) = text_page(&bytes[start..], true, page) else {
                return Err(ReadError::Failed(
                    "Read page did not settle for a complete file".into(),
                ));
            };
            let tail = PageResult {
                offset: skipped.saturating_sub(1) + tail.offset,
                ..tail
            };
            return make_text_page(resource, tail, bytes.contains(&0));
        }
        if eof || (offset > 0 && newlines as i64 >= offset - 1) {
            // A negative offset only resolves at EOF, counting back from the last line.
            let from = if offset < 0 {
                (total as i64 + offset + 1).max(1) as usize
            } else {
                offset as usize
            };
            let start = text_offset(&bytes, from - 1);
            // Decode only the requested lines plus one byte, enough to tell whether more follow.
            let end = bytes.len().min(text_offset(&bytes, from - 1 + limit) + 1);
            let eof_page = eof && end == bytes.len();
            if let Some(result) = text_page(
                &bytes[start..end],
                eof_page,
                Page {
                    offset: None,
                    limit: Some(limit),
                },
            ) {
                let translated = PageResult {
                    next: result.next.map(|n| from + n - 1),
                    offset: from,
                    consumed: start + result.consumed,
                    entries: result.entries,
                };
                let binary = bytes[..translated.consumed.min(bytes.len())].contains(&0);
                return make_text_page(resource, translated, binary);
            }
        }
        // Grow only while skipping lines; keep page reads (including an unfinished selected line) small.
        let length = if offset > 0 && newlines as i64 >= offset - 1 {
            FIRST_CHUNK
        } else {
            FIRST_CHUNK.max((chunk * 4).min(MAX_SCAN_CHUNK))
        };
        let next = range(length.min(size.saturating_sub(bytes.len() as u64) as usize))
            .map_err(io_error)?;
        if next.is_empty() {
            ended = true;
            continue;
        }
        chunk = next.len();
        newlines += next.iter().filter(|&&b| b == b'\n').count();
        bytes.extend_from_slice(&next);
    }
}

/// `completePage`: a file whose first chunk holds all of it.
fn complete_page(resource: &str, bytes: &[u8], page: Page) -> Result<ReadOutput, ReadError> {
    let total = line_count(
        bytes.iter().filter(|&&b| b == b'\n').count(),
        bytes.last().copied(),
    );
    let page = match page.offset {
        Some(offset) if offset < 0 => Page {
            offset: Some((total as i64 + offset + 1).max(1)),
            ..page
        },
        _ => page,
    };
    let Some(result) = text_page(bytes, true, page) else {
        return Err(ReadError::Failed(
            "Read page did not settle for a complete file".into(),
        ));
    };
    let binary = bytes[..result.consumed.min(bytes.len())].contains(&0);
    make_text_page(resource, result, binary)
}

/// The in-memory files a `skill://` read sees (upstream writes them to a memory driver): `SKILL.md` and the
/// skill's virtual files, by path from the skill's root.
pub struct VirtualFiles {
    files: Vec<(String, Vec<u8>)>,
}

impl VirtualFiles {
    pub fn new(content: &str, extra: &[(String, String)]) -> Self {
        let mut files = vec![("SKILL.md".to_string(), content.as_bytes().to_vec())];
        for (rel, text) in extra {
            match files.iter_mut().find(|(p, _)| p == rel) {
                Some(slot) => slot.1 = text.as_bytes().to_vec(),
                None => files.push((rel.clone(), text.as_bytes().to_vec())),
            }
        }
        VirtualFiles { files }
    }

    pub fn with_file(
        content: &str,
        extra: &[(String, String)],
        file: &str,
        bytes: Vec<u8>,
    ) -> Self {
        let mut files = Self::new(content, extra);
        match files.files.iter_mut().find(|(path, _)| path == file) {
            Some(slot) => slot.1 = bytes,
            None => files.files.push((file.to_string(), bytes)),
        }
        files
    }

    /// The directory `dir` ("" for the root): its children, or `None` when no file lies under it.
    fn list(&self, dir: &str) -> Option<Vec<(String, ListType)>> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let mut out: Vec<(String, ListType)> = Vec::new();
        let mut found = dir.is_empty();
        for (path, _) in &self.files {
            let Some(rest) = path.strip_prefix(&prefix) else {
                continue;
            };
            found = true;
            let (name, kind) = match rest.split_once('/') {
                Some((name, _)) => (name, ListType::Directory),
                None => (rest, ListType::File),
            };
            if !out.iter().any(|(n, _)| n == name) {
                out.push((name.to_string(), kind));
            }
        }
        found.then_some(out)
    }

    /// `ReadToolFileSystem.read` over the memory driver; `target` is `/` or `/<path>`.
    pub fn read(&self, target: &str, resource: &str, page: Page) -> Result<ReadOutput, ReadError> {
        let rel = target.trim_start_matches('/');
        if let Some((_, bytes)) = self.files.iter().find(|(p, _)| p == rel) {
            let base = rel.rsplit('/').next().unwrap_or(rel);
            let name = FileName {
                uri: resource.to_string(),
                name: base.to_string(),
            };
            let whole = bytes.clone();
            let mut reader = std::io::Cursor::new(bytes.as_slice());
            return read_file(
                |length| read_range(&mut reader, length),
                bytes.len() as u64,
                move || Ok(whole),
                name,
                resource,
                page,
            );
        }
        let Some(items) = self.list(rel) else {
            return Err(ReadError::NotFound);
        };
        if page.offset.is_some_and(|o| o < 0) {
            return Err(ReadError::DirectoryOffset {
                resource: resource.to_string(),
            });
        }
        Ok(list(items, page, '/'))
    }
}
