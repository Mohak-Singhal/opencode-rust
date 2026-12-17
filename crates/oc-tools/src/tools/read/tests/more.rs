use super::*;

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
