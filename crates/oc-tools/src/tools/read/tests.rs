//! Unit tests for the `read` tool.
use std::path::{Path, PathBuf};

use super::filesystem::*;
use super::missing::*;
use super::skill_uri::*;
use super::*;

mod more;
mod more2;
mod more3;
fn text(output: &ReadOutput, path: &str, offset: Option<i64>) -> String {
    match &to_model_content(path, offset, output)[0] {
        ToolContent::Text { text } => text.clone(),
        _ => panic!(),
    }
}

/// Writes `content` to `name` in `dir` and reads it like the tool would show it.
fn lines_of(dir: &Path, name: &str, content: impl AsRef<[u8]>, page: Page) -> Vec<String> {
    let file = dir.join(name);
    std::fs::write(&file, content).unwrap();
    let out = read(&file, name, page).unwrap();
    text(&out, name, page.offset)
        .split('\n')
        .map(String::from)
        .collect()
}

fn numbered(lines: &[String], from: usize, to: usize) -> Vec<String> {
    lines[from - 1..to]
        .iter()
        .enumerate()
        .map(|(i, l)| format!("{}: {l}", from + i))
        .collect()
}

/// `${index + 1}`.padEnd(width, fill)
fn padded(count: usize, width: usize, fill: char) -> Vec<String> {
    (1..=count)
        .map(|i| i.to_string())
        .map(|s| format!("{s}{}", fill.to_string().repeat(width - s.len())))
        .collect()
}

fn page(offset: Option<i64>, limit: Option<usize>) -> Page {
    Page { offset, limit }
}

/// A synthetic file of `size` bytes whose reads are recorded: `(page, (offset, length) of every read)`.
fn synthetic(
    size: usize,
    slice: impl Fn(usize, usize) -> Vec<u8>,
    maximum: usize,
    page: Page,
) -> (ReadOutput, Vec<(usize, usize)>) {
    let mut calls = Vec::new();
    let mut position = 0;
    let name = FileName {
        uri: "file:///synthetic.txt".into(),
        name: "synthetic.txt".into(),
    };
    let output = read_file(
        |length| {
            calls.push((position, length));
            let bytes = slice(position, length.min(maximum).min(size - position));
            position += bytes.len();
            Ok(bytes)
        },
        size as u64,
        || unreachable!("no media"),
        name,
        "synthetic.txt",
        page,
    )
    .unwrap();
    (output, calls)
}
