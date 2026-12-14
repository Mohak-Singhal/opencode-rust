//! Unit tests for `discovery`.

use super::*;

/// session-skill.test.ts: a prompt's skill attachment of an in-memory skill lists its virtual files (`Skill.prepare`
/// with `skills.files`), sorted and at most 10, under its `skill://` base directory.
#[test]
fn skill_block_lists_virtual_files() {
    let files: Vec<(String, String)> = (0..12)
        .rev()
        .map(|i| (format!("refs/{i:02}.md"), "x".to_string()))
        .collect();
    let text = skill_block(
        "deploy",
        "Deploy",
        Path::new("skill://deploy/SKILL.md"),
        "Body",
        &files,
    );
    let listed: Vec<&str> = text.lines().filter(|l| l.starts_with("<file>")).collect();
    assert_eq!(listed.len(), 10);
    assert_eq!(listed[0], "<file>skill://deploy/refs/00.md</file>");
    assert_eq!(listed[9], "<file>skill://deploy/refs/09.md</file>");
    assert!(text.contains("Base directory for this skill: skill://deploy\n"));
    let none = skill_block(
        "deploy",
        "Deploy",
        Path::new("skill://deploy/SKILL.md"),
        "Body",
        &[],
    );
    assert!(none.contains("<skill_files>\n</skill_files>"));
}
#[test]
fn walks_project_agents() {
    let tmp = std::env::temp_dir().join(format!("oc-disc-{}", std::process::id()));
    let sub = tmp.join("repo/pkg");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(tmp.join("repo/AGENTS.md"), "root").unwrap();
    std::fs::write(sub.join("AGENTS.md"), "pkg").unwrap();
    let files = discover(&DiscoveryInput {
        directory: &sub,
        project_directory: &tmp.join("repo"),
        home: Path::new("/nonexistent-home"),
        global_config: Path::new("/nonexistent-config"),
        project: true,
        global: true,
        claude: true,
        instructions: &[],
        remote: &HashMap::new(),
    })
    .unwrap();
    assert_eq!(
        files.iter().map(|f| f.content.as_str()).collect::<Vec<_>>(),
        vec!["pkg", "root"]
    );
    let nested = nested_for_read(&sub.join("x.rs"), false, &tmp.join("repo"));
    assert_eq!(nested, vec![resolve(&sub).join("AGENTS.md")]);
    std::fs::remove_dir_all(&tmp).ok();
}

fn render(files: &[File]) -> String {
    files
        .iter()
        .map(|f| format!("Instructions from: {}\n{}", f.path, f.content))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// A one-route HTTP server answering each request with the next `(status, body)`; records request paths.
async fn serve(
    responses: Vec<(u16, &'static str)>,
) -> (String, std::sync::Arc<parking_lot::Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let seen = requests.clone();
    tokio::spawn(async move {
        let mut responses = responses.into_iter();
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            seen.lock().push(
                head.split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string(),
            );
            let (status, body) = responses.next().unwrap_or((500, ""));
            let reply = format!(
                "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    (base, requests)
}

// instruction-discovery.test.ts "loads configured files, globs, home paths, and URLs alongside AGENTS.md"
#[tokio::test]
async fn loads_configured_files_globs_home_paths_and_urls_alongside_agents_md() {
    let tmp = tempfile::tempdir().unwrap();
    let root = resolve(tmp.path());
    let project = root.join("repo");
    let directory = project.join("packages/core");
    std::fs::create_dir_all(project.join("rules")).unwrap();
    std::fs::create_dir_all(&directory).unwrap();
    let agents = project.join("AGENTS.md");
    let (first, second) = (
        project.join("rules").join("a.md"),
        project.join("rules").join("b.md"),
    );
    let (absolute, home_file) = (root.join("absolute.md"), root.join("home.md"));
    for (path, content) in [
        (&agents, "agents"),
        (&first, "first"),
        (&second, "second"),
        (&absolute, "absolute"),
        (&home_file, "home"),
    ] {
        std::fs::write(path, content).unwrap();
    }
    let (base, requests) = serve(vec![(200, "remote"), (404, "")]).await;
    let remote = format!("{base}/instructions.md");
    let instructions = vec![
        "rules/*.md".to_string(),
        absolute.display().to_string(),
        "~/home.md".to_string(),
        remote.clone(),
        "missing.md".to_string(),
        format!("{base}/missing.md"),
    ];
    let fetched = fetch_remote(&instructions, &HashMap::new()).await;
    let input = DiscoveryInput {
        directory: &directory,
        project_directory: &project,
        home: &root,
        global_config: &root.join("global"),
        project: true,
        global: true,
        claude: true,
        instructions: &instructions,
        remote: &fetched,
    };
    // The unreachable URL and missing file are skipped without making AGENTS.md unavailable.
    let files = discover(&input).unwrap();
    assert_eq!(
        render(&files),
        [
            format!("Instructions from: {}\nagents", agents.display()),
            format!("Instructions from: {}\nfirst", first.display()),
            format!("Instructions from: {}\nsecond", second.display()),
            format!("Instructions from: {}\nabsolute", absolute.display()),
            format!("Instructions from: {}\nhome", home_file.display()),
            format!("Instructions from: {remote}\nremote"),
        ]
        .join("\n\n")
    );
    std::fs::write(&first, "changed").unwrap();
    let files = discover(&input).unwrap();
    assert_eq!(files[1].content, "changed");
    // File rescans reuse fetched URLs instead of requesting them again.
    assert_eq!(requests.lock().len(), 2);
}

// "reloads configured sources on config updates and keeps the last fetched URL"
#[tokio::test]
async fn keeps_the_last_fetched_url_when_a_refetch_fails() {
    let (base, _) = serve(vec![(200, "remote"), (500, "")]).await;
    let remote = format!("{base}/instructions.md");
    let sources = vec![remote.clone()];
    let first = fetch_remote(&sources, &HashMap::new()).await;
    assert_eq!(first[&remote].content, "remote");
    let second = fetch_remote(&sources, &first).await;
    assert_eq!(second[&remote].content, "remote");
    // A URL that is no longer configured is dropped.
    assert!(fetch_remote(&[], &second).await.is_empty());
}

#[test]
fn relative_patterns_use_the_global_directory_without_project_discovery() {
    let tmp = tempfile::tempdir().unwrap();
    let root = resolve(tmp.path());
    std::fs::create_dir_all(root.join("global/docs")).unwrap();
    std::fs::write(root.join("global/docs/a.md"), "global").unwrap();
    std::fs::create_dir_all(root.join("project/docs")).unwrap();
    std::fs::write(root.join("project/docs/a.md"), "project").unwrap();
    let instructions = vec!["docs/*.md".to_string()];
    let (project_dir, global_dir) = (root.join("project"), root.join("global"));
    let empty = HashMap::new();
    let input = |project: bool, global: bool| DiscoveryInput {
        directory: &project_dir,
        project_directory: &project_dir,
        home: Path::new("/nonexistent-home"),
        global_config: &global_dir,
        project,
        global,
        claude: true,
        instructions: &instructions,
        remote: &empty,
    };
    let contents = |files: Vec<File>| files.into_iter().map(|f| f.content).collect::<Vec<_>>();
    assert_eq!(
        contents(discover(&input(true, true)).unwrap()),
        vec!["project"]
    );
    assert_eq!(
        contents(discover(&input(false, true)).unwrap()),
        vec!["global"]
    );
    // Configured entries are explicit requests: they load with both discovery scopes off.
    assert!(discover(&input(false, false)).unwrap().is_empty());
    let absolute = vec![root.join("global/docs/*.md").display().to_string()];
    let files = discover(&DiscoveryInput {
        instructions: &absolute,
        ..input(false, false)
    })
    .unwrap();
    assert_eq!(contents(files), vec!["global"]);
}

#[test]
fn glob_scan_matches_like_npm_glob() {
    let tmp = tempfile::tempdir().unwrap();
    let root = resolve(tmp.path());
    for file in [
        "a.md",
        ".hidden.md",
        "b.txt",
        "docs/c.md",
        "docs/deep/d.md",
        ".dot/e.md",
    ] {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "x").unwrap();
    }
    let names = |pattern: &str| {
        glob_scan(&root, pattern)
            .into_iter()
            .map(|p| {
                p.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(names("*.md"), vec![".hidden.md", "a.md"]);
    assert_eq!(
        names("**/*.md"),
        vec![
            ".dot/e.md",
            ".hidden.md",
            "a.md",
            "docs/c.md",
            "docs/deep/d.md"
        ]
    );
    assert_eq!(names("docs/**"), vec!["docs/c.md", "docs/deep/d.md"]);
    assert_eq!(names("{a,b}.*"), vec!["a.md", "b.txt"]);
    assert_eq!(names("docs"), Vec::<String>::new());
}

// "skips discovered files a sandbox denies and keeps the rest available"
#[cfg(unix)]
#[test]
fn skips_discovered_files_a_sandbox_denies_and_keeps_the_rest_available() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = resolve(tmp.path());
    let packages = root.join("repo/packages");
    std::fs::create_dir_all(&packages).unwrap();
    let denied = root.join("repo/AGENTS.md");
    std::fs::write(&denied, "root").unwrap();
    std::fs::write(packages.join("AGENTS.md"), "package").unwrap();
    std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&denied).is_ok() {
        return; // running as root
    }
    let files = discover(&DiscoveryInput {
        directory: &packages,
        project_directory: &root.join("repo"),
        home: Path::new("/nonexistent-home"),
        global_config: Path::new("/nonexistent-config"),
        project: true,
        global: true,
        claude: true,
        instructions: &[],
        remote: &HashMap::new(),
    })
    .unwrap();
    assert_eq!(
        render(&files),
        format!(
            "Instructions from: {}\npackage",
            packages.join("AGENTS.md").display()
        )
    );
}

// instruction-discovery.test.ts "falls back to CLAUDE.md where no AGENTS.md exists" (2.3.1, #64474, #64533).
#[test]
fn falls_back_to_claude_md_where_no_agents_md_exists() {
    let tmp = tempfile::tempdir().unwrap();
    let root = resolve(tmp.path());
    let global = root.join("global");
    let home = root.join("home");
    let project = home.join("repo");
    let directory = project.join("packages").join("core");
    let claude_global = home.join(".claude").join("CLAUDE.md");
    let project_agents = project.join("AGENTS.md");
    let package_claude = directory.join("CLAUDE.md");
    std::fs::create_dir_all(claude_global.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(&claude_global, "claude global").unwrap();
    std::fs::write(&project_agents, "project agents").unwrap();
    std::fs::write(project.join("CLAUDE.md"), "project claude").unwrap();
    std::fs::write(&package_claude, "package claude").unwrap();
    let load = |claude: bool| {
        render(
            &discover(&DiscoveryInput {
                directory: &directory,
                project_directory: &project,
                home: &home,
                global_config: &global,
                project: true,
                global: true,
                claude,
                instructions: &[],
                remote: &HashMap::new(),
            })
            .unwrap(),
        )
    };
    assert_eq!(
        load(true),
        [
            format!(
                "Instructions from: {}\nclaude global",
                claude_global.display()
            ),
            format!(
                "Instructions from: {}\npackage claude",
                package_claude.display()
            ),
            format!(
                "Instructions from: {}\nproject agents",
                project_agents.display()
            ),
        ]
        .join("\n\n")
    );
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(global.join("AGENTS.md"), "global agents").unwrap();
    let preferred = load(true);
    assert!(preferred.contains(&format!(
        "Instructions from: {}\nglobal agents",
        global.join("AGENTS.md").display()
    )));
    assert!(!preferred.contains("claude global"));
    let disabled = load(false);
    assert!(!disabled.contains("CLAUDE.md"));
    assert!(disabled.contains(&format!(
        "Instructions from: {}\nproject agents",
        project_agents.display()
    )));
}
