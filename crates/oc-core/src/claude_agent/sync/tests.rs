//! Unit tests for `claude_agent::sync`.

use super::*;

fn user(text: &str) -> Value {
    json!({ "role": "user", "content": [{ "type": "text", "text": text }] })
}
fn assistant(text: &str) -> Value {
    json!({ "role": "assistant", "content": [{ "type": "text", "text": text }] })
}
fn past() -> Vec<Value> {
    vec![user("First marker"), assistant("COPPER-OTTER")]
}
fn checkpoints(prompt: &[Value]) -> Vec<Checkpoint> {
    groups(prompt, &[])
        .into_iter()
        .map(|g| Checkpoint {
            hash: g.hash,
            claude_message_id: None,
        })
        .collect()
}
fn record() -> Record {
    Record {
        claude_session_id: "claude-a".into(),
        history: Some(checkpoints(&past())),
        interrupted: None,
    }
}
fn cat(parts: &[&[Value]]) -> Vec<Value> {
    parts.iter().flat_map(|p| p.iter().cloned()).collect()
}
fn d(kind: DecisionKind, start: usize) -> Decision {
    Decision { kind, start }
}

#[test]
fn interrupted_reply_continues_after_the_submitted_input() {
    let input = cat(&[&past(), &[user("List animals")]]);
    let saved = Record {
        claude_session_id: "claude-a".into(),
        history: Some(checkpoints(&input)),
        interrupted: Some(true),
    };
    assert_eq!(
        decide(
            &cat(&[&input, &[assistant("1. Ot"), user("Stop")]]),
            Some(&saved)
        ),
        d(DecisionKind::Continue, 4)
    );
    assert_eq!(
        decide(&cat(&[&input, &[user("Stop")]]), Some(&saved)),
        d(DecisionKind::Continue, 3)
    );
    assert_eq!(
        decide(
            &cat(&[
                &input,
                &[
                    assistant("1. Ot"),
                    user("Other model"),
                    assistant("New answer"),
                    user("Back")
                ]
            ]),
            Some(&saved)
        ),
        d(DecisionKind::CatchUp, 4)
    );
    let edited = vec![
        past()[0].clone(),
        assistant("Edited"),
        input[2].clone(),
        user("Stop"),
    ];
    assert_eq!(decide(&edited, Some(&saved)).kind, DecisionKind::Changed);
}

#[test]
fn branches_only_at_a_matching_checkpoint() {
    let history = cat(&[
        &past(),
        &[
            user("Read two files"),
            json!({ "role": "assistant", "content": [
                { "type": "tool-call", "toolCallId": "a", "toolName": "read", "input": { "path": "a" } },
                { "type": "tool-call", "toolCallId": "b", "toolName": "read", "input": { "path": "b" } },
            ] }),
            json!({ "role": "tool", "content": [{ "type": "tool-result", "toolCallId": "a", "toolName": "read", "output": { "type": "text", "value": "A" } }] }),
            json!({ "role": "tool", "content": [{ "type": "tool-result", "toolCallId": "b", "toolName": "read", "output": { "type": "text", "value": "B" } }] }),
            assistant("Read both"),
        ],
    ]);
    let saved = Record {
        claude_session_id: "source".into(),
        history: Some(
            groups(&history, &[])
                .into_iter()
                .enumerate()
                .map(|(i, g)| Checkpoint {
                    hash: g.hash,
                    claude_message_id: Some(format!("uuid-{i}")),
                })
                .collect(),
        ),
        interrupted: None,
    };
    assert!(boundary(&history[..1], Some(&saved)).is_none());
    assert_eq!(
        boundary(&history[..3], Some(&saved)).unwrap().message_id,
        "uuid-1"
    );
    assert_eq!(
        boundary(&history[..4], Some(&saved)).unwrap().message_id,
        "uuid-2"
    );
    assert_eq!(
        boundary(&history[..5], Some(&saved)).unwrap().message_id,
        "uuid-2"
    );
    assert_eq!(
        boundary(&history, Some(&saved)).unwrap().message_id,
        "uuid-6"
    );
    let edited = cat(&[&[user("Edited source")], &history[1..]]);
    assert!(boundary(&edited, Some(&saved)).is_none());
    let no_boundary = Record {
        history: Some(
            saved
                .history()
                .iter()
                .map(|c| Checkpoint {
                    hash: c.hash.clone(),
                    claude_message_id: None,
                })
                .collect(),
        ),
        ..saved.clone()
    };
    assert!(boundary(&history, Some(&no_boundary)).is_none());
}

#[test]
fn chooses_all_four_cases() {
    let r = record();
    assert_eq!(
        decide(&cat(&[&past(), &[user("Next")]]), Some(&r)),
        d(DecisionKind::Continue, 2)
    );
    assert_eq!(
        decide(
            &cat(&[
                &past(),
                &[user("Other model"), assistant("LILAC-HERON"), user("Next")]
            ]),
            Some(&r)
        ),
        d(DecisionKind::CatchUp, 2)
    );
    assert_eq!(
        decide(
            &[past()[0].clone(), assistant("Edited"), user("Next")],
            Some(&r)
        ),
        d(DecisionKind::Changed, 0)
    );
    assert_eq!(
        decide(&[past()[0].clone(), user("Undo")], Some(&r)).kind,
        DecisionKind::Fresh
    );
    assert_eq!(
        decide(&[past()[0].clone()], Some(&r)).kind,
        DecisionKind::Changed
    );
    assert_eq!(
        decide(&[user("Compacted summary"), user("Next")], Some(&r)).kind,
        DecisionKind::Fresh
    );
    let old = Record {
        claude_session_id: "old".into(),
        history: None,
        interrupted: None,
    };
    assert_eq!(
        decide(&cat(&[&past(), &[user("Next")]]), Some(&old)).kind,
        DecisionKind::Fresh
    );
}

#[test]
fn ignores_thinking_metadata_and_reordered_user_notes() {
    let original = cat(&[&[user("Plan reminder")], &past()]);
    let changed = vec![
        past()[0].clone(),
        user("Plan reminder"),
        json!({ "role": "assistant", "content": [
            { "type": "reasoning", "text": "Private reasoning" },
            { "type": "text", "text": "COPPER-", "providerOptions": { "another": { "signature": "opaque" } } },
            { "type": "text", "text": "OTTER" },
        ] }),
    ];
    let hashes = |p: &[Value]| {
        groups(p, &[])
            .into_iter()
            .map(|g| g.hash)
            .collect::<Vec<_>>()
    };
    assert_eq!(hashes(&changed), hashes(&original));
    assert_ne!(
        hashes(&cat(&[&[user("Changed reminder")], &past()])),
        hashes(&original)
    );
}

#[test]
fn tool_inputs_compare_independent_of_key_order() {
    let mut prompt = vec![
        json!({ "role": "assistant", "content": [{ "type": "tool-call", "toolCallId": "call-a", "toolName": "read", "input": { "path": "image.png", "offset": 1 } }] }),
        json!({ "role": "tool", "content": [{ "type": "tool-result", "toolCallId": "call-a", "toolName": "read", "output": { "type": "text", "value": "Image follows" } }] }),
        json!({ "role": "user", "content": [
            { "type": "text", "text": "Attached media from tool result:" },
            { "type": "file", "mediaType": "image/png", "data": { "$bytes": "AQI=" } },
        ] }),
    ];
    let first = groups(&prompt, &[]);
    assert_eq!(
        first.iter().map(|g| g.role.as_str()).collect::<Vec<_>>(),
        ["assistant", "tool"]
    );
    assert_eq!(first[1].end, 3);
    prompt[0] = json!({ "role": "assistant", "content": [{ "type": "tool-call", "toolCallId": "call-a", "toolName": "read", "input": { "offset": 1, "path": "image.png" } }] });
    prompt[2] = json!({ "role": "user", "content": [
        { "type": "text", "text": "Attached media from tool result:" },
        { "type": "file", "mediaType": "image/png", "data": "AQI=" },
    ] });
    assert_eq!(groups(&prompt, &[]), first);
    prompt[1] = json!({ "role": "tool", "content": [{ "type": "tool-result", "toolCallId": "call-a", "toolName": "read", "output": { "type": "text", "value": "Edited output" } }] });
    assert_ne!(groups(&prompt, &[])[1].hash, first[1].hash);
}

#[test]
fn catch_up_includes_only_missed_turns() {
    let prompt = cat(&[
        &past(),
        &[
            user("Other model"),
            assistant("LILAC-HERON"),
            user("What happened?"),
        ],
    ]);
    let blocks = catch_up(&prompt, 2).unwrap();
    let text = serde_json::to_string(&blocks).unwrap();
    assert!(!text.contains("COPPER-OTTER"));
    assert!(text.contains("LILAC-HERON"));
    assert_eq!(
        blocks[blocks.len() - 2],
        json!({ "type": "text", "text": "</conversation-checkpoint>" })
    );
    assert_eq!(
        blocks[blocks.len() - 1],
        json!({ "type": "text", "text": "What happened?" })
    );
    assert_eq!(
        catch_up(&prompt, 4).unwrap(),
        vec![json!({ "type": "text", "text": "What happened?" })]
    );
}

#[test]
fn catch_up_preserves_tools_images_and_pdfs() {
    let blocks = catch_up(
        &[
            user("Read the files"),
            json!({ "role": "assistant", "content": [
                { "type": "reasoning", "text": "PRIVATE" },
                { "type": "tool-call", "toolCallId": "a", "toolName": "read", "input": { "path": "marker.txt" } },
            ] }),
            json!({ "role": "tool", "content": [{ "type": "tool-result", "toolCallId": "a", "toolName": "read", "output": { "type": "text", "value": "LEMON-IBIS\nSecond line" } }] }),
            json!({ "role": "user", "content": [
                { "type": "text", "text": "Attached media from tool result:" },
                { "type": "file", "mediaType": "image/png", "data": "AQI=" },
                { "type": "file", "mediaType": "application/pdf", "data": "AwQ=" },
            ] }),
            user("Continue"),
        ],
        0,
    )
    .unwrap();
    let text = serde_json::to_string(&blocks).unwrap();
    assert!(text.contains("marker.txt"));
    assert!(text.contains("LEMON-IBIS"));
    assert!(!text.contains("PRIVATE"));
    assert!(blocks.iter().any(|b| b["type"] == "image"));
    assert!(blocks.iter().any(|b| b["type"] == "document"));
    assert_eq!(
        blocks.last().unwrap(),
        &json!({ "type": "text", "text": "Continue" })
    );
}

#[test]
fn record_decoding_is_lenient() {
    assert!(Record::decode(Some(&json!({ "claudeSessionID": 1 }))).is_none());
    assert!(
        Record::decode(Some(
            &json!({ "claudeSessionID": "a", "history": [{ "hash": 1 }] })
        ))
        .is_none()
    );
    let r = Record::decode(Some(
        &json!({ "claudeSessionID": "a", "history": [{ "hash": "h" }], "interrupted": false }),
    ))
    .unwrap();
    assert_eq!(
        serde_json::to_value(&r).unwrap(),
        json!({ "claudeSessionID": "a", "history": [{ "hash": "h" }], "interrupted": false })
    );
}
