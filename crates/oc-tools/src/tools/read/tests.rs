//! Unit tests for the `read` tool.

use std::path::{Path, PathBuf};

use super::filesystem::*;
use super::missing::*;
use super::skill_uri::*;
use super::*;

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

#[test]
fn small_file_unpaged() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.txt");
    std::fs::write(&file, "one\ntwo\r\nthree\n").unwrap();
    let out = read(&file, "a.txt", Page::default()).unwrap();
    assert_eq!(
        text(&out, "a.txt", None),
        "Read file a.txt, lines 1-3\n1: one\n2: two\r\n3: three"
    );
    std::fs::write(&file, "").unwrap();
    let out = read(&file, "a.txt", Page::default()).unwrap();
    assert_eq!(text(&out, "a.txt", None), "Read file a.txt, 0 lines");
}

#[test]
fn paged_reading() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.txt");
    let body: String = (1..=10).map(|i| format!("line{i}\r\n")).collect();
    std::fs::write(&file, &body).unwrap();
    let out = read(&file, "a.txt", page(Some(3), Some(2))).unwrap();
    assert_eq!(
        text(&out, "a.txt", Some(3)),
        "Read file a.txt, lines 3-4\n3: line3\n4: line4\n[Output truncated. Continue reading with offset: 5]"
    );
    let out = read(&file, "a.txt", page(Some(9), None)).unwrap();
    assert_eq!(
        text(&out, "a.txt", Some(9)),
        "Read file a.txt, lines 9-10\n9: line9\n10: line10"
    );
    let out = read(&file, "a.txt", page(Some(10), Some(1))).unwrap();
    assert!(matches!(out, ReadOutput::Text { next: None, .. }));
}

#[test]
fn large_file_paging_across_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("big.txt");
    let body: String = (1..=60_000).map(|i| format!("row {i}\n")).collect();
    std::fs::write(&file, &body).unwrap();
    let out = read(&file, "big.txt", Page::default()).unwrap();
    let ReadOutput::Text {
        next,
        line_count,
        offset,
        ..
    } = &out
    else {
        panic!()
    };
    assert_eq!((*offset, *line_count, *next), (1, 2000, Some(2001)));
    let out = read(&file, "big.txt", page(Some(59_999), None)).unwrap();
    assert_eq!(
        text(&out, "big.txt", Some(59_999)),
        "Read file big.txt, lines 59999-60000\n59999: row 59999\n60000: row 60000"
    );
    let out = read(&file, "big.txt", page(Some(70_000), Some(2))).unwrap();
    assert_eq!(
        text(&out, "big.txt", Some(70_000)),
        "Read file big.txt, lines 59999-60000 (offset 70000 is past the end; the file has 60000 lines)\n59999: row 59999\n60000: row 60000"
    );
}

/// tool-read-filesystem.test.ts "returns the last lines when the offset is past the end" (#62147).
#[test]
fn past_end_returns_the_last_lines() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    assert_eq!(
        lines_of(
            d,
            "short.txt",
            "one\ntwo\nthree\nfour\nfive\n",
            page(Some(9), Some(2))
        ),
        [
            "Read file short.txt, lines 4-5 (offset 9 is past the end; the file has 5 lines)",
            "4: four",
            "5: five"
        ]
    );
    assert_eq!(
        lines_of(d, "empty.txt", "", page(Some(5), None)),
        ["Read file empty.txt, 0 lines (offset 5 is past the end; the file has 0 lines)"]
    );
    // The 50 KB cap keeps the last 51 of 100 tail lines, still ending at the last line.
    let long = padded(1_800, 1_000, 'x');
    let tail = lines_of(
        d,
        "long.txt",
        long.join("\n"),
        page(Some(2_000), Some(2_000)),
    );
    assert_eq!(
            [tail[0].clone(), tail.last().unwrap().clone()],
            [
                "Read file long.txt, lines 1750-1800 (offset 2000 is past the end; the file has 1800 lines)".to_string(),
                format!("1800: {}", long.last().unwrap()),
            ]
        );
}

/// "returns the last lines of a file larger than the first chunk when the offset is past the end".
#[test]
fn past_end_of_a_file_larger_than_the_first_chunk() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let lines = padded(3_000, 100, 'x');
    let expected = |from: usize| numbered(&lines, from, 3_000);
    let with = |header: &str, from: usize| [vec![header.to_string()], expected(from)].concat();
    assert_eq!(
        lines_of(
            d,
            "lf.txt",
            lines.join("\n") + "\n",
            page(Some(5_000), None)
        ),
        with(
            "Read file lf.txt, lines 2901-3000 (offset 5000 is past the end; the file has 3000 lines)",
            2_901
        )
    );
    assert_eq!(
        lines_of(
            d,
            "unterminated.txt",
            lines.join("\n"),
            page(Some(3_001), None)
        ),
        with(
            "Read file unterminated.txt, lines 2901-3000 (offset 3001 is past the end; the file has 3000 lines)",
            2_901
        )
    );
    assert_eq!(
        lines_of(
            d,
            "crlf.txt",
            lines.join("\r\n") + "\r\n",
            page(Some(3_001), Some(5))
        ),
        with(
            "Read file crlf.txt, lines 2996-3000 (offset 3001 is past the end; the file has 3000 lines)",
            2_996
        )
    );
    assert_eq!(
        lines_of(
            d,
            "crlf-unterminated.txt",
            lines.join("\r\n"),
            page(Some(4_000), Some(1))
        ),
        with(
            "Read file crlf-unterminated.txt, lines 3000-3000 (offset 4000 is past the end; the file has 3000 lines)",
            3_000
        )
    );
    // A mid-file byte order mark is line content, not a decoder signature.
    let marked: Vec<String> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            if i == 2_900 {
                format!("\u{FEFF}{l}")
            } else {
                l.clone()
            }
        })
        .collect();
    assert_eq!(
        lines_of(d, "bom.txt", marked.join("\n"), page(Some(3_001), None))[1],
        format!("2901: \u{FEFF}{}", lines[2_900])
    );

    let huge = lines_of(
        d,
        "huge-last.txt",
        format!("{}\n{}", lines[..10].join("\n"), "z".repeat(300 * 1024)),
        page(Some(12), None),
    );
    let mut want = vec![
        "Read file huge-last.txt, lines 1-11 (offset 12 is past the end; the file has 11 lines)"
            .to_string(),
    ];
    want.extend(numbered(&lines, 1, 10));
    want.push(format!(
        "11: {}... (line truncated to 2000 chars)",
        "z".repeat(2_000)
    ));
    assert_eq!(huge, want);

    // Each clamped line is 2041 bytes, so 25 of them fit in the 50 KB cap.
    let wide = padded(200, 3_000, 'w');
    let capped = lines_of(d, "wide.txt", wide.join("\n") + "\n", page(Some(201), None));
    assert_eq!(
        capped[0],
        "Read file wide.txt, lines 176-200 (offset 201 is past the end; the file has 200 lines)"
    );
    let clipped: Vec<String> = wide[175..]
        .iter()
        .enumerate()
        .map(|(i, l)| {
            format!(
                "{}: {}... (line truncated to 2000 chars)",
                176 + i,
                &l[..2_000]
            )
        })
        .collect();
    assert_eq!(capped[1..], clipped[..]);

    // Matches whole-file reads: a null byte anywhere in the file rejects a past-end read.
    let mut early = lines.join("\n").into_bytes();
    early[10] = 0;
    let file = d.join("early-nul.txt");
    std::fs::write(&file, early).unwrap();
    assert_eq!(
        read(&file, "early-nul.txt", page(Some(3_001), None)).unwrap_err(),
        ReadError::Binary {
            resource: "early-nul.txt".into()
        }
    );
}

/// "starts a negative offset that many lines before the end" (#62147).
#[test]
fn negative_offset_counts_back_from_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let small = "one\ntwo\nthree\nfour\nfive\n";
    assert_eq!(
        lines_of(d, "small.txt", small, page(Some(-3), None)),
        [
            "Read file small.txt, lines 3-5",
            "3: three",
            "4: four",
            "5: five"
        ]
    );
    assert_eq!(
        lines_of(d, "all.txt", small, page(Some(-50), None)),
        [
            "Read file all.txt, lines 1-5",
            "1: one",
            "2: two",
            "3: three",
            "4: four",
            "5: five"
        ]
    );
    assert_eq!(
        lines_of(d, "limited.txt", small, page(Some(-4), Some(2))),
        [
            "Read file limited.txt, lines 2-3",
            "2: two",
            "3: three",
            "[Output truncated. Continue reading with offset: 4]"
        ]
    );
    assert_eq!(
        lines_of(
            d,
            "crlf.txt",
            "one\r\ntwo\r\nthree\r\n",
            page(Some(-2), None)
        ),
        ["Read file crlf.txt, lines 2-3", "2: two", "3: three"]
    );
    assert_eq!(
        lines_of(
            d,
            "unterminated.txt",
            "one\ntwo\nthree",
            page(Some(-1), None)
        ),
        ["Read file unterminated.txt, lines 3-3", "3: three"]
    );
    assert_eq!(
        lines_of(d, "empty.txt", "", page(Some(-5), None)),
        ["Read file empty.txt, 0 lines"]
    );
}

/// "starts a negative offset from the end of a file larger than the first chunk".
#[test]
fn negative_offset_in_a_file_larger_than_the_first_chunk() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let lines = padded(3_000, 100, 'x');
    let with = |header: &str, from: usize, to: usize| {
        [vec![header.to_string()], numbered(&lines, from, to)].concat()
    };
    assert_eq!(
        lines_of(d, "lf.txt", lines.join("\n") + "\n", page(Some(-50), None)),
        with("Read file lf.txt, lines 2951-3000", 2_951, 3_000)
    );
    let mut window = with("Read file window.txt, lines 2951-2960", 2_951, 2_960);
    window.push("[Output truncated. Continue reading with offset: 2961]".into());
    assert_eq!(
        lines_of(
            d,
            "window.txt",
            lines.join("\n") + "\n",
            page(Some(-50), Some(10))
        ),
        window
    );
    assert_eq!(
        lines_of(d, "crlf.txt", lines.join("\r\n"), page(Some(-3), None)),
        with("Read file crlf.txt, lines 2998-3000", 2_998, 3_000)
    );
    // 3000 lines of 101 bytes exceed the 50 KB cap, so reading from line 1 stops after 506 like any read.
    let whole = lines_of(
        d,
        "whole.txt",
        lines.join("\n") + "\n",
        page(Some(-5_000), None),
    );
    assert_eq!(
        [&whole[0], &whole[whole.len() - 2], &whole[whole.len() - 1]],
        [
            "Read file whole.txt, lines 1-506",
            &format!("506: {}", lines[505]),
            "[Output truncated. Continue reading with offset: 507]"
        ]
    );
    let wide = padded(200, 3_000, 'w');
    let clipped = lines_of(
        d,
        "wide.txt",
        wide.join("\n") + "\n",
        page(Some(-100), None),
    );
    assert_eq!(
        [&clipped[0], clipped.last().unwrap()],
        [
            "Read file wide.txt, lines 101-125",
            "[Output truncated. Continue reading with offset: 126]"
        ]
    );
    let huge = lines_of(
        d,
        "huge.txt",
        format!("{}\n{}", lines[..10].join("\n"), "z".repeat(300 * 1024)),
        page(Some(-20), None),
    );
    let mut want = with("Read file huge.txt, lines 1-11", 1, 10);
    want.push(format!(
        "11: {}... (line truncated to 2000 chars)",
        "z".repeat(2_000)
    ));
    assert_eq!(huge, want);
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

/// tool-read-filesystem.test.ts "ReadToolFileSystem scan ranges" (2.4.1, #65611): reads grow while skipping
/// lines, up to 4 MiB, and stay at 256 KiB once the page is reached.
#[test]
fn scan_ranges() {
    let line = format!("{}\n", "x".repeat(127));
    let lines = |offset: usize, length: usize| {
        line.as_bytes()
            .iter()
            .cycle()
            .skip(offset % 128)
            .take(length)
            .copied()
            .collect::<Vec<u8>>()
    };
    for (page, offset, count, next, calls) in [
        (
            Page {
                offset: Some(163_741),
                limit: Some(10),
            },
            163_741,
            10,
            Some(163_751),
            7,
        ),
        (
            Page {
                offset: Some(-100),
                limit: None,
            },
            163_741,
            100,
            None,
            7,
        ),
        (
            Page {
                offset: Some(163_841),
                limit: None,
            },
            163_741,
            100,
            None,
            7,
        ),
        (
            Page {
                offset: Some(1),
                limit: Some(10),
            },
            1,
            10,
            Some(11),
            1,
        ),
    ] {
        let (output, reads) = synthetic(20 * 1024 * 1024, lines, usize::MAX, page);
        let content = vec!["x".repeat(127); count].join("\n");
        assert_eq!(
            output,
            ReadOutput::Text {
                content,
                offset,
                line_count: count,
                next
            },
            "{page:?}"
        );
        assert_eq!(reads.len(), calls, "{page:?}: {reads:?}");
        assert_eq!(reads[0], (0, 256 * 1024));
        assert!(reads.iter().all(|(_, length)| *length <= 4 * 1024 * 1024));
    }

    // Bounds reads to 256 KiB after reaching the requested page.
    let boundary = 1024 * 1024 + 256 * 1024;
    let marked = |offset: usize, length: usize| {
        let mut bytes = vec![b'x'; length];
        if offset < boundary && offset + length >= boundary {
            bytes[boundary - offset - 5..boundary - offset].copy_from_slice(b"\none\n");
        }
        bytes
    };
    let (output, reads) = synthetic(
        boundary + 2 * 256 * 1024 + 5,
        marked,
        usize::MAX,
        Page {
            offset: Some(2),
            limit: Some(2),
        },
    );
    assert_eq!(
        output,
        ReadOutput::Text {
            content: format!(
                "one\n{}... (line truncated to 2000 chars)",
                "x".repeat(2_000)
            ),
            offset: 2,
            line_count: 2,
            next: None
        }
    );
    assert_eq!((reads[0].1, reads[1].1), (256 * 1024, 1024 * 1024));
    assert!(
        reads[2..].iter().all(|(_, length)| *length <= 256 * 1024),
        "{reads:?}"
    );

    // Keeps scan requests at least 256 KiB after a short read.
    let content = format!("{}target\n", "x\n".repeat(4_000)).into_bytes();
    let size = content.len();
    let (output, reads) = synthetic(
        size,
        |offset, length| content[offset..offset + length].to_vec(),
        1_024,
        Page {
            offset: Some(4_001),
            limit: Some(1),
        },
    );
    assert_eq!(
        output,
        ReadOutput::Text {
            content: "target".into(),
            offset: 4_001,
            line_count: 1,
            next: None
        }
    );
    assert!(
        reads
            .iter()
            .all(|(offset, length)| offset + length == size || *length >= 256 * 1024),
        "{reads:?}"
    );
}

/// "reads the end of a file many chunks long" (2.3.0, #63030).
#[test]
fn reads_the_end_of_a_file_many_chunks_long() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    // 60,000 lines of 51 bytes span 12 chunks.
    let lines = padded(60_000, 50, 'x');
    let content = lines.join("\n") + "\n";
    let with = |header: &str, from: usize, to: usize| {
        [vec![header.to_string()], numbered(&lines, from, to)].concat()
    };
    assert_eq!(
        lines_of(d, "negative.txt", &content, page(Some(-5), None)),
        with("Read file negative.txt, lines 59996-60000", 59_996, 60_000)
    );
    assert_eq!(
        lines_of(d, "past.txt", &content, page(Some(70_000), Some(3))),
        with(
            "Read file past.txt, lines 59998-60000 (offset 70000 is past the end; the file has 60000 lines)",
            59_998,
            60_000
        )
    );
    let mut deep = with("Read file deep.txt, lines 45000-45001", 45_000, 45_001);
    deep.push("[Output truncated. Continue reading with offset: 45002]".into());
    assert_eq!(
        lines_of(d, "deep.txt", &content, page(Some(45_000), Some(2))),
        deep
    );
    // Far from the end, a negative offset still reads from the line it counts back to.
    let mut far = with("Read file far.txt, lines 50001-50003", 50_001, 50_003);
    far.push("[Output truncated. Continue reading with offset: 50004]".into());
    assert_eq!(
        lines_of(d, "far.txt", &content, page(Some(-10_000), Some(3))),
        far
    );

    // A null byte in an earlier scanned chunk still marks the file as binary.
    let mut early = content.into_bytes();
    early[10] = 0;
    let file = d.join("early-nul.txt");
    std::fs::write(&file, &early).unwrap();
    assert!(matches!(
        read(&file, "early-nul.txt", page(Some(-5), None)),
        Err(ReadError::Binary { .. })
    ));
    assert!(matches!(
        read(&file, "early-nul.txt", page(Some(70_000), None)),
        Err(ReadError::Binary { .. })
    ));
}

/// "ignores a NUL after a chunked page but rejects it for a past-end offset" (2.3.0, #63030).
#[test]
fn ignores_a_nul_after_a_chunked_page_but_rejects_it_for_a_past_end_offset() {
    let dir = tempfile::tempdir().unwrap();
    // Upstream names it `nul.txt`, but Windows (before 11) maps any `NUL.*` name to its null device, which takes
    // the writes and fails the read (`Incorrect function`).
    let file = dir.path().join("late-nul.txt");
    std::fs::write(
        &file,
        format!("{}\nselected\n\0\ntail", "x".repeat(256 * 1024)),
    )
    .unwrap();
    for offset in [2, -3] {
        let other = read(&file, "late-nul.txt", page(Some(offset), Some(1))).unwrap();
        assert_eq!(
            other,
            ReadOutput::Text {
                content: "selected".into(),
                offset: 2,
                line_count: 1,
                next: Some(3)
            }
        );
    }
    assert!(matches!(
        read(&file, "late-nul.txt", page(Some(5), Some(1))),
        Err(ReadError::Binary { .. })
    ));
}

/// "keeps a split byte order mark in a past-end tail and strips it at a negative offset" (2.3.0, #63030).
#[test]
fn keeps_a_split_bom_in_a_past_end_tail_and_strips_it_at_a_negative_offset() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("marked.txt");
    // The first byte of the three-byte UTF-8 mark is the last byte of the first chunk.
    std::fs::write(
        &file,
        format!("{}\n\u{FEFF}selected", "x".repeat(256 * 1024 - 2)),
    )
    .unwrap();
    let page_of = |offset: i64| read(&file, "marked.txt", page(Some(offset), Some(1))).unwrap();
    assert_eq!(
        page_of(3),
        ReadOutput::Text {
            content: "\u{FEFF}selected".into(),
            offset: 2,
            line_count: 1,
            next: None
        }
    );
    assert_eq!(
        page_of(-1),
        ReadOutput::Text {
            content: "selected".into(),
            offset: 2,
            line_count: 1,
            next: None
        }
    );
}

/// "rejects a negative offset for a directory".
#[test]
fn negative_offset_for_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "a\n").unwrap();
    let error = read(dir.path(), "src", page(Some(-1), None)).unwrap_err();
    assert_eq!(
        error.message(),
        "A negative offset only works for files, and src is a directory"
    );
    assert_eq!(
        map_read_error(error, "src").model_message(),
        "A negative offset only works for files, and src is a directory"
    );
}

#[test]
fn byte_cap_and_line_clamp() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("wide.txt");
    let long = "x".repeat(2500);
    let body: String = (0..40).map(|_| format!("{long}\n")).collect();
    std::fs::write(&file, &body).unwrap();
    let out = read(&file, "wide.txt", Page::default()).unwrap();
    let ReadOutput::Text { content, next, .. } = &out else {
        panic!()
    };
    let lines: Vec<&str> = content.split('\n').collect();
    assert_eq!(lines[0], format!("{}{MAX_LINE_SUFFIX}", "x".repeat(2000)));
    // each clamped line is 2034 bytes (+1 newline): 25 lines fit in 51200
    assert_eq!(lines.len(), 25);
    assert_eq!(*next, Some(26));
}

/// "clamps long lines without splitting a surrogate pair" (#62575).
#[test]
fn clamp_never_cuts_an_emoji_in_half() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("long.txt");
    std::fs::write(&file, format!("{}😀tail", "a".repeat(1_999))).unwrap();
    let out = read(&file, "long.txt", page(None, Some(1))).unwrap();
    assert_eq!(
        out,
        ReadOutput::Text {
            content: format!("{}... (line truncated to 2000 chars)", "a".repeat(1_999)),
            offset: 1,
            line_count: 1,
            next: None
        }
    );
}

#[test]
fn binary_and_media() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("bin");
    std::fs::write(&file, b"ab\0cd").unwrap();
    assert_eq!(
        read(&file, "bin", Page::default()).unwrap_err().message(),
        "Cannot read binary file: bin"
    );
    let png = dir.path().join("i.png");
    std::fs::write(&png, [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2]).unwrap();
    let out = read(&png, "i.png", Page::default()).unwrap();
    let content = to_model_content("i.png", None, &out);
    assert_eq!(
        content[0],
        ToolContent::Text {
            text: "Image read successfully".into()
        }
    );
    assert!(
        matches!(&content[1], ToolContent::File { mime, name: Some(n), .. } if mime == "image/png" && n == "i.png")
    );
}

#[test]
fn directory_listing() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("zdir")).unwrap();
    std::fs::create_dir(dir.path().join("adir")).unwrap();
    std::fs::write(dir.path().join("b.txt"), "").unwrap();
    std::fs::write(dir.path().join("A.txt"), "").unwrap();
    let out = read(dir.path(), "x", Page::default()).unwrap();
    // Directories end in the platform separator (`path.sep`).
    let sep = std::path::MAIN_SEPARATOR;
    assert_eq!(
        text(&out, "x", None),
        format!("Read directory x, entries 1-4\nadir{sep}\nzdir{sep}\nA.txt\nb.txt")
    );
    let out = read(dir.path(), "x", page(Some(2), Some(2))).unwrap();
    assert_eq!(
        text(&out, "x", Some(2)),
        format!(
            "Read directory x, entries 2-3\nzdir{sep}\nA.txt\n[Output truncated. Continue reading with offset: 4]"
        )
    );
    let out = read(dir.path(), "x", page(Some(9), None)).unwrap();
    assert_eq!(text(&out, "x", Some(9)), "Read directory x, 0 entries");
}

#[test]
fn missing_suggestions() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.json"), "").unwrap();
    std::fs::write(dir.path().join("other.md"), "").unwrap();
    let err = missing_with("src/config", &dir.path().join("config"), vec![]);
    // `path.join` normalizes to the platform separator.
    let suggestion = if cfg!(windows) {
        "src\\config.json"
    } else {
        "src/config.json"
    };
    assert_eq!(
        err.message,
        format!("File not found: src/config\n\nDid you mean one of these?\n{suggestion}")
    );
    let err = missing_with("zzz", &dir.path().join("zzz"), vec![]);
    assert_eq!(err.message, "File not found: zzz");
    std::fs::write(dir.path().join("it’s.txt"), "x").unwrap();
    assert_eq!(
        alternate_path(&dir.path().join("it's.txt")).unwrap(),
        dir.path().join("it’s.txt")
    );
}

/// tool-read.test.ts "ranks same-folder suggestions and shows at most three" (#62147).
#[test]
fn ranks_suggestions() {
    let mut names: Vec<String> = ["confix.ts", "config.test.ts", "config.json", "Config.ts"]
        .map(String::from)
        .to_vec();
    assert_eq!(
        similar(&names, "config.ts"),
        ["Config.ts", "config.json", "config.test.ts"]
    );
    names.retain(|n| n != "Config.ts");
    assert_eq!(
        similar(&names, "config.ts"),
        ["config.json", "config.test.ts", "confix.ts"]
    );
    // "suggests close names from the same folder"
    assert_eq!(
        similar(&["config.ts".into(), "db.ts".into()], "conifg.ts"),
        ["config.ts"]
    );
    assert_eq!(
        similar(&["config.yaml".into()], "config.yml"),
        ["config.yaml"]
    );
    assert!(
        similar(
            &["db.ts", "io.ts", "api.ts", "build.ts"].map(String::from),
            "ui.ts"
        )
        .is_empty()
    );
    // The old ordering test (#60688): the same stem first, then containment ties by locale order.
    let names = [
        "copy___missing_read_target__.txt",
        "__missing_read_target__.txt.bak",
        "old___missing_read_target__.txt",
    ]
    .map(String::from);
    assert_eq!(
        similar(&names, "__missing_read_target__.txt"),
        [
            "__missing_read_target__.txt.bak",
            "old___missing_read_target__.txt",
            "copy___missing_read_target__.txt"
        ]
    );
    // Look-alike names are what the alternate path recovers or skips, never a suggestion.
    assert!(similar(&["it’s.txt".into()], "it's.txt").is_empty());
    assert_eq!(edit_distance("kitten", "sitting"), 3);
    assert_eq!(
        (
            extname("..x"),
            extname(".bashrc"),
            extname(".."),
            extname("a."),
            extname("...")
        ),
        (".x", "", "", ".", ".")
    );
    assert_eq!((stem("a.b.c"), stem(".bashrc")), ("a.b", ".bashrc"));
}

/// tool-read.test.ts "names the first missing folder and its nearest existing parent" (#60688) and "suggests
/// close folder names from the nearest existing folder".
#[test]
fn missing_folder_names_the_nearest_existing_parent() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("__missing_read_folder__-old")).unwrap();
    std::fs::write(root.join("unrelated"), "").unwrap();
    let requested = "__missing_read_folder__/src/file.ts";
    let err = missing_with(requested, &root.join(requested), vec![]);
    assert_eq!(
        err.message,
        [
            format!("File not found: {requested}"),
            format!(
                "The folder {} does not exist. The nearest folder that does is {}.",
                root.join("__missing_read_folder__").display(),
                root.display()
            ),
            format!(
                "Did you mean one of these?\n{}",
                root.join("__missing_read_folder__-old").display()
            ),
        ]
        .join("\n\n")
    );
    // Without a similar entry the suggestion block is left out.
    let err = missing_with("gone/file.ts", &root.join("gone/file.ts"), vec![]);
    assert_eq!(
        err.message,
        format!(
            "File not found: gone/file.ts\n\nThe folder {} does not exist. The nearest folder that does is {}.",
            root.join("gone").display(),
            root.display()
        )
    );
    // A parent that is a file cannot be listed, so the walk stops with the plain message.
    let err = missing_with(
        "unrelated/sub/file.ts",
        &root.join("unrelated/sub/file.ts"),
        vec![],
    );
    assert_eq!(err.message, "File not found: unrelated/sub/file.ts");
    std::fs::create_dir_all(root.join("lib")).unwrap();
    let err = missing_with("libs/x.ts", &root.join("libs/x.ts"), vec![]);
    assert_eq!(
        err.message,
        format!(
            "File not found: libs/x.ts\n\nThe folder {} does not exist. The nearest folder that does is {}.\n\nDid you mean one of these?\n{}",
            root.join("libs").display(),
            root.display(),
            root.join("lib").display()
        )
    );
}

#[test]
fn skill_uris() {
    let parsed = parse_skill_uri("skill://guide/references/style.md/").unwrap();
    assert_eq!(
        parsed,
        SkillUri {
            id: "guide".into(),
            target: "/references/style.md".into(),
            uri: "skill://guide/references/style.md".into()
        }
    );
    assert_eq!(
        parse_skill_uri("skill://guide/").unwrap(),
        SkillUri {
            id: "guide".into(),
            target: "/".into(),
            uri: "skill://guide".into()
        }
    );
    for bad in [
        "skill://",
        "skill://guide/../SKILL.md",
        "skill://./x",
        "skill://a//b",
        "skill://a/b\\c",
    ] {
        assert_eq!(parse_skill_uri(bad), None, "{bad}");
    }
    let files = VirtualFiles::new(
        "# Guide\nRead references/style.md",
        &[("references/style.md".into(), "Line 1\nLine 2".into())],
    );
    let out = files
        .read(
            "/references/style.md",
            "skill://guide/references/style.md",
            page(Some(2), Some(1)),
        )
        .unwrap();
    assert_eq!(
        text(&out, "skill://guide/references/style.md", Some(2)),
        "Read file skill://guide/references/style.md, lines 2-2\n2: Line 2"
    );
    let out = files.read("/", "skill://guide/", Page::default()).unwrap();
    assert_eq!(
        text(&out, "skill://guide/", None),
        "Read directory skill://guide/, entries 1-2\nreferences/\nSKILL.md"
    );
    let out = files
        .read("/SKILL.md", "skill://guide/SKILL.md", Page::default())
        .unwrap();
    assert_eq!(
        out.to_json(),
        json!({"type": "text", "content": "# Guide\nRead references/style.md", "offset": 1, "lineCount": 2})
    );
    // tool-read.test.ts (2.3.1): a skill's PDF is media named after its file, without its bytes in the output.
    let files = VirtualFiles::new(
        "# Guide",
        &[("references/guide.pdf".into(), "%PDF-1.7\nguide".into())],
    );
    let out = files
        .read(
            "/references/guide.pdf",
            "skill://guide/references/guide.pdf",
            Page::default(),
        )
        .unwrap();
    assert_eq!(
        out.to_json(),
        json!({"type": "media", "uri": "skill://guide/references/guide.pdf", "mime": "application/pdf", "name": "guide.pdf"})
    );
    assert_eq!(
        to_model_content("skill://guide/references/guide.pdf", None, &out)[1],
        ToolContent::File {
            uri: format!(
                "data:application/pdf;base64,{}",
                base64::engine::general_purpose::STANDARD.encode("%PDF-1.7\nguide")
            ),
            mime: "application/pdf".into(),
            name: Some("skill://guide/references/guide.pdf".into()),
        }
    );
    assert_eq!(
        files.read("/missing.md", "x", Page::default()),
        Err(ReadError::NotFound)
    );
    assert_eq!(
        files.read("/SKILL.md/x", "x", Page::default()),
        Err(ReadError::NotFound)
    );
    assert_eq!(
        files.read("/references", "r", page(Some(-1), None)),
        Err(ReadError::DirectoryOffset {
            resource: "r".into()
        })
    );
}

#[test]
fn agents_discovery() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("a/b")).unwrap();
    std::fs::write(root.join("AGENTS.md"), "root").unwrap();
    std::fs::write(root.join("a/AGENTS.md"), "a").unwrap();
    std::fs::write(root.join("a/b/x.txt"), "x").unwrap();
    let found = discover_agents(&root.join("a/b/x.txt"), root, false, true);
    assert_eq!(
        found,
        vec![PathBuf::from(crate::file_mutation::fs_resolve(
            &root.join("a/AGENTS.md")
        ))]
    );
    assert!(discover_agents(&root.join("a/AGENTS.md"), root, false, true).is_empty());
}

/// session-instructions.test.ts (2.3.1, #64474): CLAUDE.md stands in where a directory above a read has no
/// AGENTS.md, and only then; `instructions.claude: false` leaves it out.
#[test]
fn claude_md_fallback_above_a_read() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("sub/deep")).unwrap();
    std::fs::write(root.join("sub/AGENTS.md"), "sub-agents").unwrap();
    std::fs::write(root.join("sub/CLAUDE.md"), "sub-claude").unwrap();
    std::fs::write(root.join("sub/deep/CLAUDE.md"), "deep-claude").unwrap();
    std::fs::write(root.join("sub/deep/file.txt"), "content").unwrap();
    let resolved = |p: &str| PathBuf::from(crate::file_mutation::fs_resolve(&root.join(p)));
    assert_eq!(
        discover_agents(&root.join("sub/deep/file.txt"), root, false, true),
        vec![resolved("sub/deep/CLAUDE.md"), resolved("sub/AGENTS.md")]
    );
    assert_eq!(
        discover_agents(&root.join("sub/deep/file.txt"), root, false, false),
        vec![resolved("sub/AGENTS.md")]
    );
    assert_eq!(
        discover_agents(&root.join("sub/deep"), root, true, true),
        vec![resolved("sub/deep/CLAUDE.md"), resolved("sub/AGENTS.md")]
    );
    assert_eq!(instruction_filenames(true), ["AGENTS.md", "CLAUDE.md"]);
    assert_eq!(instruction_filenames(false), ["AGENTS.md"]);
}

/// tool-read-filesystem.test.ts "ReadTool text serialization" (2.3.1, #63809, #63811, #64361).
#[test]
fn text_serialization() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lines.txt");
    let cases: [(&str, Page, Value, &str); 14] = [
        (
            "GIF8 is text",
            page(None, None),
            json!({"type": "text", "content": "GIF8 is text", "offset": 1, "lineCount": 1}),
            "Read file lines.txt, lines 1-1\n1: GIF8 is text",
        ),
        (
            "alpha\n\nomega\n",
            page(Some(1), Some(2)),
            json!({"type": "text", "content": "alpha\n", "offset": 1, "lineCount": 2, "next": 3}),
            "Read file lines.txt, lines 1-2\n1: alpha\n2: \n[Output truncated. Continue reading with offset: 3]",
        ),
        (
            "before\nalpha\n\n\nomega\n",
            page(Some(2), Some(3)),
            json!({"type": "text", "content": "alpha\n\n", "offset": 2, "lineCount": 3, "next": 5}),
            "Read file lines.txt, lines 2-4\n2: alpha\n3: \n4: \n[Output truncated. Continue reading with offset: 5]",
        ),
        (
            "alpha\n\n",
            page(None, Some(2)),
            json!({"type": "text", "content": "alpha\n", "offset": 1, "lineCount": 2}),
            "Read file lines.txt, lines 1-2\n1: alpha\n2: ",
        ),
        (
            "alpha\n\nomega\n",
            page(None, Some(3)),
            json!({"type": "text", "content": "alpha\n\nomega", "offset": 1, "lineCount": 3}),
            "Read file lines.txt, lines 1-3\n1: alpha\n2: \n3: omega",
        ),
        (
            "alpha\n\nomega\n",
            page(None, Some(1)),
            json!({"type": "text", "content": "alpha", "offset": 1, "lineCount": 1, "next": 2}),
            "Read file lines.txt, lines 1-1\n1: alpha\n[Output truncated. Continue reading with offset: 2]",
        ),
        (
            "alpha\n\n",
            page(None, None),
            json!({"type": "text", "content": "alpha\n\n", "offset": 1, "lineCount": 2}),
            "Read file lines.txt, lines 1-2\n1: alpha\n2: ",
        ),
        (
            "alpha\n",
            page(None, None),
            json!({"type": "text", "content": "alpha\n", "offset": 1, "lineCount": 1}),
            "Read file lines.txt, lines 1-1\n1: alpha",
        ),
        (
            "alpha",
            page(None, None),
            json!({"type": "text", "content": "alpha", "offset": 1, "lineCount": 1}),
            "Read file lines.txt, lines 1-1\n1: alpha",
        ),
        (
            "",
            page(None, None),
            json!({"type": "text", "content": "", "offset": 1, "lineCount": 0}),
            "Read file lines.txt, 0 lines",
        ),
        (
            "",
            page(None, Some(2)),
            json!({"type": "text", "content": "", "offset": 1, "lineCount": 0}),
            "Read file lines.txt, 0 lines",
        ),
        (
            "\n",
            page(None, Some(1)),
            json!({"type": "text", "content": "", "offset": 1, "lineCount": 1}),
            "Read file lines.txt, lines 1-1\n1: ",
        ),
        (
            "\n",
            page(None, None),
            json!({"type": "text", "content": "\n", "offset": 1, "lineCount": 1}),
            "Read file lines.txt, lines 1-1\n1: ",
        ),
        (
            "alpha\n\nomega\n",
            page(Some(2), Some(1)),
            json!({"type": "text", "content": "", "offset": 2, "lineCount": 1, "next": 3}),
            "Read file lines.txt, lines 2-2\n2: \n[Output truncated. Continue reading with offset: 3]",
        ),
    ];
    for (content, page, output, model) in cases {
        std::fs::write(&file, content).unwrap();
        let result = read(&file, "lines.txt", page).unwrap();
        assert_eq!(result.to_json(), output, "{content:?} {page:?}");
        assert_eq!(
            text(&result, "lines.txt", page.offset),
            model,
            "{content:?} {page:?}"
        );
    }
    std::fs::write(&file, "alpha\n\n").unwrap();
    let result = read(&file, "lines.txt", page(Some(9), Some(1))).unwrap();
    assert_eq!(
        result.to_json(),
        json!({"type": "text", "content": "", "offset": 2, "lineCount": 1})
    );
    assert_eq!(
        text(&result, "lines.txt", Some(9)),
        "Read file lines.txt, lines 2-2 (offset 9 is past the end; the file has 2 lines)\n2: "
    );
}

/// "applies the default line limit to small files at physical line boundaries" (2.3.1, #63810).
#[test]
fn small_files_take_the_default_line_limit() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("dense.txt");
    let prefix = "x\r\n".repeat(1_999);
    for ending in ["last", "last\n", "last\r\n", "\n"] {
        let content = format!("{prefix}{ending}");
        std::fs::write(&file, &content).unwrap();
        assert_eq!(
            read(&file, "dense.txt", Page::default()).unwrap(),
            ReadOutput::Text {
                content,
                offset: 1,
                line_count: 2_000,
                next: None
            }
        );
    }
    std::fs::write(&file, format!("{prefix}\r\nlast")).unwrap();
    let out = read(&file, "dense.txt", Page::default()).unwrap();
    assert_eq!(
        out,
        ReadOutput::Text {
            content: "x\n".repeat(1_999),
            offset: 1,
            line_count: 2_000,
            next: Some(2_001)
        }
    );
    assert!(
        text(&out, "dense.txt", None)
            .ends_with("2000: \n[Output truncated. Continue reading with offset: 2001]")
    );
    assert_eq!(
        read(&file, "dense.txt", page(Some(2_001), None)).unwrap(),
        ReadOutput::Text {
            content: "last".into(),
            offset: 2_001,
            line_count: 1,
            next: None
        }
    );
}

/// "applies the byte limit to the returned content of small files" (2.3.1, #63810).
#[test]
fn small_files_take_the_byte_limit() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("bytes.txt");
    let exact = format!("{}x\n", "é".repeat(799)).repeat(32);
    std::fs::write(&file, &exact).unwrap();
    assert_eq!(
        read(&file, "bytes.txt", Page::default()).unwrap(),
        ReadOutput::Text {
            content: exact,
            offset: 1,
            line_count: 32,
            next: None
        }
    );
    // Each truncation marker takes more bytes than the one character it replaces.
    std::fs::write(
        &file,
        format!("{}\n", "x".repeat(2_001)).repeat(25) + &"é".repeat(500),
    )
    .unwrap();
    let ReadOutput::Text {
        content,
        offset,
        line_count,
        next,
    } = read(&file, "bytes.txt", Page::default()).unwrap()
    else {
        panic!()
    };
    assert_eq!((offset, line_count, next), (1, 25, Some(26)));
    assert_eq!(content.split('\n').count(), 25);
    assert!(content.len() <= MAX_READ_BYTES);
}

/// "reads extensionless and renamed GIFs as images" (2.3.1, #63811) and PDFs as media without their bytes in
/// the structured output.
#[test]
fn gifs_and_pdfs_are_media() {
    let dir = tempfile::tempdir().unwrap();
    let tail: Vec<u8> = (0..58)
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(
                &"01000100800000000000ffffff2c00000000010001000002024401003b"[i..i + 2],
                16,
            )
            .unwrap()
        })
        .collect();
    for (version, name) in [("GIF87a", "pixel"), ("GIF89a", "pixel.txt")] {
        let bytes = [version.as_bytes(), &tail].concat();
        let file = dir.path().join(name);
        std::fs::write(&file, &bytes).unwrap();
        assert_eq!(
            read(&file, name, Page::default()).unwrap(),
            ReadOutput::Media {
                uri: file_uri(&file),
                mime: "image/gif".into(),
                name: name.into(),
                bytes
            }
        );
    }
    let file = dir.path().join("document.pdf");
    std::fs::write(&file, "%PDF-1.7\ncontent").unwrap();
    let out = read(&file, "document.pdf", Page::default()).unwrap();
    assert_eq!(
        out.to_json(),
        json!({"type": "media", "uri": file_uri(&file), "mime": "application/pdf", "name": "document.pdf"})
    );
    assert_eq!(
        to_model_content("document.pdf", None, &out)[0],
        ToolContent::Text {
            text: "PDF read successfully".into()
        }
    );
    // A directory page lists names only.
    std::fs::create_dir(dir.path().join("folder")).unwrap();
    let listing = read(dir.path(), "dir", Page::default()).unwrap();
    let sep = std::path::MAIN_SEPARATOR;
    assert_eq!(
        listing.to_json(),
        json!({"type": "directory", "entries": [format!("folder{sep}"), "document.pdf", "pixel", "pixel.txt"]})
    );
}
