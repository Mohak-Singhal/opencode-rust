//! v2.4.6 `fix(core): dial Dropbox MCP without the codemode query` (#68582), upstream `test/mcp-target.test.ts`.

use crate::connection::rejects_unknown_query;
use url::Url;

#[test]
fn dropbox_mcp_is_dialed_without_the_codemode_query() {
    assert!(rejects_unknown_query(
        &Url::parse("https://mcp.dropbox.com/mcp").unwrap()
    ));
    assert!(!rejects_unknown_query(
        &Url::parse("https://mcp.dropbox.com.evil.example/mcp").unwrap()
    ));
    assert!(!rejects_unknown_query(
        &Url::parse("https://dropbox.com/mcp").unwrap()
    ));
}
