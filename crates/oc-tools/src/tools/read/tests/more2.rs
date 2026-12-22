use super::*;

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
            text: "Image read successfully: i.png [image/png]".into()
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
