//! Unit tests for `http`.

use super::headers::header_get;
use super::*;

#[test]
fn sse_parsing() {
    let mut parser = SseParser::default();
    let mut events = parser.push(b"id: 1\ndata:\n\nevent: message\ndata: {\"a\"");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id.as_deref(), Some("1"));
    assert_eq!(events[0].data, "");
    events = parser.push(b":1}\r\ndata: x\r\n\r\nretry: 500\n\n");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event, "message");
    assert_eq!(events[0].data, "{\"a\":1}\nx");
    assert_eq!(events[0].id.as_deref(), Some("1"));
    assert!(parser.push(b"").is_empty());
}

#[test]
fn header_helpers() {
    let mut headers: Headers = vec![("Accept".into(), "Text/Plain, application/json".into())];
    merge_accept(&mut headers, &["application/json", "text/event-stream"]);
    assert_eq!(
        header_get(&headers, "accept"),
        Some("text/plain, application/json, text/event-stream")
    );
    assert_eq!(encode_param_value("plain"), "plain");
    assert_eq!(encode_param_value(" x"), "=?base64?IHg=?=");
    assert_eq!(
        media_type(Some("Application/JSON; charset=utf-8")).as_deref(),
        Some("application/json")
    );
}

#[test]
fn insufficient_scope_needs_a_login() {
    let mut headers = reqwest::header::HeaderMap::new();
    assert!(insufficient_scope(&headers).is_ok());
    headers.insert(
        "www-authenticate",
        r#"Bearer error="insufficient_scope", scope="admin""#
            .parse()
            .unwrap(),
    );
    match insufficient_scope(&headers) {
        Err(McpError::InsufficientScope(message)) => {
            assert_eq!(message, r#"Insufficient scope: required "admin""#)
        }
        other => panic!("{other:?}"),
    }
    headers.insert(
        "www-authenticate",
        r#"Bearer error="insufficient_scope""#.parse().unwrap(),
    );
    assert_eq!(
        insufficient_scope(&headers).unwrap_err().to_string(),
        "Insufficient scope"
    );
}
