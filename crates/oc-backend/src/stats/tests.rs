use super::*;

#[test]
fn streaks_and_windows() {
    let days: Vec<String> = [
        "2026-01-01",
        "2026-01-02",
        "2026-01-04",
        "2026-01-05",
        "2026-01-06",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(longest_streak(&days), 3);
    assert_eq!(longest_streak(&[]), 0);
    assert_eq!(windows(0, WINDOW * 2 + 1).len(), 3);
    assert_eq!(windows(5, 5).len(), 0);
    assert_eq!(median(&mut [3.0, 1.0, 2.0, 10.0]), Some(2.5));
}

#[test]
fn timezone_keys() {
    let tz = parse_timezone("America/New_York").unwrap();
    // 2026-01-01T03:00:00Z is still Dec 31 in New York.
    assert_eq!(date_key(&tz, 1_767_236_400_000), "2025-12-31");
    assert_eq!(date_key(&chrono_tz::UTC, 1_767_236_400_000), "2026-01-01");
    assert!(parse_timezone("Not/AZone").is_none());
    assert!(parse_timezone("utc").is_some());
}

/// `session-stats.test.ts` "counts tool calls in both session_part rows and inline content an older build
/// left on one message" (2.2.7).
#[test]
fn counts_tool_calls_in_part_rows_and_inline_content_of_one_message() {
    let db = Database::memory().unwrap();
    let created: i64 = 1_767_348_000_000; // 2026-01-02T10:00:00Z
    let time = json!({"created": created, "completed": created + 1_000});
    let inline = json!({"type": "tool", "id": "call_inline", "name": "edit",
        "state": {"status": "error", "input": {}, "error": {"type": "tool", "message": "failed"}}, "time": time});
    let part = json!({"type": "tool", "id": "call_part", "name": "read",
        "state": {"status": "completed", "input": {}, "content": [{"type": "text", "text": "ok"}]}, "time": time});
    let data = json!({"agent": "build", "model": {"id": "m", "providerID": "p"}, "content": [inline],
        "time": {"created": created, "completed": created + 1_000}});
    db.with(|c| {
        c.execute_batch(
            "INSERT INTO project (id, worktree, name, time_created, time_updated, sandboxes) VALUES ('stats-project', '/stats', 'stats', 0, 0, '[]');
             INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated) VALUES ('ses_stats_root', 'stats-project', 'root', '/stats', 'test', 0, 0);",
        )?;
        c.execute(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES ('msg_stats_hybrid', 'ses_stats_root', 'assistant', 1, ?, ?, ?)",
            rusqlite::params![created, created, data.to_string()],
        )?;
        c.execute(
            "INSERT INTO session_part (message_id, session_id, ordinal, type, call_id, time_created, time_updated, data) VALUES ('msg_stats_hybrid', 'ses_stats_root', 0, 'tool', 'call_part', ?, ?, ?)",
            rusqlite::params![created, created, part.to_string()],
        )
    })
    .unwrap();
    let input = |tools| Input {
        from: Some(1_767_225_600_000),
        to: Some(1_769_904_000_000),
        project: None,
        timezone: chrono_tz::UTC,
        tools,
    };
    let summary = get(&db, input(ToolMode::Summary)).unwrap().ok().unwrap();
    assert_eq!(
        summary["tools"],
        json!({"mode": "summary", "totals": {"calls": 2, "succeeded": 1, "failed": 1, "unfinished": 0}})
    );
    let detail = get(&db, input(ToolMode::Detail)).unwrap().ok().unwrap();
    let mut names: Vec<&str> = detail["tools"]["usage"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["edit", "read"]);
}
