use super::*;
use serde_json::json;

// session-title.test.ts (#62267): Responses mark commentary text blocks by `phase`, which a title leaves out.
#[test]
fn commentary_phases() {
    let meta = |phase: serde_json::Value| -> oc_ai::ProviderMetadata {
        json!({"openai": {"phase": phase}})
            .as_object()
            .unwrap()
            .clone()
    };
    let mut commentary = std::collections::HashSet::new();
    phase(
        &mut commentary,
        "a",
        Some(&meta(json!("commentary"))),
        "openai",
    );
    phase(
        &mut commentary,
        "b",
        Some(&meta(json!("final_answer"))),
        "openai",
    );
    phase(
        &mut commentary,
        "c",
        Some(&meta(json!("commentary"))),
        "other",
    );
    assert_eq!(commentary.iter().collect::<Vec<_>>(), [&"a".to_string()]);
    // A later `final_answer` or `null` phase clears it; a missing one keeps it.
    phase(&mut commentary, "a", None, "openai");
    assert!(commentary.contains("a"));
    phase(
        &mut commentary,
        "a",
        Some(&meta(serde_json::Value::Null)),
        "openai",
    );
    assert!(commentary.is_empty());
}

// session-title.test.ts: which variant of the primary model titles a session without a small model.
#[test]
fn primary_variant_selection() {
    // "uses the primary model at its lowest variant without a small model"
    assert_eq!(
        lower_of(&["none", "low", "high"], Some("high")).as_deref(),
        Some("none")
    );
    // "falls back to the selected primary variant when the lowest variant fails": low ranks below high.
    assert_eq!(
        lower_of(&["low", "high"], Some("high")).as_deref(),
        Some("low")
    );
    // "uses the selected primary variant when no lower variant exists"
    assert_eq!(lower_of(&["high", "max"], Some("high")), None);
    // "keeps the primary default variant instead of a low variant that may enable reasoning"
    assert_eq!(lower_of(&["low", "high"], None), None);
    // "uses the primary none variant from its default variant"
    assert_eq!(
        lower_of(&["none", "low", "high"], None).as_deref(),
        Some("none")
    );
    // `low` ranked above the selection is not lower.
    assert_eq!(lower_of(&["high", "low"], Some("high")), None);
    // The agent and small models take the first minimal variant they have.
    assert_eq!(
        minimal_of(&["high", "minimal", "low"]).as_deref(),
        Some("minimal")
    );
    assert_eq!(minimal_of(&["low"]).as_deref(), Some("low"));
    assert_eq!(minimal_of(&["high"]), None);
}

fn msg(v: serde_json::Value) -> Message {
    serde_json::from_value(v).unwrap()
}

#[test]
fn title_inputs() {
    assert_eq!(
        message_prompt("fix the bug"),
        "Here is the first message of the conversation:\n\n<message>\nfix the bug\n</message>\n\nReply with only the title."
    );
    let first =
        msg(json!({"type": "user", "id": "u1", "time": {"created": 1}, "text": "fix the bug"}));
    let answer = msg(json!({
        "type": "assistant", "id": "a1", "time": {"created": 1}, "agent": "build",
        "model": {"id": "m", "providerID": "p"},
        "content": [{"type": "reasoning", "text": "hmm"}, {"type": "text", "text": "  Done.  "}, {"type": "text", "text": " "}]
    }));
    let later =
        msg(json!({"type": "user", "id": "u2", "time": {"created": 1}, "text": " now the docs\n"}));
    // Only the original request when nothing followed it.
    assert_eq!(
        conversation_text("u1", "fix the bug", std::slice::from_ref(&first)),
        "Here is the conversation so far:\n\n<conversation>\nOriginal request:\nfix the bug\n</conversation>\n\nReply with only the title."
    );
    assert_eq!(
        conversation_text(
            "u1",
            "fix the bug",
            &[first.clone(), answer.clone(), later.clone()]
        ),
        "Here is the conversation so far:\n\n<conversation>\nOriginal request:\nfix the bug\n\nRecent conversation:\nAssistant: Done.\n\nUser: now the docs\n</conversation>\n\nReply with only the title."
    );
    // The first message is cut to 2,000 characters and the newest conversation fills the rest of 8,000.
    let long_first = "f".repeat(3_000);
    let long_later = msg(
        json!({"type": "user", "id": "u2", "time": {"created": 1}, "text": "x".repeat(10_000)}),
    );
    let text = conversation_text("u1", &long_first, &[long_later]);
    assert!(text.contains(&format!("Original request:\n{}\n\n", "f".repeat(2_000))));
    assert!(!text.contains(&"f".repeat(2_001)));
    assert_eq!(text.encode_utf16().count(), MAX_CONTEXT_LENGTH);
}

/// session-title.test.ts "keeps the clipped regeneration context well formed" (2.3.1, #63967): both cuts fall
/// inside an emoji, and neither keeps half of it.
#[test]
fn clipped_regeneration_context_keeps_whole_characters() {
    let first = format!("x{}", "😀".repeat(1_500));
    let later = msg(
        json!({"type": "user", "id": "u2", "time": {"created": 1}, "text": format!("x{}", "😀".repeat(5_000))}),
    );
    let text = conversation_text("u1", &first, &[later]);
    let length = text.encode_utf16().count();
    assert!(length <= 8_000 && length > 7_900, "{length}");
    assert!(text.contains(&format!("Original request:\nx{}\n\n", "😀".repeat(999))));
}

/// "clips a long generated title without splitting an emoji after N letters" (2.3.1, #63967).
#[test]
fn clips_a_long_title_without_splitting_an_emoji() {
    for (prefix, stored) in [
        (95, format!("{}😀...", "a".repeat(95))),
        (96, format!("{}...", "a".repeat(96))),
        (97, format!("{}...", "a".repeat(97))),
    ] {
        assert_eq!(
            truncate(&format!("{}😀{}", "a".repeat(prefix), "b".repeat(20))),
            stored
        );
    }
}
