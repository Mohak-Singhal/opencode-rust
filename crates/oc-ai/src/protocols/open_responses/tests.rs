//! Unit tests for `crate::protocols::open_responses`.

use super::lower::lower_messages;
use super::*;

#[test]
fn replayed_function_calls_are_marked_completed() {
    let model = crate::providers::language_model("openai", "gpt-4o", &Object::new())
        .expect("OpenAI model route");
    let request = LLMRequest::new(model).message(Message::assistant(vec![ContentPart::ToolCall(
        ToolCallPart {
            id: "call_1".into(),
            name: "read".into(),
            namespace: None,
            input: json!({"filePath":"README.md"}),
            provider_executed: None,
            cache: None,
            metadata: None,
            provider_metadata: None,
        },
    )]));
    let lowered = lower_messages(&request, &Adapter::base(), None).expect("lower request");
    assert_eq!(lowered.len(), 1);
    assert_eq!(lowered[0]["type"], "function_call");
    assert_eq!(lowered[0]["status"], "completed");
    assert_eq!(lowered[0]["call_id"], "call_1");
}

#[test]
fn decoding_removes_null_fields_and_invalid_usage_counts() {
    let decoded = decode_event(json!({
        "type": "response.completed",
        "delta": null,
        "response": {
            "id": null,
            "usage": {
                "input_tokens": "invalid",
                "output_tokens": 7,
                "input_tokens_details": {"cached_tokens": null, "cache_write_tokens": 2}
            }
        }
    }));
    assert!(decoded.get("delta").is_none());
    assert!(decoded["response"].get("id").is_none());
    let usage = &decoded["response"]["usage"];
    assert!(usage.get("input_tokens").is_none());
    assert_eq!(usage["output_tokens"], 7);
    assert!(usage["input_tokens_details"].get("cached_tokens").is_none());
    assert_eq!(usage["input_tokens_details"]["cache_write_tokens"], 2);
}

#[test]
fn stream_emits_text_lifecycle_and_final_usage() {
    let model = crate::providers::language_model("openai", "gpt-4o", &Object::new())
        .expect("OpenAI model route");
    let request = LLMRequest::new(model);
    let mut parser = ResponsesParser::new(&request, &Adapter::base());
    let mut events = Vec::new();
    for frame in [
        json!({"type":"response.output_item.added", "output_index":0, "item":{"id":"msg_1", "type":"message"}}),
        json!({"type":"response.output_text.delta", "item_id":"msg_1", "delta":"Hello"}),
        json!({"type":"response.output_text.done", "item_id":"msg_1", "text":"Hello"}),
        json!({"type":"response.completed", "response":{"id":"resp_1", "usage":{"input_tokens":10, "output_tokens":3, "input_tokens_details":{"cached_tokens":4}}}}),
    ] {
        events.extend(parser.handle(&frame).expect("valid stream frame"));
    }
    assert!(events.iter().any(
        |e| matches!(e, LLMEvent::TextDelta { id, text, .. } if id == "msg_1" && text == "Hello")
    ));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, LLMEvent::TextEnd { id, .. } if id == "msg_1"))
    );
    let usage = events
        .iter()
        .find_map(LLMEvent::usage)
        .expect("terminal usage");
    assert_eq!(usage.input_tokens, Some(10));
    assert_eq!(usage.output_tokens, Some(3));
    assert_eq!(usage.cache_read_input_tokens, Some(4));
    assert_eq!(usage.non_cached_input_tokens, Some(6));
}
