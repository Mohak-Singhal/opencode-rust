use tokio_util::sync::CancellationToken;

use super::*;

/// Upstream `every_seek_bar_column_lands_under_the_pointer`, ported verbatim.
#[test]
fn every_seek_bar_column_lands_under_the_pointer() {
    for width in 2..=200u16 {
        for duration in [0.5, 3.0, 61.25, 3600.0] {
            let times: Vec<f64> = (0..width)
                .map(|column| seek_time_at(column, width, duration))
                .collect();
            assert_eq!(times[0], 0.0);
            assert_eq!(times[usize::from(width) - 1], duration);
            assert!(
                times.windows(2).all(|pair| pair[0] < pair[1]),
                "{width} {duration}"
            );
            for (column, time) in (0..width).zip(&times) {
                assert_eq!(
                    seek_head(*time, width, duration),
                    column,
                    "{width} {duration}"
                );
            }
        }
    }
}

/// Upstream `the_seek_throttle_keeps_its_contract`, ported to the millisecond domain
/// with an explicit fake clock: never runs the same time twice in a row, and always
/// lands the last time pushed.
#[test]
fn seek_throttle_keeps_its_contract() {
    let mut state: u64 = 9;
    let mut below = |n: u64| {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) % n.max(1)
    };
    for _ in 0..50 {
        let mut throttle = SeekThrottle::new(std::time::Duration::ZERO);
        let mut now = std::time::Instant::now();
        let mut runs: Vec<u64> = Vec::new();
        let mut last = None;
        let fire_due =
            |throttle: &mut SeekThrottle, runs: &mut Vec<u64>, now: std::time::Instant| {
                while throttle.due().is_some_and(|due| due <= now) {
                    match throttle.take_due(now) {
                        Some(time) => runs.push(time),
                        None => break,
                    }
                }
            };
        for _ in 0..40 {
            let time = below(6) * 1000;
            if below(4) == 0 {
                if let Some(t) = throttle.flush(time, now) {
                    runs.push(t);
                }
            } else if let Some(t) = throttle.push(time, now) {
                runs.push(t);
            }
            last = Some(time);
            now += std::time::Duration::from_millis(below(150));
            fire_due(&mut throttle, &mut runs, now);
        }
        now += std::time::Duration::from_secs(1);
        fire_due(&mut throttle, &mut runs, now);
        assert!(
            runs.windows(2).all(|pair| pair[0] != pair[1]),
            "a repeat: {runs:?}"
        );
        assert_eq!(
            runs.last().copied().or(last),
            last,
            "the last push did not land"
        );
    }
}

#[test]
fn reply_mentions_resolve_like_upstream() {
    // Backticked and plain mentions resolve against the session directory.
    assert_eq!(
        mentioned_videos(
            "Rendered `out/clip.mp4` and out/missing.mp4.",
            "/work",
            None
        ),
        vec![
            ("/work/out/clip.mp4".to_string(), "video/mp4"),
            ("/work/out/missing.mp4".to_string(), "video/mp4"),
        ]
    );
    // A span with spaces contributes the whole span plus its words (upstream `mentions`);
    // the whole-span candidate is later dropped by the existence check in `reply_media`.
    assert_eq!(
        mentioned_videos("run `ffmpeg -i in.mov out.mp4` now", "/work", None),
        vec![
            ("/work/ffmpeg -i in.mov out.mp4".to_string(), "video/mp4"),
            ("/work/in.mov".to_string(), "video/quicktime"),
            ("/work/out.mp4".to_string(), "video/mp4"),
        ]
    );
    // Link targets count; globs and non-file schemes do not.
    assert_eq!(
        mentioned_videos(
            "[watch](out/linked.mp4) and `out/*.mp4` and https://x.test/v.mp4",
            "/work",
            None
        ),
        vec![("/work/out/linked.mp4".to_string(), "video/mp4")]
    );
    // ~/ expands only when a home is supplied (local server).
    assert_eq!(
        mentioned_videos("see ~/clip.mp4", "/work", Some("/home/u")),
        vec![("/home/u/clip.mp4".to_string(), "video/mp4")]
    );
    assert!(mentioned_videos("see ~/clip.mp4", "/work", None).is_empty());
    // Absolute paths stand; duplicates collapse to the first mention.
    assert_eq!(
        mentioned_videos("`/abs/a.mp4` again /abs/a.mp4", "/work", None),
        vec![("/abs/a.mp4".to_string(), "video/mp4")]
    );
    // key=value flags name their value.
    assert_eq!(
        mentioned_videos("encode --output=out/result.m4v", "/work", None),
        vec![("/work/out/result.m4v".to_string(), "video/x-m4v")]
    );
}

#[test]
fn reply_media_filters_missing_and_unfinished() {
    let message: Message = serde_json::from_value(serde_json::json!({
        "id": "msg_reply", "type": "assistant",
        "time": {"created": 2000, "completed": 3000},
        "content": [
            {"type": "text", "text": "Rendered `out/clip.mp4` and out/missing.mp4 and `out/clip.mp4` again."},
            {"type": "text", "text": "Also `second.mov`."}
        ]
    }))
    .unwrap();
    let exists = |file: &str| file != "/work/out/missing.mp4";
    let items = reply_media(&message, "/work", None, &exists);
    assert_eq!(items.len(), 2, "{items:?}");
    assert_eq!(items[0].id, "msg_reply:text:0:0");
    assert_eq!(items[0].uri, "file:///work/out/clip.mp4");
    assert_eq!(items[0].name.as_deref(), Some("clip.mp4"));
    assert_eq!(items[1].id, "msg_reply:text:1:0");

    let unfinished: Message = serde_json::from_value(serde_json::json!({
        "id": "msg_live", "type": "assistant",
        "time": {"created": 2000},
        "content": [{"type": "text", "text": "`out/clip.mp4`"}]
    }))
    .unwrap();
    assert!(reply_media(&unfinished, "/work", None, &exists).is_empty());
}

#[test]
fn media_refs() {
    let hash = "e".repeat(64);
    assert_eq!(media_hash(&format!("media:{hash}")), Some(hash.as_str()));
    assert_eq!(media_hash(&format!("media:{}", "E".repeat(64))), None);
    assert_eq!(media_hash("media:abc"), None);
    assert_eq!(media_hash("data:image/png;base64,AA"), None);
}

#[test]
fn media_model_classifies_collects_and_navigates() {
    assert_eq!(media_kind(None, Some("clip.MP4")), Some(MediaKind::Video));
    assert_eq!(
        media_kind(Some("image/png"), Some("anything")),
        Some(MediaKind::Image)
    );
    assert_eq!(media_kind(None, Some("notes.txt")), None);
    let mut viewer = MediaViewer::new(
        vec![
            MediaItem {
                id: "a".into(),
                kind: MediaKind::Image,
                mime: "image/png".into(),
                uri: "data:image/png;base64,AA==".into(),
                name: Some("a.png".into()),
                directory: None,
            },
            MediaItem {
                id: "b".into(),
                kind: MediaKind::Video,
                mime: "video/mp4".into(),
                uri: "file:///b.mp4".into(),
                name: Some("b.mp4".into()),
                directory: None,
            },
        ],
        0,
    );
    viewer.step(-1);
    assert_eq!(viewer.index, 1);
    viewer.seek(-4000);
    assert_eq!(viewer.position_ms, 0);
    viewer.seek(5000);
    viewer.duration_ms = Some(10_000);
    viewer.jump_percent(70);
    assert_eq!(viewer.position_ms, 7_000);
    viewer.step_frame(1);
    assert_eq!(viewer.position_ms, 7_033);
    viewer.change_volume(-4);
    assert_eq!(viewer.volume, 60);
    viewer.cycle_view();
    assert_eq!(viewer.view_mode, MediaViewMode::Fill);
    viewer.pan(10, -10);
    assert_eq!((viewer.pan_x, viewer.pan_y), (10, -10));
    viewer.toggle_play();
    viewer.toggle_pip();
    viewer.zoom(2);
    assert_eq!(
        (viewer.position_ms, viewer.playing, viewer.pip, viewer.zoom),
        (7033, true, true, 3)
    );
    viewer.stop();
    assert_eq!((viewer.position_ms, viewer.playing), (0, false));
}

#[test]
fn collection_includes_user_attachments_and_tool_media() {
    let user: Message = serde_json::from_value(serde_json::json!({
        "id":"m1", "type":"user", "files":[
            {"name":"clip.mp4","mime":"video/mp4","uri":"data:video/mp4;base64,AA=="},
            {"name":"notes.txt","mime":"text/plain","uri":"data:text/plain;base64,AA=="}
        ]
    }))
    .unwrap();
    let tool: Message = serde_json::from_value(serde_json::json!({
        "id":"m2", "type":"assistant", "content":[{"type":"tool","id":"t1","name":"read","state":{"status":"completed","content":[{"type":"file","name":"result.png","mime":"image/png","uri":"media:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"}]}}]
    })).unwrap();
    let items = collect_media(&[user, tool]);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].kind, MediaKind::Video);
    assert_eq!(items[1].kind, MediaKind::Image);
    assert!(items[1].id.contains(":tool:t1:"));
}

#[test]
fn video_fps_cap_is_bounded_and_time_based() {
    assert_eq!(frame_interval_at(0), std::time::Duration::from_millis(1000));
    assert_eq!(frame_interval_at(12), std::time::Duration::from_millis(83));
    assert_eq!(frame_interval_at(120), std::time::Duration::from_millis(66));
}

#[tokio::test]
async fn ffmpeg_frame_enters_the_terminal_graphics_store() {
    use std::process::Stdio;
    let root = std::env::temp_dir().join(format!("oc-tui-video-{}.mp4", std::process::id()));
    let generated = tokio::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=16x16:d=1",
            "-frames:v",
            "1",
            "-c:v",
            "mpeg4",
            "-y",
        ])
        .arg(&root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    if generated.is_err() || !generated.as_ref().is_ok_and(|status| status.success()) {
        return; // ffmpeg is an optional runtime dependency.
    }
    let client = Client::new("http://127.0.0.1:1", None, "/tmp");
    let decoded = decode_video_frame(
        root.to_string_lossy().to_string(),
        0,
        None,
        false,
        client,
        Arc::new(MediaCache::default()),
        true,
    )
    .await
    .unwrap();
    assert!(decoded.png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let mut graphics = crate::graphics::store::Store::default();
    graphics.resolve("video-frame:test", Some(&decoded.png));
    let frame = graphics
        .ready("video-frame:test")
        .expect("frame should be renderable by the terminal graphics path");
    assert_eq!((frame.width, frame.height), (16, 16));
    let _ = std::fs::remove_file(root);
}

#[cfg(unix)]
#[tokio::test]
async fn audio_player_uses_playback_state_and_cleans_up_on_cancel() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("oc-tui-audio-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let binary = root.join("ffplay");
    let args = root.join("args");
    std::fs::write(
        &binary,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexec /bin/sleep 30\n",
            args.display()
        ),
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&binary).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&binary, permissions).unwrap();

    let desired = AudioDesired {
        uri: "data:video/mp4;base64,AA==".into(),
        directory: None,
        prefer_server: false,
        position_ms: 1_250,
        volume: 60,
        muted: false,
        looping: true,
    };
    let cancel = CancellationToken::new();
    let task = tokio::spawn(play_audio(
        binary.into_os_string(),
        desired,
        Client::new("http://127.0.0.1:1", None, "/tmp"),
        Arc::new(MediaCache::default()),
        cancel.clone(),
    ));
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !args.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let parameters = std::fs::read_to_string(&args).unwrap();
    assert!(parameters.lines().any(|line| line == "-loop"));
    assert!(parameters.lines().any(|line| line == "0"));
    assert!(parameters.lines().any(|line| line == "-volume"));
    assert!(parameters.lines().any(|line| line == "60"));
    assert!(parameters.lines().any(|line| line == "1.250"));
    let input = parameters.lines().collect::<Vec<_>>();
    let input_path =
        std::path::Path::new(input[input.iter().position(|arg| *arg == "-i").unwrap() + 1]);
    assert!(input_path.exists());
    cancel.cancel();
    task.await.unwrap().unwrap();
    assert!(
        !input_path.exists(),
        "temporary media input is removed after child exit"
    );
    let _ = std::fs::remove_dir_all(root);
}
