//! Unit tests for `patch`.

use super::*;

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

#[test]
fn parses_all_hunk_kinds() {
    let text = "*** Begin Patch\n*** Add File: hello.txt\n+Hello world\n*** Update File: src/app.py\n*** Move to: src/main.py\n@@ def greet():\n-print(\"Hi\")\n+print(\"Hello, world!\")\n*** Delete File: obsolete.txt\n*** End Patch";
    let hunks = parse(text).unwrap();
    assert_eq!(
        hunks,
        vec![
            Hunk::Add {
                path: "hello.txt".into(),
                contents: "Hello world".into()
            },
            Hunk::Update {
                path: "src/app.py".into(),
                move_path: Some("src/main.py".into()),
                chunks: vec![UpdateFileChunk {
                    old_lines: s(&["print(\"Hi\")"]),
                    new_lines: s(&["print(\"Hello, world!\")"]),
                    change_context: Some("def greet():".into()),
                    end_of_file: false,
                }],
            },
            Hunk::Delete {
                path: "obsolete.txt".into()
            },
        ]
    );
}

#[test]
fn boundaries() {
    assert_eq!(
        parse("bad").unwrap_err().to_string(),
        "The first line of the patch must be '*** Begin Patch'"
    );
    assert_eq!(
        parse("*** Begin Patch\nx").unwrap_err().to_string(),
        "The last line of the patch must be '*** End Patch'"
    );
    assert_eq!(
        parse("*** Begin Patch").unwrap_err().to_string(),
        "The last line of the patch must be '*** End Patch'"
    );
    assert_eq!(
        parse("  *** Begin Patch\r\n*** End Patch  ").unwrap(),
        vec![]
    );
}

#[test]
fn heredoc_and_environment() {
    let text = "cat <<'EOF'\n*** Begin Patch\n*** Environment ID: abc\n*** Delete File: a\n*** End Patch\nEOF";
    assert_eq!(
        parse(text).unwrap(),
        vec![Hunk::Delete { path: "a".into() }]
    );
    let text = "<<EOF\n*** Begin Patch\n*** Delete File: a\n*** End Patch\nEOF\n";
    assert_eq!(
        parse(text).unwrap(),
        vec![Hunk::Delete { path: "a".into() }]
    );
}

#[test]
fn errors() {
    let err = parse("*** Begin Patch\n*** Frobnicate: x\n*** End Patch").unwrap_err();
    assert_eq!(
        err.to_string(),
        "Invalid hunk at line 2: '*** Frobnicate: x' is not a valid hunk header. Valid hunk headers: '*** Add File: {path}', '*** Delete File: {path}', '*** Update File: {path}'"
    );
    let err = parse("*** Begin Patch\n*** Add File: a\nnope\n*** End Patch").unwrap_err();
    assert_eq!(
        err.to_string(),
        "Invalid hunk at line 3: Invalid Add File line for 'a': expected a line starting with '+', got 'nope'"
    );
    let err = parse("*** Begin Patch\n*** Delete File: a\nbody\n*** End Patch").unwrap_err();
    assert_eq!(
        err.to_string(),
        "Invalid hunk at line 3: Unexpected line after Delete File 'a': 'body'. Delete hunks do not contain body lines"
    );
    let err = parse("*** Begin Patch\n*** Delete File: a\n*** Bogus\n*** End Patch").unwrap_err();
    assert!(
        err.to_string()
            .starts_with("Invalid hunk at line 3: '*** Bogus' is not a valid hunk header")
    );
    let err = parse("*** Begin Patch\n*** Update File: a\n*** End Patch").unwrap_err();
    assert_eq!(
        err.to_string(),
        "Invalid hunk at line 2: Update file hunk for path 'a' is empty"
    );
    let err = parse("*** Begin Patch\n*** Update File: a\n@@\n*** End Patch").unwrap_err();
    assert_eq!(
        err.to_string(),
        "Invalid hunk at line 4: Update hunk does not contain any lines"
    );
    let err = parse("*** Begin Patch\n*** Update File: a\n@@\n@@\n-x\n*** End Patch").unwrap_err();
    assert!(
        err.to_string()
            .starts_with("Invalid hunk at line 4: Unexpected line found in update hunk: '@@'.")
    );
    let err = parse("*** Begin Patch\n*** Update File: a\n-x\nbad\n*** End Patch").unwrap_err();
    assert_eq!(
        err.to_string(),
        "Invalid hunk at line 4: Expected update hunk to start with a @@ context marker, got: 'bad'"
    );
    let err = parse("*** Begin Patch\n*** Update File: a\nbad\n*** End Patch").unwrap_err();
    assert!(
        err.to_string()
            .starts_with("Invalid hunk at line 3: Unexpected line found in update hunk: 'bad'")
    );
    let err =
        parse("*** Begin Patch\n*** Update File: a\n*** Move to: \n-x\n*** End Patch").unwrap_err();
    assert_eq!(
        err.to_string(),
        "Invalid hunk at line 3: Move destination for 'a' must not be empty"
    );
    let err = parse("*** Begin Patch\n*** Update File: a\n-x\n*** End of File\nzzz\n*** End Patch")
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "Invalid hunk at line 5: Expected update hunk to start with a @@ context marker, got: 'zzz'"
    );
    let err = parse("*** Begin Patch\n*** Update File: a\n@@\n*** End of File\n*** End Patch")
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "Invalid hunk at line 4: Update hunk does not contain any lines"
    );
}

#[test]
fn end_of_file_and_blank_lines() {
    let hunks = parse("*** Begin Patch\n*** Update File: a\n@@\n-x\n+y\n*** End of File\n\n@@ ctx\n+z\n*** End Patch").unwrap();
    let Hunk::Update { chunks, .. } = &hunks[0] else {
        panic!()
    };
    assert_eq!(chunks.len(), 2);
    assert!(chunks[0].end_of_file);
    assert_eq!(chunks[1].change_context.as_deref(), Some("ctx"));
    let hunks = parse("*** Begin Patch\n*** Update File: a\n a\n\n-b\n*** End Patch").unwrap();
    let Hunk::Update { chunks, .. } = &hunks[0] else {
        panic!()
    };
    assert_eq!(chunks[0].old_lines, s(&["a", "", "b"]));
    assert_eq!(chunks[0].new_lines, s(&["a", ""]));
}

#[test]
fn derive_applies_chunks() {
    let chunk = UpdateFileChunk {
        old_lines: s(&["b"]),
        new_lines: s(&["B"]),
        change_context: None,
        end_of_file: false,
    };
    assert_eq!(
        derive("f", &[chunk], "a\nb\nc\n").unwrap(),
        FileUpdate {
            content: "a\nB\nc\n".into(),
            bom: false
        }
    );
    // context seek
    let chunk = UpdateFileChunk {
        old_lines: s(&["x"]),
        new_lines: s(&["y"]),
        change_context: Some("fn two".into()),
        end_of_file: false,
    };
    assert_eq!(
        derive("f", &[chunk], "fn one\nx\nfn two\nx\n")
            .unwrap()
            .content,
        "fn one\nx\nfn two\ny\n"
    );
    // pure insertion at end
    let chunk = UpdateFileChunk {
        old_lines: vec![],
        new_lines: s(&["z"]),
        change_context: None,
        end_of_file: false,
    };
    assert_eq!(derive("f", &[chunk], "a").unwrap().content, "a\nz\n");
    // whitespace-tolerant matching (rstrip, trim, unicode)
    let chunk = UpdateFileChunk {
        old_lines: s(&["say “hi” — now"]),
        new_lines: s(&["ok"]),
        change_context: None,
        end_of_file: false,
    };
    assert_eq!(
        derive("f", &[chunk], "  say \"hi\" - now  \n")
            .unwrap()
            .content,
        "ok\n"
    );
    // eof anchoring
    let chunk = UpdateFileChunk {
        old_lines: s(&["x"]),
        new_lines: s(&["y"]),
        change_context: None,
        end_of_file: true,
    };
    assert_eq!(derive("f", &[chunk], "x\nx\n").unwrap().content, "x\ny\n");
    // trailing blank retry
    let chunk = UpdateFileChunk {
        old_lines: s(&["a", ""]),
        new_lines: s(&["b", ""]),
        change_context: None,
        end_of_file: false,
    };
    assert_eq!(derive("f", &[chunk], "a").unwrap().content, "b\n");
    // bom preserved
    let chunk = UpdateFileChunk {
        old_lines: s(&["a"]),
        new_lines: s(&["b"]),
        change_context: None,
        end_of_file: false,
    };
    assert_eq!(
        derive("f", &[chunk], "\u{FEFF}a\n").unwrap(),
        FileUpdate {
            content: "b\n".into(),
            bom: true
        }
    );
    // CRLF keeps \r on untouched lines
    let chunk = UpdateFileChunk {
        old_lines: s(&["b"]),
        new_lines: s(&["B"]),
        change_context: None,
        end_of_file: false,
    };
    assert_eq!(
        derive("f", &[chunk], "a\r\nb\r\nc\r\n").unwrap().content,
        "a\r\nB\nc\r\n"
    );
}

#[test]
fn derive_errors() {
    let chunk = UpdateFileChunk {
        old_lines: s(&["q"]),
        new_lines: s(&["r"]),
        change_context: Some("nope".into()),
        end_of_file: false,
    };
    assert_eq!(
        derive("f.txt", &[chunk], "a\n").unwrap_err(),
        "Failed to find context 'nope' in f.txt"
    );
    let chunk = UpdateFileChunk {
        old_lines: s(&["q", "w"]),
        new_lines: s(&["r"]),
        change_context: None,
        end_of_file: false,
    };
    assert_eq!(
        derive("f.txt", &[chunk], "a\n").unwrap_err(),
        "Failed to find expected lines in f.txt:\nq\nw"
    );
    let chunk = UpdateFileChunk {
        old_lines: s(&[""]),
        new_lines: s(&["r"]),
        change_context: None,
        end_of_file: false,
    };
    assert_eq!(
        derive("f.txt", &[chunk], "a\n").unwrap_err(),
        "Failed to find an expected blank line in f.txt"
    );
    let chunk = UpdateFileChunk {
        old_lines: s(&["", "", ""]),
        new_lines: s(&["r"]),
        change_context: None,
        end_of_file: false,
    };
    assert_eq!(
        derive("f.txt", &[chunk], "a\n").unwrap_err(),
        "Failed to find 3 consecutive blank lines in f.txt"
    );
}
