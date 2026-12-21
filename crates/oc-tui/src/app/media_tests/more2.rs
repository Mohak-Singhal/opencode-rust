use super::*;

/// Upstream `a_reply_shows_the_videos_it_names_and_the_viewer_lists_them` (port form):
/// a finished reply naming an existing local video resolves through the existence check,
/// the missing name does not, and the gallery lists the found file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reply_named_video_resolves_to_gallery() {
    let (mut a, mut rx, _log) = flow(routes(gone)).await;
    a.opts.local_server = true;
    a.config.set("session.image_preview", Some(json!(true)));
    let work = std::env::temp_dir().join(format!("oc-tui-reply-{}", crate::util::id_body(false)));
    std::fs::create_dir_all(work.join("out")).unwrap();
    // Use the same ordinary path form that session locations expose on Windows.
    let work = oc_util::fs::canonicalize(work).unwrap();
    let clip = work.join("out").join("clip.mp4");
    std::fs::write(&clip, b"fake-video").unwrap();
    let sid = "ses_reply_media".to_string();
    a.store.remember(crate::api::types::SessionInfo {
        id: sid.clone(),
        agent: Some("build".into()),
        location: crate::api::types::LocationRef {
            directory: work.display().to_string(),
            workspace_id: None,
        },
        ..Default::default()
    });
    let reply = Message::from_value(json!({
        "id": "msg_reply", "type": "assistant", "agent": "build",
        "time": {"created": 2000, "completed": 3000}, "finish": "stop",
        "content": [{"type": "text", "id": "t", "text": "Rendered `out/clip.mp4` and out/missing.mp4."}]
    }))
    .unwrap();
    a.store.messages.insert(sid.clone(), vec![reply]);

    a.ensure_reply_checks(&sid);
    let clip = clip.display().to_string();
    let missing = work.join("out").join("missing.mp4").display().to_string();
    drive_until(&mut a, &mut rx, 5000, |app| {
        app.reply_checks.contains_key(&clip)
    })
    .await;
    assert!(
        a.reply_found(&clip),
        "existing named video found; checks: {:?}",
        a.reply_checks
    );
    drive_until(&mut a, &mut rx, 3000, |app| {
        app.reply_checks.contains_key(&missing)
    })
    .await;
    assert!(
        !a.reply_found(&missing),
        "missing named video stays unfound"
    );
    // Next frame's sync refreshes the cached reply items from the completed checks.
    a.ensure_reply_checks(&sid);

    let home = a.reply_home();
    let items = crate::app::media::collect_media_with_reply(
        a.store.messages(&sid),
        Some(work.to_str().unwrap()),
        home.as_deref(),
        &|file| a.reply_found(file),
        true,
    );
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].id, "msg_reply:text:0:0");
    assert_eq!(items[0].name.as_deref(), Some("clip.mp4"));

    // The rendered transcript carries an inline strip for the found file.
    let (lines, _marks) = a.render_transcript_lines(&sid, 100);
    assert!(
        lines.iter().any(|l| l.image.as_ref().is_some_and(|img| img
            .strip
            .uris
            .iter()
            .any(|u| u.contains("clip.mp4")))),
        "reply strip renders for the found file"
    );

    // The transcript environment carries the found reply item for inline tiles.
    let env = a.transcript_env(&sid);
    assert_eq!(env.reply_media.len(), 1);
    assert_eq!(env.reply_media[0].uri, items[0].uri);
}

/// Seek-bar scrub (upstream `SeekBar::mouse`): press pauses and seeks throttled, drag
/// scrubs, release lands the seek and resumes playback.
#[test]
fn seek_bar_scrub_lands_and_resumes() {
    let mut a = app();
    let sid = session(&mut a);
    let media: crate::api::types::Message = serde_json::from_value(json!({
        "id":"video-message", "type":"user", "files":[
            {"name":"clip.mp4","mime":"video/mp4","uri":"data:video/mp4;base64,AA=="}
        ]
    }))
    .unwrap();
    a.store.messages.get_mut(&sid).unwrap().push(media);
    assert!(a.run_command("session.media.view", None));
    {
        let Some(crate::ui::dialog::Body::Media(viewer)) =
            a.dialogs.last_mut().map(|d| &mut d.body)
        else {
            panic!("media viewer should be open");
        };
        viewer.duration_ms = Some(60_000);
        viewer.position_ms = 30_000;
        viewer.playing = true;
    }
    // The seek row renders with filled/head/track runs.
    let frame = super::tests::render(&mut a, 100, 30);
    assert!(
        frame
            .iter()
            .any(|l| l.contains('━') && l.contains('●') && l.contains('─')),
        "seek bar row renders: {frame:?}"
    );
    a.seek_bar_rect = Some(ratatui::layout::Rect::new(20, 15, 40, 1));
    let event = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let position = |a: &App| match a.dialogs.last().map(|d| &d.body) {
        Some(crate::ui::dialog::Body::Media(v)) => (v.position_ms, v.playing, v.seek_scrubbing),
        _ => panic!("viewer closed"),
    };
    // Press at column 20 (bar start): pauses and seeks to 0.
    a.on_mouse(event(MouseEventKind::Down(MouseButton::Left), 20, 15));
    assert_eq!(position(&a), (0, false, true));
    // Drag to column 40 (middle): throttled pending seek (45000 would exceed spacing
    // only if applied sooner than 120 ms; position stays until land on release).
    a.on_mouse(event(MouseEventKind::Drag(MouseButton::Left), 40, 15));
    // Release at column 50: lands at 30/39 of 60s and resumes playback.
    a.on_mouse(event(MouseEventKind::Up(MouseButton::Left), 50, 15));
    let (pos, playing, scrubbing) = position(&a);
    assert_eq!(pos, 46_154, "release lands at the pointer column");
    assert!(playing, "playback resumes after scrub");
    assert!(!scrubbing);
}

/// Upstream `a_press_on_a_pip_control_drags_nothing` + click actions: pressing the
/// expand/close glyphs never drags; releasing over the same glyph fires it.
#[test]
fn pip_control_press_never_drags_and_click_fires() {
    let viewer = || {
        crate::app::media::MediaViewer::new(
            vec![crate::app::media::MediaItem {
                id: "click-video".into(),
                kind: crate::app::media::MediaKind::Video,
                mime: "video/mp4".into(),
                uri: "data:video/mp4;base64,AA==".into(),
                name: Some("clip.mp4".into()),
                path: None,
                source: None,
                directory: None,
            }],
            0,
        )
    };
    let event = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    // Expand control at (26,10) within pip rect (10,10,20,8): press + drag moves nothing;
    // release over it expands into the viewer.
    let mut a = app();
    a.pip_media = Some(viewer());
    a.pip_rect = Some(ratatui::layout::Rect::new(10, 10, 20, 8));
    a.pip_expand_rect = Some(ratatui::layout::Rect::new(26, 10, 1, 1));
    a.pip_close_rect = Some(ratatui::layout::Rect::new(28, 10, 1, 1));
    a.on_mouse(event(MouseEventKind::Down(MouseButton::Left), 26, 10));
    assert!(a.pip_drag_origin.is_none(), "control press starts no drag");
    a.on_mouse(event(MouseEventKind::Drag(MouseButton::Left), 10, 4));
    assert_eq!(
        (
            a.pip_media.as_ref().unwrap().pip_x,
            a.pip_media.as_ref().unwrap().pip_y
        ),
        (0, 0),
        "dragging from a control moves nothing"
    );
    a.on_mouse(event(MouseEventKind::Up(MouseButton::Left), 26, 10));
    assert!(a.pip_media.is_none(), "expand click closes the PiP");
    assert!(
        matches!(
            a.dialogs.last().map(|d| &d.body),
            Some(crate::ui::dialog::Body::Media(_))
        ),
        "expand opens the viewer"
    );

    // Close control: release over it closes the PiP with no viewer.
    let mut a = app();
    a.pip_media = Some(viewer());
    a.pip_rect = Some(ratatui::layout::Rect::new(10, 10, 20, 8));
    a.pip_expand_rect = Some(ratatui::layout::Rect::new(26, 10, 1, 1));
    a.pip_close_rect = Some(ratatui::layout::Rect::new(28, 10, 1, 1));
    a.on_mouse(event(MouseEventKind::Down(MouseButton::Left), 28, 10));
    a.on_mouse(event(MouseEventKind::Up(MouseButton::Left), 12, 12));
    assert!(
        a.pip_media.is_some(),
        "release off the control cancels the click"
    );
    a.on_mouse(event(MouseEventKind::Down(MouseButton::Left), 28, 10));
    a.on_mouse(event(MouseEventKind::Up(MouseButton::Left), 28, 10));
    assert!(a.pip_media.is_none(), "close click closes the PiP");
    assert!(a.dialogs.is_empty(), "close opens no viewer");
}

#[test]
fn keyboard_seek_routes_through_seek_throttle() {
    let mut a = app();
    let viewer = crate::app::media::MediaViewer::new(
        vec![crate::app::media::MediaItem {
            id: "seek-video".into(),
            kind: crate::app::media::MediaKind::Video,
            mime: "video/mp4".into(),
            uri: "data:video/mp4;base64,AA==".into(),
            name: Some("clip.mp4".into()),
            path: None,
            source: None,
            directory: None,
        }],
        0,
    );
    let mut dialog = crate::ui::dialog::Dialog::new(
        "session-media",
        crate::ui::dialog::Body::Media(Box::new(viewer)),
    );
    dialog.size = crate::ui::dialog::Size::Large;
    a.open_dialog(dialog);

    let shift_right = crate::keymap::Stroke {
        name: "right".to_string(),
        shift: true,
        ..Default::default()
    };
    let shift_left = crate::keymap::Stroke {
        name: "left".to_string(),
        shift: true,
        ..Default::default()
    };

    // First press applies immediately (0 -> 5000 ms).
    a.on_key(shift_right.clone());
    let v = a.media_viewer_mut().expect("viewer open");
    assert_eq!(v.position_ms, 5_000);
    assert_eq!(v.seek_throttle.pending(), None);

    // Rapid second press is throttled and queued (5000 -> 10000 ms).
    a.on_key(shift_right.clone());
    let v = a.media_viewer_mut().expect("viewer open");
    assert_eq!(v.position_ms, 5_000);
    assert_eq!(v.seek_throttle.pending(), Some(10_000));

    // Rapid third press back accumulates from pending (10000 -> 5000 ms).
    a.on_key(shift_left);
    let v = a.media_viewer_mut().expect("viewer open");
    assert_eq!(v.seek_throttle.pending(), Some(5_000));
}
