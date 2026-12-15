//! Unit tests for `copilot`.

use super::*;
use oc_ai::route::transport::WireRequest;

use oc_ai::catalog::copilot::API_VERSION;

use crate::plugin_request::Kind;

#[test]
fn interaction_headers() {
    let mut headers: IndexMap<String, String> =
        [("x-session-affinity".to_string(), "ses_root".to_string())]
            .into_iter()
            .collect();
    model_request_headers(&mut headers, Kind::Primary, "ses_x", None);
    assert_eq!(headers["X-Interaction-Type"], "conversation-agent");
    assert_eq!(headers["X-Interaction-Id"], "ses_root");
    assert!(!headers.contains_key("x-initiator"));
    let mut child: IndexMap<String, String> =
        [("x-opencode-parent-session-id".to_string(), "p".to_string())]
            .into_iter()
            .collect();
    model_request_headers(&mut child, Kind::Primary, "ses_child", Some("tok".into()));
    assert_eq!(child["Copilot-Session-Token"], "tok");
    assert_eq!(child["X-Interaction-Type"], "conversation-subagent");
    assert_eq!(child["X-Interaction-Id"], "ses_child");
    assert_eq!(child["x-initiator"], "agent");
    assert_eq!(
        interaction_type(Kind::Title, true),
        "conversation-background"
    );
    assert_eq!(
        interaction_type(Kind::Compaction, false),
        "conversation-compaction"
    );
}

#[test]
fn metadata_by_wire_shape() {
    let responses = json!({"input": [{"role": "user", "content": [{"type": "input_image"}]}]});
    assert_eq!(
        request_metadata("http://x/responses", Some(&responses)),
        (false, true)
    );
    let chat =
        json!({"messages": [{"role": "user", "content": "hi"}, {"role": "tool", "content": "x"}]});
    assert_eq!(
        request_metadata("http://x/chat/completions", Some(&chat)),
        (true, false)
    );
    let messages = json!({"messages": [{"role": "user", "content": [{"type": "tool_result", "content": [{"type": "image"}]}]}]});
    assert_eq!(
        request_metadata("http://x/v1/messages", Some(&messages)),
        (true, true)
    );
    let fresh =
        json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]});
    assert_eq!(
        request_metadata("http://x/v1/messages", Some(&fresh)),
        (false, false)
    );
    assert_eq!(
        request_metadata("http://x", Some(&json!([1]))),
        (false, false)
    );
}

#[test]
fn native_route_headers() {
    let mut request = WireRequest {
        url: "http://x/v1/messages".into(),
        method: "POST".into(),
        headers: [
            ("x-api-key".to_string(), "tok".to_string()),
            ("content-type".to_string(), "application/json".to_string()),
        ]
        .into_iter()
        .collect(),
        body: Some(
            json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]})
                .to_string(),
        ),
    };
    http_request(&mut request, "ua");
    assert_eq!(
        serde_json::to_value(&request.headers).unwrap(),
        json!({"content-type": "application/json", "authorization": "Bearer tok", "user-agent": "ua",
               "openai-intent": "conversation-edits", "x-github-api-version": API_VERSION, "x-initiator": "user"})
    );
    // The OpenAI routes send the token as a bearer token.
    let mut chat = WireRequest {
        url: "http://x/chat/completions".into(),
        method: "POST".into(),
        headers: [("authorization".to_string(), "Bearer gho".to_string())].into_iter().collect(),
        body: Some(json!({"messages": [{"role": "user", "content": "hi"}, {"role": "tool", "content": "x"}, {"role": "user", "content": [{"type": "image_url"}]}]}).to_string()),
    };
    http_request(&mut chat, "ua");
    assert_eq!(chat.headers["authorization"], "Bearer gho");
    assert_eq!(chat.headers["x-initiator"], "agent");
    assert_eq!(chat.headers["copilot-vision-request"], "true");
    let mut untouched = WireRequest {
        url: "u".into(),
        method: "POST".into(),
        headers: IndexMap::new(),
        body: None,
    };
    http_request(&mut untouched, "ua");
    assert!(untouched.headers.is_empty());
}
