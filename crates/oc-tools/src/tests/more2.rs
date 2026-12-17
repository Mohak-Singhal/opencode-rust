use super::*;

// tool-read.test.ts "reads virtual skill:// files and directories from Skill.Service without external_directory
// approval" (#60921).
#[tokio::test]
async fn read_skill_uris() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let skill = |id: &str, path: &str, content: &str, files: Vec<(String, String)>| {
        crate::host::SkillInfo {
            id: id.into(),
            name: id.into(),
            description: None,
            path: path.into(),
            content: content.into(),
            files,
        }
    };
    host.skills.lock().push(skill(
        "guide",
        "skill://guide/SKILL.md",
        "# Guide\nRead references/style.md",
        vec![("references/style.md".into(), "Line 1\nLine 2".into())],
    ));
    host.skills
        .lock()
        .push(skill("disk", "/somewhere/disk/SKILL.md", "Disk", vec![]));
    let ctx = context(dir.path(), host.clone());
    let read = |input: Value| run(&tools::read::ReadTool, input, ctx.clone());

    let file = read(json!({"path": "skill://guide/references/style.md", "offset": 2, "limit": 1}))
        .await
        .unwrap();
    assert_eq!(
        text(&file),
        "Read file skill://guide/references/style.md, lines 2-2\n2: Line 2"
    );
    let root = read(json!({"path": "skill://guide/"})).await.unwrap();
    assert_eq!(
        text(&root),
        "Read directory skill://guide/, entries 1-2\nreferences/\nSKILL.md"
    );
    for bad in [
        "skill://",
        "skill://guide/../SKILL.md",
        "skill://guide/missing.md",
        "skill://unknown",
        "skill://disk/SKILL.md",
    ] {
        let error = read(json!({"path": bad})).await.unwrap_err();
        assert_eq!(
            error.model_message(),
            format!("File not found: {bad}"),
            "{bad}"
        );
    }
    let requests: Vec<(String, Vec<String>, Option<Vec<String>>)> = host
        .requests
        .lock()
        .iter()
        .map(|r| (r.action.clone(), r.resources.clone(), r.save.clone()))
        .collect();
    let pair = |uri: &str| {
        [
            (
                "skill".to_string(),
                vec!["guide".to_string()],
                Some(vec!["guide".to_string()]),
            ),
            (
                "read".to_string(),
                vec![uri.to_string()],
                Some(vec!["*".to_string()]),
            ),
        ]
    };
    assert_eq!(
        requests,
        [
            pair("skill://guide/references/style.md"),
            pair("skill://guide"),
            pair("skill://guide/missing.md")
        ]
        .concat()
    );

    *host.denied_resource.lock() = Some("guide".into());
    let error = read(json!({"path": "skill://guide/SKILL.md"}))
        .await
        .unwrap_err();
    assert_eq!(
        (
            error.to_session_error().kind.as_str(),
            error.model_message().as_str()
        ),
        ("permission.rejected", "Permission denied: skill")
    );
    *host.denied_resource.lock() = Some("skill://guide/SKILL.md".into());
    for path in ["skill://guide/SKILL.md", "skill://guide/SKILL.md/"] {
        let error = read(json!({"path": path})).await.unwrap_err();
        assert_eq!(
            (
                error.to_session_error().kind.as_str(),
                error.model_message().as_str()
            ),
            ("permission.rejected", "Permission denied: read")
        );
    }
}

// tool-webfetch.test.ts "matches rules against the URL as written without the fragment and rejects credentials"
// (#60502, #61701).
#[tokio::test]
async fn webfetch_drops_the_fragment_and_rejects_credentials() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = requests.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            seen.lock()
                .push(request.lines().next().unwrap_or_default().to_string());
            let response = if request.starts_with("GET /hop ") {
                format!(
                    "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:{port}/page#frag\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                )
            } else if request.starts_with("GET /creds ") {
                "HTTP/1.1 302 Found\r\nlocation: http://user:pw@127.0.0.1/x\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_string()
            } else {
                "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok".to_string()
            };
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let ctx = context(dir.path(), host.clone());
    let tool = tools::webfetch::WebFetchTool::new();
    let url = format!("http://127.0.0.1:{port}/#top");
    let ok = run(&tool, json!({"url": url, "format": "text"}), ctx.clone())
        .await
        .unwrap();
    assert_eq!(text(&ok), "ok");
    // The rule resource is the URL as written, without the fragment; the metadata keeps the input.
    let request = host.requests.lock()[0].clone();
    assert_eq!(request.resources, vec![format!("http://127.0.0.1:{port}/")]);
    assert_eq!(request.metadata.as_ref().unwrap()["url"], json!(url));
    // 2.3.2 (#64534): the structured output no longer repeats the `url` and `format` it was called with.
    assert_eq!(
        ok.output.as_ref().unwrap(),
        &json!({"contentType": "text/plain", "output": "ok"})
    );

    // A redirect target is checked without its fragment.
    run(
        &tool,
        json!({"url": format!("http://127.0.0.1:{port}/hop"), "format": "text"}),
        ctx.clone(),
    )
    .await
    .unwrap();
    assert_eq!(requests.lock().last().unwrap(), "GET /page HTTP/1.1");

    let sent = requests.lock().len();
    let error = run(
        &tool,
        json!({"url": "https://user@example.com/", "format": "text"}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        (error.message.as_str(), error.model_message().as_str()),
        (
            "Unable to fetch https://user@example.com/",
            "URL must not include credentials"
        )
    );
    let error = run(
        &tool,
        json!({"url": format!("http://127.0.0.1:{port}/creds"), "format": "text"}),
        ctx,
    )
    .await
    .unwrap_err();
    assert_eq!(error.model_message(), "URL must not include credentials");
    assert_eq!(requests.lock().len(), sent + 1);
}

// tool-read.test.ts "suggests a path written from the parent of the location first" (#62147).
#[tokio::test]
async fn read_suggests_the_rerooted_path_first() {
    let dir = tempfile::tempdir().unwrap();
    let tmp = dir.path();
    let repo = tmp.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src").join("a.ts"), "x\n").unwrap();
    let host = Arc::new(MockHost::default());
    *host.allows.lock() = true;
    let ctx = context(&repo, host.clone());
    let requested = tmp.join("src").join("a.ts").to_string_lossy().into_owned();
    let error = run(
        &tools::read::ReadTool,
        json!({"path": requested}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.model_message(),
        format!(
            "File not found: {requested}\n\nThe folder {} does not exist. The nearest folder that does is {}.\n\nDid you mean one of these?\n{}",
            tmp.join("src").display(),
            tmp.display(),
            repo.join("src").join("a.ts").display()
        )
    );
    std::fs::create_dir_all(tmp.join("src")).unwrap();
    std::fs::write(tmp.join("src").join("a.tsx"), "x\n").unwrap();
    let error = run(
        &tools::read::ReadTool,
        json!({"path": requested}),
        ctx.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.model_message(),
        format!(
            "File not found: {requested}\n\nDid you mean one of these?\n{}\n{}",
            repo.join("src").join("a.ts").display(),
            tmp.join("src").join("a.tsx").display()
        )
    );
    // Without read approval for the rerooted path, it is not suggested.
    *host.allows.lock() = false;
    let error = run(&tools::read::ReadTool, json!({"path": requested}), ctx)
        .await
        .unwrap_err();
    assert_eq!(
        error.model_message(),
        format!(
            "File not found: {requested}\n\nDid you mean one of these?\n{}",
            tmp.join("src").join("a.tsx").display()
        )
    );
}

// tool-patch.test.ts "preserves files across self-moves and multi-hunk moves in one patch"
#[tokio::test]
async fn patch_self_moves_and_multi_hunk_moves() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let ctx = context(dir.path(), host.clone());
    std::fs::write(dir.path().join("same.txt"), "before\n").unwrap();
    std::fs::write(dir.path().join("old.txt"), "a\nb\nc\n").unwrap();
    let tool = tools::patch::PatchTool::new(Arc::new(Formatter::new()));
    let patch = [
        "*** Begin Patch",
        "*** Update File: same.txt",
        "*** Move to: ./same.txt",
        "@@",
        "-before",
        "+after",
        "*** Update File: old.txt",
        "@@",
        "-a",
        "+A",
        "*** Update File: old.txt",
        "*** Move to: moved.txt",
        "@@",
        "-b",
        "+B",
        "*** Update File: moved.txt",
        "@@",
        "-c",
        "+C",
        "*** End Patch",
    ]
    .join("\n");
    run(&tool, json!({"patchText": patch}), ctx.clone())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("same.txt")).unwrap(),
        "after\n"
    );
    assert!(!dir.path().join("old.txt").exists());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("moved.txt")).unwrap(),
        "A\nB\nC\n"
    );

    // Later hunks see files an earlier hunk deleted or added.
    let gone = [
        "*** Begin Patch",
        "*** Delete File: same.txt",
        "*** Delete File: same.txt",
        "*** End Patch",
    ]
    .join("\n");
    let error = run(&tool, json!({"patchText": gone}), ctx.clone())
        .await
        .unwrap_err();
    assert_eq!(
        error.message,
        "patch verification failed: Failed to delete same.txt: file does not exist"
    );
    let update = [
        "*** Begin Patch",
        "*** Delete File: same.txt",
        "*** Update File: same.txt",
        "@@",
        "-after",
        "+x",
        "*** End Patch",
    ]
    .join("\n");
    let error = run(&tool, json!({"patchText": update}), ctx.clone())
        .await
        .unwrap_err();
    let absolute = dir.path().join("same.txt");
    assert_eq!(
        error.message,
        format!(
            "patch verification failed: Failed to read file to update {}: file does not exist",
            absolute.display()
        )
    );
    let added = [
        "*** Begin Patch",
        "*** Add File: new.txt",
        "+one",
        "*** Update File: new.txt",
        "@@",
        "-one",
        "+two",
        "*** End Patch",
    ]
    .join("\n");
    run(&tool, json!({"patchText": added}), ctx.clone())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("new.txt")).unwrap(),
        "two\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("same.txt")).unwrap(),
        "after\n"
    );
}

// tool-edit.test.ts (2.4.1, #64868): a file that is not valid UTF-8 is not rewritten.
#[tokio::test]
async fn edit_refuses_a_file_that_is_not_valid_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let ctx = context(dir.path(), host.clone());
    let tool = tools::edit::EditTool::new(Arc::new(Formatter::new()));
    let target = dir.path().join("Invoice.java");
    std::fs::write(&target, latin1_source()).unwrap();
    let error = run(
        &tool,
        json!({"path": "Invoice.java", "oldString": "MAX = 10", "newString": "MAX = 25"}),
        ctx,
    )
    .await
    .unwrap_err();
    assert!(
        error
            .model_message()
            .contains("Unable to edit Invoice.java: file is not valid UTF-8."),
        "{}",
        error.model_message()
    );
    assert_eq!(std::fs::read(&target).unwrap(), latin1_source());
}

// tool-patch.test.ts (2.4.1, #64868): a patch touching a file that is not valid UTF-8 applies none of it; deleting
// such a file does not rewrite its bytes, so it stays allowed.
#[tokio::test]
async fn patch_refuses_a_file_that_is_not_valid_utf8_and_applies_none_of_the_patch() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let ctx = context(dir.path(), host.clone());
    let tool = tools::patch::PatchTool::new(Arc::new(Formatter::new()));
    let (utf8, latin1, doomed) = (
        dir.path().join("a.txt"),
        dir.path().join("Invoice.java"),
        dir.path().join("Old.java"),
    );
    std::fs::write(&utf8, "before\n").unwrap();
    std::fs::write(&latin1, latin1_source()).unwrap();
    std::fs::write(&doomed, latin1_source()).unwrap();
    let patch = "*** Begin Patch\n*** Update File: a.txt\n@@\n-before\n+after\n*** Update File: Invoice.java\n@@\n-int MAX = 10;\n+int MAX = 25;\n*** End Patch";
    let error = run(&tool, json!({"patchText": patch}), ctx.clone())
        .await
        .unwrap_err();
    let expected = format!(
        "patch verification failed: Failed to read file to update {}: file is not valid UTF-8.",
        latin1.display()
    );
    assert!(
        error.model_message().contains(&expected),
        "{}",
        error.model_message()
    );
    assert_eq!(std::fs::read_to_string(&utf8).unwrap(), "before\n");
    assert_eq!(std::fs::read(&latin1).unwrap(), latin1_source());
    run(
        &tool,
        json!({"patchText": "*** Begin Patch\n*** Delete File: Old.java\n*** End Patch"}),
        ctx,
    )
    .await
    .unwrap();
    assert!(!doomed.exists());
}

// tool-patch.test.ts (2.3.0, #63655): a move that only changes case renames the file, and a move into a directory
// whose name differs only in case writes there.
#[tokio::test]
async fn patch_case_only_moves() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let ctx = context(dir.path(), host.clone());
    let tool = tools::patch::PatchTool::new(Arc::new(Formatter::new()));
    std::fs::write(dir.path().join("same.txt"), "before\n").unwrap();
    let patch = "*** Begin Patch\n*** Update File: same.txt\n*** Move to: Same.txt\n@@\n-before\n+after\n*** End Patch";
    let ok = run(&tool, json!({"patchText": patch}), ctx.clone())
        .await
        .unwrap();
    assert_eq!(
        text(&ok),
        "Success. Updated the following files:\nM Same.txt"
    );
    let names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["Same.txt"]);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("Same.txt")).unwrap(),
        "after\n"
    );

    std::fs::create_dir(dir.path().join("Foo")).unwrap();
    std::fs::write(dir.path().join("Foo").join("a.txt"), "before\n").unwrap();
    let patch = "*** Begin Patch\n*** Update File: Foo/a.txt\n*** Move to: foo/a.txt\n@@\n-before\n+after\n*** End Patch";
    run(&tool, json!({"patchText": patch}), ctx.clone())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("foo").join("a.txt")).unwrap(),
        "after\n"
    );
}

// A case-only move onto a name that already exists (as on a case-insensitive file system) writes in place and
// renames instead of writing the new name and deleting the old one. A case-sensitive file system stands in for one
// with a second file under the new name; on a case-insensitive one (the macOS and Windows default) the new name is
// the file itself.
#[tokio::test]
async fn patch_case_only_move_onto_an_existing_name_renames() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let ctx = context(dir.path(), host.clone());
    let tool = tools::patch::PatchTool::new(Arc::new(Formatter::new()));
    std::fs::write(dir.path().join("note.txt"), "before\n").unwrap();
    let case_insensitive = dir.path().join("Note.txt").exists();
    if !case_insensitive {
        std::fs::write(dir.path().join("Note.txt"), "other\n").unwrap();
    }
    let patch = "*** Begin Patch\n*** Update File: note.txt\n*** Move to: Note.txt\n@@\n-before\n+after\n*** End Patch";
    run(&tool, json!({"patchText": patch}), ctx.clone())
        .await
        .unwrap();
    let names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec!["Note.txt"],
        "case-insensitive: {case_insensitive}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("Note.txt")).unwrap(),
        "after\n"
    );
}
