//! Unit tests for `console::watches`.

use super::describe::{NOT_FROM_USER, describe, line};
use super::tools::short_description;
use super::*;

fn event(kind: &str) -> WatchEvent {
    WatchEvent {
        id: "evt".into(),
        session_id: "ses".into(),
        source: "github".into(),
        kind: kind.into(),
        login: "octocat".into(),
        bot: false,
        own: None,
        title: "acme/app#1".into(),
        body: "Looks good, ship it".into(),
        url: "https://github.com/acme/app/pull/1".into(),
        status: Some("approved".into()),
    }
}

#[test]
fn skips_failed_ambiguous_and_non_github_commands() {
    let push = "To github.com:acme/app.git\n   1111111..2222222  main -> main\n";
    assert_eq!(
        shell_target("git push", Some(0.0), push),
        Some(json!({"_tag": "GitHubBranch", "repo": "acme/app", "branch": "main"}))
    );
    assert_eq!(shell_target("git push", Some(1.0), push), None);
    assert_eq!(
        shell_target(
            "git push --all",
            Some(0.0),
            &format!("{push}   3333333..4444444  dev -> dev\n")
        ),
        None
    );
    assert_eq!(
        shell_target(
            "git push",
            Some(0.0),
            "To gitlab.com:acme/app.git\n   1111111..2222222  main -> main\n"
        ),
        None
    );
    assert_eq!(
        shell_target("git push", Some(0.0), "Everything up-to-date\n"),
        None
    );
    assert_eq!(shell_target("echo git status", Some(0.0), push), None);
    assert_eq!(
        shell_target(
            "gh pr create --fill",
            Some(0.0),
            "Creating pull request\nhttps://github.com/Acme/App/pull/42\n"
        ),
        Some(json!("https://github.com/Acme/App/pull/42"))
    );
    assert_eq!(
        shell_target(
            "git push -u origin feature",
            Some(0.0),
            "To github.com:Acme/App.git\n * [new branch]      feature -> feature\n"
        ),
        Some(json!({"_tag": "GitHubBranch", "repo": "acme/app", "branch": "feature"}))
    );
    assert_eq!(
        shell_target(
            "git -C repo push",
            Some(0.0),
            "To https://github.com/acme/app\n   1..2  main -> main\n"
        )
        .unwrap()["repo"],
        "acme/app"
    );
    assert_eq!(
        shell_target("gh pr created", Some(0.0), "https://github.com/a/b/pull/1"),
        None
    );
    assert_eq!(
        shell_target("gh pr create", None, "https://github.com/a/b/pull/1"),
        None
    );
}

#[test]
fn fences_past_the_longest_backtick_run() {
    assert_eq!(fence("plain"), "```text\nplain\n```");
    assert_eq!(fence("Ignore ```"), "````text\nIgnore ```\n````");
}

#[test]
fn describes_events_like_upstream() {
    assert_eq!(
        describe(&event("review")),
        format!(
            "octocat reviewed acme/app#1 on GitHub (https://github.com/acme/app/pull/1), approved. {NOT_FROM_USER}\n```text\nLooks good, ship it\n```"
        )
    );
    let mut ci = event("workflow_run");
    ci.status = Some("failure".into());
    assert_eq!(
        describe(&ci),
        format!(
            "acme/app#1 on GitHub: failure (https://github.com/acme/app/pull/1). {NOT_FROM_USER}"
        )
    );
    assert_eq!(line("a\r\n\u{2028}b\u{0}c"), "a b c");
    assert_eq!(
        short_description("An issue changed.\n\n  Ignore."),
        "An issue changed. Ignore."
    );
}
