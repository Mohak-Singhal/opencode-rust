use super::*;

// session-tabs.tsx: the routed session's tab opens from the first route, so `--session` starts with its tab (and
// the tab bar) like a session opened from the list.
#[test]
fn session_started_on_gets_its_tab() {
    let mut a = app();
    a.config.set("tabs", Some(json!({"mode": "on"})));
    let sid = session(&mut a);
    a.open_initial_tab();
    assert_eq!(a.tabs, [sid]);
    let lines = render(&mut a, 100, 30);
    assert!(lines[0].contains("Fix parser bug"), "{}", lines.join("\n"));
    // Tabs off, or no session route: nothing opens.
    let mut a = app();
    session(&mut a);
    a.open_initial_tab();
    assert!(a.tabs.is_empty());
    a.config.set("tabs", Some(json!({"mode": "on"})));
    a.route = Route::Home;
    a.open_initial_tab();
    assert!(a.tabs.is_empty());
    a.route = Route::Session("dummy".into());
    a.open_initial_tab();
    assert!(a.tabs.is_empty());
}

#[test]
fn vertical_rail_and_tab_menu() {
    let mut a = app();
    a.config
        .set("tabs", Some(json!({"mode": "on", "layout": "vertical"})));
    let sid = session(&mut a);
    a.tabs = vec![sid.clone()];
    let lines = render(&mut a, 140, 70);
    let joined = lines.join("\n");
    assert!(lines[1].contains("Fix parser bug"), "{joined}");
    assert!(lines[2].contains("proj"), "{joined}");
    assert!(lines[4].contains("+ New session"), "{joined}");
    // Content starts right of the 42-column rail.
    let row = lines
        .iter()
        .find(|l| l.contains("Fix the bug in parser.ts"))
        .unwrap_or_else(|| panic!("{joined}"));
    assert!(row.find("Fix the bug").unwrap() > 42);
    // Right click opens the context menu.
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    a.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: 5,
        row: 1,
        modifiers: KeyModifiers::NONE,
    });
    assert!(a.tab_menu.is_some());
    let lines = render(&mut a, 140, 70);
    assert!(contains(&lines, "Copy session ID"), "{}", lines.join("\n"));
    assert!(contains(&lines, "Rename"));
    a.on_key(Stroke::key("escape"));
    assert!(a.tab_menu.is_none());
    // Compact rail.
    a.rail_pref = 8;
    let lines = render(&mut a, 140, 70);
    assert!(lines[1].contains('⌕'), "{}", lines.join("\n"));
}

#[test]
fn diff_viewer_route() {
    let mut a = app();
    session(&mut a);
    // Inside a session /diff opens the side panel; the route stays on the session.
    a.run_command("diff.open", None);
    assert_eq!(a.route, Route::Session("ses_test".into()));
    assert!(a.active_panel().is_some());
    let d = a.diff.as_mut().unwrap();
    d.loading = false;
    d.base = Some("main".into());
    d.files = vec![
        FileDiff {
            file: "src/a.ts".into(),
            patch: "@@ -1,2 +1,2 @@\n-x\n+y\n z\n".into(),
            additions: 1,
            deletions: 1,
            status: Some("modified".into()),
        },
        FileDiff {
            file: "README.md".into(),
            patch: "@@ -0,0 +1 @@\n+hello\n".into(),
            additions: 1,
            deletions: 0,
            status: Some("added".into()),
        },
    ];
    let lines = render(&mut a, 140, 40);
    let joined = lines.join("\n");
    assert!(contains(&lines, "All · vs main"), "{joined}");
    assert!(contains(&lines, "0/2"), "{joined}");
    assert!(contains(&lines, "src/a.ts"), "{joined}");
    assert!(contains(&lines, "+1 -1"), "{joined}");
    assert!(contains(&lines, "+ hello"), "{joined}");
    a.on_key(Stroke::key("m"));
    let lines = render(&mut a, 140, 40);
    assert!(contains(&lines, "1/2"), "{}", lines.join("\n"));
    a.on_key(Stroke::key("g"));
    a.on_key(Stroke::key("g"));
    assert_eq!(a.diff.as_ref().unwrap().scroll, 0);
    a.on_key(Stroke::key("q"));
    assert_eq!(a.route, Route::Session("ses_test".into()));
    assert!(a.panel.is_none());
    // Narrow: header line instead of tree.
    a.run_command("diff.open", None);
    a.diff.as_mut().unwrap().loading = false;
    let lines = render(&mut a, 80, 20);
    assert!(
        contains(&lines, "No changes to show"),
        "{}",
        lines.join("\n")
    );
}

#[test]
fn stats_route() {
    let mut a = app();
    a.run_command("stats.open", None);
    let lines = render(&mut a, 100, 40);
    assert!(contains(&lines, "Gathering your stats…"));
    a.stats.as_mut().unwrap().data = Some(json!({
        "range": {"from": 1767225600000i64, "to": 1770000000000i64},
        "sessions": 12, "subagents": 0, "prompts": 30, "steps": 50,
        "tokens": {"input": 1200000, "output": 30000, "reasoning": 0, "cache": {"read": 0, "write": 0}},
        "cost": 1.5, "tools": {"mode": "none"}, "activeDays": 9, "streak": 4,
        "activity": [{"date": "2026-01-05", "steps": 3}], "models": []
    }));
    let lines = render(&mut a, 120, 40);
    let joined = lines.join("\n");
    assert!(contains(&lines, "opencode-rs / stats"), "{joined}");
    assert!(contains(&lines, "TOKENS"));
    assert!(contains(&lines, "4 days"));
    assert!(contains(&lines, "active days"));
    assert!(contains(&lines, "opencode.ai"));
    a.on_key(Stroke::key("escape"));
    assert_eq!(a.route, Route::Home);
}

#[test]
fn composer_drawer_and_message_navigation() {
    let mut a = app();
    let sid = session(&mut a);
    a.store.remember(SessionInfo {
        id: "ses_child".into(),
        parent_id: Some(sid.clone()),
        agent: Some("explore".into()),
        title: Some("find config loader".into()),
        ..Default::default()
    });
    a.store.active.insert("ses_child".into(), true);
    a.on_key(Stroke::key("down"));
    assert!(a.composer.is_some());
    let lines = render(&mut a, 100, 60);
    let joined = lines.join("\n");
    assert!(contains(&lines, "Subagents  Shell"), "{joined}");
    assert!(contains(&lines, "Explore: find config loader"), "{joined}");
    assert!(contains(&lines, "Running"), "{joined}");
    assert!(
        contains(&lines, "interrupt ctrl+d  show inactive ctrl+a  tabs ←/→"),
        "{joined}"
    );
    a.on_key(Stroke::key("escape"));
    assert!(a.composer.is_none());
    // Message navigation: previous user message brings it to the top.
    let _ = render(&mut a, 100, 20);
    assert!(a.navigate_message("session.message.user.previous"));
    let lines = render(&mut a, 100, 20);
    assert!(
        lines[1].contains("Fix the bug in parser.ts"),
        "{}",
        lines.join("\n")
    );
}

#[test]
fn export_options_dialog() {
    let mut a = app();
    session(&mut a);
    a.run_command("session.export", None);
    let lines = render(&mut a, 100, 40);
    let joined = lines.join("\n");
    assert!(contains(&lines, "Export session"), "{joined}");
    assert!(
        contains(&lines, "Export as:  ◉ Markdown   ○ JSON"),
        "{joined}"
    );
    assert!(contains(&lines, "[x] Include thinking"));
    assert!(contains(&lines, "Copy") && contains(&lines, "Export"));
    a.on_key(Stroke::key("tab"));
    a.on_key(Stroke::key("return"));
    let lines = render(&mut a, 100, 40);
    assert!(
        contains(&lines, "[ ] Sanitize sensitive data"),
        "{}",
        lines.join("\n")
    );
}

#[test]
fn open_worktrees_and_pair_dialogs() {
    let mut a = app();
    a.store.remember(SessionInfo {
        id: "ses_other".into(),
        title: Some("Refactor tabs".into()),
        location: LocationRef {
            directory: "/work/proj".into(),
            workspace_id: None,
        },
        ..Default::default()
    });
    a.run_command("open.menu", None);
    a.refresh_open_options(vec![
        json!({ "id": "prj_1", "canonical": "/work/other", "name": "other", "vcs": "git" }),
    ]);
    let lines = render(&mut a, 100, 40);
    let joined = lines.join("\n");
    assert!(contains(&lines, "Open"), "{joined}");
    assert!(
        contains(&lines, "Search sessions and projects…"),
        "{joined}"
    );
    assert!(
        contains(&lines, "Sessions") && contains(&lines, "Projects"),
        "{joined}"
    );
    assert!(contains(&lines, "Refactor tabs"), "{joined}");
    assert!(contains(&lines, "/work/other →"), "{joined}");
    // Right on a git project opens its worktrees view; left goes back.
    for c in "other".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    a.on_key(Stroke::key("right"));
    assert_eq!(a.dialogs.last().unwrap().purpose, "open-worktrees");
    let lines = render(&mut a, 100, 40);
    assert!(
        contains(&lines, "other / Worktrees"),
        "{}",
        lines.join("\n")
    );
    a.on_key(Stroke::ctrl("n"));
    let lines = render(&mut a, 100, 40);
    let joined = lines.join("\n");
    assert!(contains(&lines, "other / New worktree"), "{joined}");
    assert!(
        contains(&lines, "Leave blank for a random name."),
        "{joined}"
    );
    a.on_key(Stroke::key("tab"));
    let generated = match &a.dialogs.last().unwrap().body {
        crate::ui::dialog::Body::Prompt(p) => p.value.clone(),
        _ => panic!(),
    };
    assert!(generated.contains('-'));
    a.dialogs.clear();

    // Worktrees dialog without project info reports an error toast.
    a.run_command("session.move", None);
    assert!(a.dialogs.is_empty());
    a.store.location_mut("/work/proj").info = Some(LocationInfo {
        directory: "/work/proj".into(),
        project: ProjectRef {
            id: "prj_1".into(),
            canonical: "/work/proj".into(),
            ..Default::default()
        },
    });
    a.run_command("session.move", None);
    let lines = render(&mut a, 140, 40);
    let joined = lines.join("\n");
    assert!(contains(&lines, "Worktrees"), "{joined}");
    assert!(contains(&lines, "Loading worktrees…"), "{joined}");
    assert!(contains(&lines, "new ctrl+a"), "{joined}");
    a.dialogs.clear();

    // Pair dialog.
    a.run_command("server.pair", None);
    let lines = render(&mut a, 100, 40);
    assert!(contains(&lines, "Pair"), "{}", lines.join("\n"));
    assert!(contains(&lines, "Loading server information…"));
}

#[test]
fn mouse_drag_select_copies() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let mk = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let mut a = app();
    // Copy on select is the default everywhere but Windows, where it is `manual`.
    a.config = crate::config::Config::from_value(
        json!({ "tabs": { "mode": "off" }, "animations": false, "terminal": { "copy": "select" } }),
    );
    let lines = render(&mut a, 100, 30);
    let (row, line) = lines
        .iter()
        .enumerate()
        .find(|(_, l)| l.contains("ctrl+p commands"))
        .map(|(i, l)| (i as u16, l.clone()))
        .unwrap();
    let col = line.find("ctrl+p").unwrap() as u16;
    crate::clipboard::TEST_CLIPBOARD.with(|c| *c.borrow_mut() = None);
    a.on_mouse(mk(MouseEventKind::Down(MouseButton::Left), col, row));
    a.on_mouse(mk(MouseEventKind::Drag(MouseButton::Left), col + 5, row));
    let _ = render(&mut a, 100, 30);
    a.on_mouse(mk(MouseEventKind::Up(MouseButton::Left), col + 5, row));
    let copied = crate::clipboard::TEST_CLIPBOARD.with(|c| c.borrow().clone());
    assert_eq!(copied.as_deref(), Some("ctrl+p"));
    assert_eq!(
        a.toast.as_ref().map(|t| t.message.as_str()),
        Some("Copied to clipboard")
    );
    assert!(a.selection.is_some());
    // escape clears the selection (consumed because it had text).
    a.on_key(Stroke::key("escape"));
    assert!(a.selection.is_none());
    // Plain click: no copy.
    crate::clipboard::TEST_CLIPBOARD.with(|c| *c.borrow_mut() = None);
    a.on_mouse(mk(MouseEventKind::Down(MouseButton::Left), col, row));
    a.on_mouse(mk(MouseEventKind::Up(MouseButton::Left), col, row));
    assert!(crate::clipboard::TEST_CLIPBOARD.with(|c| c.borrow().is_none()));
    // Manual mode: right-click copies.
    a.config = crate::config::Config::from_value(
        json!({ "tabs": { "mode": "off" }, "terminal": { "copy": "manual" } }),
    );
    a.on_mouse(mk(MouseEventKind::Down(MouseButton::Left), col, row));
    a.on_mouse(mk(MouseEventKind::Drag(MouseButton::Left), col + 5, row));
    a.on_mouse(mk(MouseEventKind::Up(MouseButton::Left), col + 5, row));
    assert!(crate::clipboard::TEST_CLIPBOARD.with(|c| c.borrow().is_none()));
    a.on_mouse(mk(MouseEventKind::Down(MouseButton::Right), col, row));
    assert_eq!(
        crate::clipboard::TEST_CLIPBOARD
            .with(|c| c.borrow().clone())
            .as_deref(),
        Some("ctrl+p")
    );
}

#[tokio::test]
async fn enter_key_submits_from_home() {
    let mut a = app();
    for c in "hi".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    let ev = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    );
    a.on_key(crate::keymap::stroke_from_event(&ev).unwrap());
    assert_eq!(a.editor.text, "");
    assert!(matches!(a.route, Route::Session(_)), "{:?}", a.route);
}

#[test]
fn migration_status_parse_and_count() {
    use migration::{MigrationStatus as S, badge_text};
    assert_eq!(S::parse(&json!({"status": "required"})), S::Required);
    assert_eq!(S::parse(&json!({"status": "completed"})), S::Completed);
    assert_eq!(
        S::parse(&json!({"status": "error", "error": "boom"})),
        S::Error("boom".into())
    );
    assert_eq!(S::parse(&json!({"status": "weird"})), S::Other);
    let text = |s: S| match s {
        S::Running(Some(p)) => badge_text(&p),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        text(running("Clearing old events", None, None)),
        "Clearing old events"
    );
    assert_eq!(
        text(running("Migrating sessions", Some(3), None)),
        "Migrating sessions 3"
    );
    assert_eq!(
        text(running("Migrating sessions", Some(2419), Some(20000))),
        "Migrating sessions 2419/20000"
    );
    // Template-string formatting of explicit nulls (`${null}`); a missing numerator hides the counts.
    let p = json!({"status": "running", "progress": {"label": "X", "numerator": null, "denominator": 4}});
    assert_eq!(text(S::parse(&p)), "X null/4");
    let p = json!({"status": "running", "progress": {"label": "X", "denominator": 4}});
    assert_eq!(text(S::parse(&p)), "X");
    assert_eq!(S::parse(&json!({"status": "running"})), S::Running(None));
}

#[test]
fn migration_badge_running_layout_and_colors() {
    let mut a = app();
    a.config.set("animations", Some(json!(true)));
    a.on_migration_status(running("Migrating sessions", Some(2419), Some(20000)));
    assert!(a.animating());
    let buf = render_buf(&mut a, 100, 30);
    let row = |y: u16| {
        (0..100)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect::<String>()
    };
    // Same cells as upstream at 100x30: border at col 62, spinner at 65, text 67..=95, 2-column margin.
    assert_eq!(row(1).trim_end(), format!("{}┃", " ".repeat(62)));
    let r2 = row(2);
    assert!(r2.ends_with("Migrating sessions 2419/20000    "), "{r2:?}");
    assert_eq!(buf[(62, 2)].symbol(), "┃");
    assert!(crate::ui::text::SPINNER_FRAMES.contains(&buf[(65, 2)].symbol()));
    assert_eq!(buf[(67, 2)].symbol(), "M");
    assert_eq!(buf[(95, 2)].symbol(), "0");
    assert_eq!(row(3).trim_end(), format!("{}┃", " ".repeat(62)));
    let t = a.theme().clone();
    let info = t.text.feedback.info.base.tui();
    let high = t.background.raised.high.tui();
    for (x, y) in [(62, 1), (62, 2), (62, 3), (65, 2), (67, 2), (95, 2)] {
        assert_eq!(buf[(x, y)].fg, info, "fg at {x},{y}");
        assert_eq!(buf[(x, y)].bg, high, "bg at {x},{y}");
    }
    for (x, y) in [(63, 1), (97, 3), (96, 2)] {
        assert_eq!(buf[(x, y)].bg, high, "bg at {x},{y}");
    }
    for (x, y) in [(61, 2), (98, 2), (99, 1), (70, 0), (70, 4)] {
        assert_ne!(buf[(x, y)].bg, high, "outside at {x},{y}");
    }
}

#[test]
fn migration_badge_without_counts_and_without_animations() {
    let mut a = app(); // animations off
    a.on_migration_status(running("Clearing old events", None, None));
    let lines = render(&mut a, 100, 30);
    assert_eq!(
        lines[2],
        format!("{}┃  ⋯ Clearing old events", " ".repeat(100 - 2 - 26))
    );
    assert_eq!(lines[1].trim_start(), "┃");
}

#[test]
fn migration_badge_narrow_terminal() {
    use migration::Badge;
    let p = match running("Migrating sessions", Some(1643), Some(20000)) {
        migration::MigrationStatus::Running(Some(p)) => p,
        _ => unreachable!(),
    };
    // Measured from upstream: at 32 columns the text keeps "Migrating sessions 1643/" and the border sits one
    // column off-screen; at 25 columns "Migrating sessions " and three columns off-screen.
    assert_eq!(
        Badge::layout(&p, true, 32),
        Badge {
            x: -1,
            width: 31,
            spinner: true,
            text: "Migrating sessions 1643/".into()
        }
    );
    assert_eq!(
        Badge::layout(&p, true, 25),
        Badge {
            x: -3,
            width: 26,
            spinner: true,
            text: "Migrating sessions ".into()
        }
    );
    assert_eq!(Badge::layout(&p, true, 38).x, 0);
    let mut a = app();
    a.config.set("animations", Some(json!(true)));
    a.on_migration_status(migration::MigrationStatus::Running(Some(p)));
    let lines = render(&mut a, 32, 20);
    assert_eq!(
        &lines[2][lines[2].char_indices().nth(3).unwrap().0..],
        " Migrating sessions 1643/"
    );
    assert_eq!(lines[1], "");
}

#[test]
fn migration_badge_hides_and_reports_errors() {
    use migration::MigrationStatus as S;
    let mut a = app();
    a.on_migration_status(running("Migrating sessions", Some(1), Some(2)));
    assert!(contains(
        &render(&mut a, 100, 30),
        "⋯ Migrating sessions 1/2"
    ));
    // The spinner phase restarts only when the badge reappears.
    let since = a.migration.as_ref().unwrap().1;
    a.on_migration_status(running("Migrating sessions", Some(2), Some(2)));
    assert_eq!(a.migration.as_ref().unwrap().1, since);
    for hidden in [S::Required, S::Other, S::Running(None), S::Completed] {
        a.on_migration_status(running("Migrating sessions", Some(1), Some(2)));
        a.on_migration_status(hidden);
        assert!(a.migration.is_none());
        assert!(!contains(&render(&mut a, 100, 30), "Migrating sessions"));
    }
    assert!(a.toast.is_none());
    a.on_migration_status(running("Migrating sessions", Some(1), Some(2)));
    a.on_migration_status(S::Error(
        "Incompatible opencode-next.db: project is missing required columns: worktree".into(),
    ));
    assert!(a.migration.is_none());
    let toast = a.toast.clone().unwrap();
    assert_eq!(toast.title.as_deref(), Some("Data migration failed"));
    assert_eq!(toast.variant, "error");
    assert_eq!(toast.duration, 10_000);
    let lines = render(&mut a, 100, 30);
    assert!(contains(&lines, "Data migration failed"));
    assert!(
        contains(&lines, "Incompatible opencode-next.db: project is missing"),
        "{}",
        lines.join("\n")
    );
    // `new Error("")` falls back to the error name.
    a.toast = None;
    a.on_migration_status(S::Error(String::new()));
    assert_eq!(a.toast.clone().unwrap().message, "Error");
}

#[test]
fn migration_badge_draws_over_toasts() {
    let mut a = app();
    a.toast(Toast::new("info", "Saved"));
    a.on_migration_status(running("Migrating sessions", Some(5), Some(9)));
    let lines = render(&mut a, 100, 30);
    assert!(
        lines[2].ends_with("┃  ⋯ Migrating sessions 5/9"),
        "{:?}",
        lines[2]
    );
}

#[test]
fn toast_border_keeps_underlying_background() {
    let mut a = app();
    a.toast(Toast::new("error", "Something failed badly"));
    let buf = render_buf(&mut a, 100, 30);
    let y = (0..30)
        .find(|&y| (0..100).any(|x| buf[(x, y)].symbol() == "S"))
        .unwrap();
    let left = (0..100).find(|&x| buf[(x, y)].symbol() == "┃").unwrap();
    let t = a.theme().clone();
    assert_eq!(buf[(left, y)].bg, t.background.base.tui_or_reset());
    assert_eq!(buf[(left + 1, y)].bg, t.background.raised.high.tui());
}
