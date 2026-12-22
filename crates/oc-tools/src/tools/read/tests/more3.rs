use super::*;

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
            text: "PDF read successfully: document.pdf [application/pdf]".into()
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
