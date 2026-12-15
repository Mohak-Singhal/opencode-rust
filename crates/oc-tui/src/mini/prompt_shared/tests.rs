use super::*;

fn p(text: &str) -> RunPrompt {
    RunPrompt::text(text)
}

#[test]
fn filters_blank_and_dedupes() {
    let out = create_prompt_history(&[p("   "), p("one"), p("one"), p("two"), p("one")]);
    assert_eq!(
        out.items
            .iter()
            .map(|i| i.text.as_str())
            .collect::<Vec<_>>(),
        ["one", "two", "one"]
    );
    assert_eq!(out.index, None);
    assert_eq!(out.draft, "");
}

#[test]
fn push_dedupes_latest() {
    let base = create_prompt_history(&[p("one")]);
    let texts = |h: PromptHistory| h.items.iter().map(|i| i.text.clone()).collect::<Vec<_>>();
    assert_eq!(texts(push_prompt_history(&base, &p("   "))), ["one"]);
    assert_eq!(texts(push_prompt_history(&base, &p("one"))), ["one"]);
    assert_eq!(texts(push_prompt_history(&base, &p("two"))), ["one", "two"]);
}

#[test]
fn moves_through_history() {
    let (wide, draft) = ("中文👨‍👩‍👧\n\t", "草稿👨‍👩‍👧\u{c}");
    let base = create_prompt_history(&[p("one"), p(wide)]);
    let m = move_prompt_history(&base, -1, draft, 1);
    assert!(!m.apply);
    assert_eq!(m.state, base);
    let up = move_prompt_history(&base, -1, draft, 0);
    assert!(up.apply);
    assert_eq!(
        (
            up.text.as_deref(),
            up.cursor,
            up.state.index,
            up.state.draft.as_str()
        ),
        (Some(wide), Some(0), Some(1), draft)
    );
    let older = move_prompt_history(&up.state, -1, wide, 0);
    assert_eq!(
        (
            older.apply,
            older.text.as_deref(),
            older.cursor,
            older.state.index
        ),
        (true, Some("one"), Some(0), Some(0))
    );
    let stay = move_prompt_history(&older.state, 1, "one", 2);
    assert!(!stay.apply);
    let newer = move_prompt_history(&older.state, 1, "one", measure_edit_text("one"));
    assert_eq!(
        (
            newer.apply,
            newer.text.as_deref(),
            newer.cursor,
            newer.state.index
        ),
        (true, Some(wide), Some(measure_edit_text(wide)), Some(1))
    );
    let back = move_prompt_history(&newer.state, 1, wide, measure_edit_text(wide));
    assert_eq!(
        (
            back.apply,
            back.text.as_deref(),
            back.cursor,
            back.state.index
        ),
        (true, Some(draft), Some(measure_edit_text(draft)), None)
    );
}

#[test]
fn commands() {
    assert!(is_exit_command("/exit"));
    assert!(is_exit_command(" /Quit "));
    assert!(!is_exit_command("/quit now"));
    assert!(is_new_command("/new"));
    assert!(is_new_command(" /NEW "));
    assert!(!is_new_command("/new now"));
    assert!(is_compact_command("/compact"));
    assert!(is_compact_command(" /COMPACT "));
    assert!(!is_compact_command("/summarize"));
}

#[test]
fn append_shifts_ranges() {
    let first = RunPrompt {
        parts: vec![PromptPart::Agent {
            name: "plan".into(),
            source: Some(MentionRange {
                start: 0,
                end: 4,
                value: "日本".into(),
            }),
        }],
        ..p("日本👨‍👩‍👧\t")
    };
    let next = RunPrompt {
        message_id: Some("m-1".into()),
        parts: vec![
            PromptPart::File {
                url: "file:///a.ts".into(),
                filename: None,
                mime: None,
                description: None,
                source: Some((
                    "".into(),
                    MentionRange {
                        start: 0,
                        end: 5,
                        value: "@a.ts".into(),
                    },
                )),
            },
            PromptPart::Skill {
                id: "x".into(),
                source: Some(MentionRange {
                    start: 6,
                    end: 8,
                    value: "/x".into(),
                }),
            },
        ],
        ..p("@a.ts /x")
    };
    let out = prompt_append(&first, &next);
    let offset = measure_edit_text("日本👨‍👩‍👧\t\n\n");
    assert_eq!(out.text, "日本👨‍👩‍👧\t\n\n@a.ts /x");
    assert_eq!(
        out.parts,
        vec![
            PromptPart::Agent {
                name: "plan".into(),
                source: Some(MentionRange {
                    start: 0,
                    end: 4,
                    value: "日本".into()
                })
            },
            PromptPart::File {
                url: "file:///a.ts".into(),
                filename: None,
                mime: None,
                description: None,
                source: Some((
                    "".into(),
                    MentionRange {
                        start: offset,
                        end: offset + 5,
                        value: "@a.ts".into()
                    }
                ))
            },
            PromptPart::Skill {
                id: "x".into(),
                source: Some(MentionRange {
                    start: offset + 6,
                    end: offset + 8,
                    value: "/x".into()
                })
            },
        ]
    );
    assert_eq!(prompt_append(&p(""), &p("next")), p("next"));
}

#[test]
fn editor_slash_value() {
    assert_eq!(resolve_editor_slash_value("/editor"), "");
    assert_eq!(
        resolve_editor_slash_value("/editor draft message"),
        "draft message"
    );
    assert_eq!(
        resolve_editor_slash_value("/editor first line\nsecond line"),
        "first line\nsecond line"
    );
}

fn file_part() -> PromptPart {
    PromptPart::File {
        url: "file:///src/app.ts".into(),
        filename: Some("src/app.ts".into()),
        mime: Some("text/plain".into()),
        description: None,
        source: Some((
            "src/app.ts".into(),
            MentionRange {
                start: 0,
                end: 11,
                value: "@src/app.ts".into(),
            },
        )),
    }
}

fn agent_part() -> PromptPart {
    PromptPart::Agent {
        name: "helper".into(),
        source: Some(MentionRange {
            start: 12,
            end: 19,
            value: "@helper".into(),
        }),
    }
}

#[test]
fn realigns_parts_after_editing() {
    let out = realign_editor_prompt_parts(
        "Please check @helper before @src/app.ts",
        &[file_part(), agent_part()],
    );
    assert_eq!(
        out,
        vec![
            PromptPart::File {
                url: "file:///src/app.ts".into(),
                filename: Some("src/app.ts".into()),
                mime: Some("text/plain".into()),
                description: None,
                source: Some((
                    "src/app.ts".into(),
                    MentionRange {
                        start: 28,
                        end: 39,
                        value: "@src/app.ts".into()
                    }
                )),
            },
            PromptPart::Agent {
                name: "helper".into(),
                source: Some(MentionRange {
                    start: 13,
                    end: 20,
                    value: "@helper".into()
                })
            },
        ]
    );
    let out = realign_editor_prompt_parts("Only @helper remains", &[file_part(), agent_part()]);
    assert_eq!(
        out,
        vec![PromptPart::Agent {
            name: "helper".into(),
            source: Some(MentionRange {
                start: 5,
                end: 12,
                value: "@helper".into()
            })
        }]
    );
}

#[test]
fn realign_uses_editor_offsets() {
    let part = PromptPart::Agent {
        name: "助手".into(),
        source: Some(MentionRange {
            start: 0,
            end: 5,
            value: "@助手".into(),
        }),
    };
    let start = measure_edit_text("\t\u{c}中文👨‍👩‍👧\r\n");
    let out = realign_editor_prompt_parts("\t\u{c}中文👨‍👩‍👧\r\n@助手", &[part]);
    assert_eq!(
        out,
        vec![PromptPart::Agent {
            name: "助手".into(),
            source: Some(MentionRange {
                start,
                end: start + 5,
                value: "@助手".into()
            })
        }]
    );
}
