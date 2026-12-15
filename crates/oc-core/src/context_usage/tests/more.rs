//! Additional context-usage tests (extracted from `context_usage/tests.rs`).

use super::*;

/// Port of session-context-usage.test.ts "respects compaction boundary, hydrates keepID
/// recent text, and matches live prompt toolsJson length" (adapted: the live selection
/// is supplied directly instead of through a mocked SessionContext service).
#[test]
fn context_usage_compaction_boundary_live_prompt_and_tools_text() {
    let db = Database::memory().unwrap();
    seed_session(&db, "ses_slim_live_comp");
    insert_msg(
        &db,
        "ses_slim_live_comp",
        1,
        "msg_old",
        "user",
        json!({"text": "Ancient pre-compaction message.", "time": {"created": T0}}),
    );
    insert_msg(
        &db,
        "ses_slim_live_comp",
        2,
        "msg_kept",
        "user",
        json!({"text": "Kept tail note for recent-context.", "time": {"created": T0 + 1}}),
    );
    insert_msg(
        &db,
        "ses_slim_live_comp",
        3,
        "msg_cmp",
        "compaction",
        json!({
            "status": "completed",
            "reason": "auto",
            "summary": "Earlier work completed.",
            "metadata": {"keepID": "msg_kept"},
            "time": {"created": T0 + 2},
        }),
    );
    insert_msg(
        &db,
        "ses_slim_live_comp",
        4,
        "msg_u2",
        "user",
        json!({"text": "Continue.", "time": {"created": T0 + 3}}),
    );

    let live = LivePrompt {
        agent_id: "build".into(),
        agent_system: None,
        rendered: vec![(
            "core/instructions".into(),
            "Instructions from: /home/dev/.config/opencode/AGENTS.md\nGlobal\n\nInstructions from: /project/AGENTS.md\nLocal".into(),
        )],
        tools: vec![
            LiveTool {
                name: "execute".into(),
                description: "Run JS".into(),
                input_schema: json!({"type": "object"}),
            },
            LiveTool {
                name: "skill".into(),
                description: "Load skill".into(),
                input_schema: json!({"type": "object"}),
            },
        ],
    };
    let usage = get(
        &db,
        &paths(),
        Input {
            session_id: "ses_slim_live_comp".into(),
            top_items: None,
            include_text: true,
        },
        Some(live.clone()),
        None,
        None,
    )
    .unwrap();
    let raw = raw(
        &db,
        &paths(),
        RawInput {
            session_id: "ses_slim_live_comp".into(),
            include_prompt: true,
        },
        Some(live),
        None,
    )
    .unwrap();

    assert!(usage.compacted);
    assert_eq!(usage.compaction_count, 1);
    assert_eq!(usage.prompt.source, PromptSource::Live);
    assert!(!raw.parts.iter().any(|p| {
        p.r#ref
            .as_ref()
            .is_some_and(|r| r.message_id.as_deref() == Some("msg_old"))
    }));
    let cmp_part = raw
        .parts
        .iter()
        .find(|p| {
            p.r#ref
                .as_ref()
                .is_some_and(|r| r.kind == ItemRefKind::Compaction)
        })
        .unwrap();
    assert_eq!(
        cmp_part.r#ref.as_ref().unwrap().message_id.as_deref(),
        Some("msg_cmp")
    );
    assert!(
        cmp_part.chars
            > ("Earlier work completed.".len() + "Kept tail note for recent-context.".len()) as i64,
        "checkpoint carries the kept recent text"
    );
    assert!(usage.buckets.iter().any(|b| b.id == BucketID::AgentsGlobal));
    assert!(usage.buckets.iter().any(|b| b.id == BucketID::AgentsLocal));
    let tools_part = raw.parts.iter().find(|p| p.slot == RawSlot::Tools).unwrap();
    assert_eq!(tools_part.r#ref.as_ref().unwrap().kind, ItemRefKind::Tools);
    assert_eq!(
        tools_part.chars,
        js_len(tools_part.text.as_ref().unwrap()) as i64
    );
}

/// Port of session-context-usage.test.ts "fails with Session.NotFoundError for unknown session".
#[test]
fn context_usage_unknown_session_is_not_found() {
    let db = Database::memory().unwrap();
    let err = get(
        &db,
        &paths(),
        Input {
            session_id: "ses_missing".into(),
            top_items: None,
            include_text: false,
        },
        None,
        None,
        None,
    )
    .unwrap_err();
    assert!(matches!(err, Error::NotFound(_)), "{err:?}");
}

/// Port of session-context-usage.test.ts "ignores zero-usage assistant steps and
/// preserves original indices across deduplicated inline media".
#[test]
fn context_usage_zero_steps_and_deduped_media_indices() {
    let db = Database::memory().unwrap();
    seed_session(&db, "ses_slim_zero_dedupe");
    let dup_png = "iVBORw0KGgo=";
    let pdf_data = "JVBERi0xLjQK";
    let u1a = seed_blob(
        &db,
        "ses_slim_zero_dedupe",
        "msg_u1",
        1,
        "image/png",
        2048,
        Some((100, 100)),
    );
    let u1b = seed_blob(
        &db,
        "ses_slim_zero_dedupe",
        "msg_u1",
        1,
        "image/png",
        4096,
        Some((200, 200)),
    );
    let file = |mime: &str, name: &str, extra: Value| {
        let mut f = json!({
            "mime": mime,
            "name": name,
            "source": {"type": "inline"},
        });
        f.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        f
    };
    insert_msg(
        &db,
        "ses_slim_zero_dedupe",
        1,
        "msg_u1",
        "user",
        json!({
            "text": "compare @img.png @pasted.png",
            "files": [
                file("image/png", "img.png", json!({"data": dup_png, "mention": {"text": "@img.png", "start": 8, "end": 16}})),
                file("image/png", "img.png", json!({"data": dup_png, "mention": {"text": "@img.png", "start": 8, "end": 16}})),
                file("image/bmp", "skip.bmp", json!({"data": dup_png})),
                file("application/pdf", "spec.pdf", json!({"data": pdf_data})),
                file("image/png", "pasted.png", json!({"uri": u1a, "mention": {"text": "@pasted.png", "start": 17, "end": 28}})),
                file("image/png", "pasted.png", json!({"uri": u1b, "mention": {"text": "@pasted.png", "start": 17, "end": 28}})),
            ],
            "time": {"created": T0},
        }),
    );
    insert_msg(
        &db,
        "ses_slim_zero_dedupe",
        2,
        "msg_a1",
        "assistant",
        json!({
            "agent": "build",
            "model": {"id": "claude-sonnet-4", "providerID": "anthropic"},
            "finish": "tool-calls",
            "tokens": {"input": 5000, "output": 100, "reasoning": 400, "cache": {"read": 0, "write": 0}},
            "content": [
                {"type": "reasoning", "text": ""},
                {"type": "text", "text": "working"},
            ],
            "time": {"created": T0 + 1, "completed": T0 + 2},
        }),
    );
    insert_msg(
        &db,
        "ses_slim_zero_dedupe",
        3,
        "msg_a2",
        "assistant",
        json!({
            "agent": "build",
            "model": {"id": "claude-sonnet-4", "providerID": "anthropic"},
            "finish": "stop",
            "tokens": {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}},
            "content": [{"type": "text", "text": "done"}],
            "time": {"created": T0 + 3, "completed": T0 + 4},
        }),
    );

    let usage = get(
        &db,
        &paths(),
        Input {
            session_id: "ses_slim_zero_dedupe".into(),
            top_items: None,
            include_text: false,
        },
        None,
        None,
        None,
    )
    .unwrap();
    let raw = raw(
        &db,
        &paths(),
        RawInput {
            session_id: "ses_slim_zero_dedupe".into(),
            include_prompt: false,
        },
        None,
        None,
    )
    .unwrap();
    assert_eq!(usage.through_seq, 3);
    assert_eq!(usage.window.measured, 5000);
    assert_eq!(usage.steps.len(), 1);
    assert_eq!(usage.steps[0].seq, 2);

    let media_parts: Vec<(Option<i64>, String, Option<String>)> = raw
        .parts
        .iter()
        .filter(|p| p.category == BucketID::Media)
        .map(|p| {
            (
                p.r#ref.as_ref().and_then(|r| r.index),
                p.title.clone(),
                p.meta.clone(),
            )
        })
        .collect();
    assert_eq!(
        media_parts,
        vec![
            (
                Some(0),
                "img.png".to_string(),
                Some("image/png".to_string())
            ),
            (
                Some(3),
                "spec.pdf".to_string(),
                Some("application/pdf".to_string())
            ),
            (
                Some(4),
                "pasted.png".to_string(),
                Some("image/png".to_string())
            ),
            (
                Some(5),
                "pasted.png".to_string(),
                Some("image/png".to_string())
            ),
        ]
    );
    assert_eq!(usage.media.count, 4);
}
