//! Unit tests for `connection`.

use super::target::resolve_with_home;
use super::*;
use std::path::PathBuf;
use url::Url;

#[test]
fn stdio_cwd_expands_the_host_home() {
    let (dir, home) = (Path::new("/work/project"), Path::new("/home/me"));
    assert_eq!(resolve_with_home(dir, "~", home), PathBuf::from("/home/me"));
    assert_eq!(
        resolve_with_home(dir, "~/tools/../bin", home),
        PathBuf::from("/home/me/bin")
    );
    assert_eq!(
        resolve_with_home(dir, "sub/./x", home),
        PathBuf::from("/work/project/sub/x")
    );
    assert_eq!(
        resolve_with_home(dir, "../other", home),
        PathBuf::from("/work/other")
    );
    assert_eq!(resolve_with_home(dir, "/abs", home), PathBuf::from("/abs"));
    assert_eq!(
        resolve_with_home(dir, "~user/x", home),
        PathBuf::from("/work/project/~user/x")
    );
    assert_eq!(resolve_cwd(dir, None), PathBuf::from("/work/project"));
    assert_eq!(resolve_cwd(dir, Some("")), PathBuf::from("/work/project"));
}

#[test]
fn hosts_that_reject_unknown_query_parameters() {
    for url in [
        "https://gmailmcp.googleapis.com/mcp/v1",
        "https://mcp.zohomcp.com/x",
        "https://zohomcp.eu/x",
        "http://localhost:3845/mcp",
        "http://127.0.0.1:3845/mcp",
        "http://[::1]:3845/mcp",
    ] {
        assert!(rejects_unknown_query(&Url::parse(url).unwrap()), "{url}");
    }
    for url in [
        "https://mcp.example.com/mcp",
        "https://googleapis.com.evil.example/x",
        "http://10.0.0.1/mcp",
        "https://notzohomcp.com/x",
    ] {
        assert!(!rejects_unknown_query(&Url::parse(url).unwrap()), "{url}");
    }
}
