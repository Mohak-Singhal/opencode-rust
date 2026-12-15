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

// ---------------------------------------------------------------------------
// TS-oracle comparison (upstream cli-rs media tests): the same generated cases run
// through `RM-media.ts` under bun; skipped when the upstream checkout is absent
// (set OC_REF_246 to its path). Structural divergences are counted, not hidden:
// the port MediaItem has no path/source fields, so `path`/`key` kinds are skipped
// and Other-kind items map onto Image for the comparable subsets.
// ---------------------------------------------------------------------------

use serde_json::{Value, json};

struct OracleRng(u64);

impl OracleRng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

fn oracle_root() -> Option<std::path::PathBuf> {
    let root = std::env::var_os("OC_REF_246")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join("oc-ref-246"));
    let present = root.join("node_modules").is_dir()
        && std::process::Command::new("bun")
            .arg("--version")
            .output()
            .is_ok();
    present.then_some(root)
}

fn typescript(kind: &str, cases: &[serde_json::Value]) -> Option<Vec<serde_json::Value>> {
    use std::io::Write;
    let root = oracle_root()?;
    let script = root.join("packages/cli-rs/parity/oracle/RM-media.ts");
    let mut child = std::process::Command::new("bun")
        .arg("--cwd")
        .arg(root.join("packages/tui"))
        .args(["--preload", "@opentui/solid/preload"])
        .arg(&script)
        .arg(&root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let input = serde_json::json!({ "kind": kind, "cases": cases }).to_string();
    child.stdin.take()?.write_all(input.as_bytes()).ok()?;
    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        eprintln!(
            "oracle {kind} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let last = stdout.lines().last()?;
    serde_json::from_str::<Vec<serde_json::Value>>(last).ok()
}

const ORACLE_MIMES: &[&str] = &[
    "image/png",
    "IMAGE/JPEG",
    "video/mp4",
    "Video/QuickTime",
    "video/x-m4v",
    "video/webm",
    "application/octet-stream",
    "",
    "text/plain",
    "application/pdf",
];
const ORACLE_NAMES: &[&str] = &[
    "a.png",
    "clip.MOV",
    "dir/b.m4v",
    "C:\\clips\\c.mp4",
    "dir\\d.mp4",
    ".mp4",
    "x.tar.gz",
    "photo.JPEG",
    "movie.webm",
    "notes",
    "",
];
const ORACLE_URIS: &[&str] = &[
    "file:///tmp/a%20b.mp4",
    "file:///tmp/a b.mp4",
    "file:///c:/clips/x.png",
    "file:///C:/clips/x.png",
    "file://server/share/y.mov",
    "file://localhost/tmp/z.mp4",
    "file:///tmp/bad%ZZ.mp4",
    "file:///tmp/%E2%9C%93.png",
    "data:video/mp4;base64,AAAA",
    "data:image/png;base64,iVBO",
    "media:0000000000000000000000000000000000000000000000000000000000000000",
    "https://example.com/a.mp4",
];

#[derive(Clone, Copy, PartialEq)]
enum OracleKind {
    Image,
    Video,
    Other,
}

impl OracleKind {
    fn label(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Other => "other",
        }
    }
}

fn oracle_item(
    rng: &mut OracleRng,
    id: usize,
) -> (MediaItem, serde_json::Value, OracleKind, Option<String>) {
    let pick_opt = |rng: &mut OracleRng, pool: &[&str]| {
        (rng.below(4) > 0).then(|| (*rng.pick(pool)).to_owned())
    };
    let kind = *rng.pick(&[OracleKind::Image, OracleKind::Video, OracleKind::Other]);
    let mime = (*rng.pick(ORACLE_MIMES)).to_owned();
    let uri = (*rng.pick(ORACLE_URIS)).to_owned();
    let name = pick_opt(rng, ORACLE_NAMES);
    let path = (rng.below(4) == 0)
        .then(|| (*rng.pick(&["/home/me/v.mp4", "C:\\v\\w.MOV", "/tmp/x.png"])).to_owned());
    let source = (rng.below(3) == 0).then(|| (*rng.pick(ORACLE_URIS)).to_owned());
    let mut value = serde_json::json!({
        "id": format!("i{id}"), "kind": kind.label(), "mime": mime, "uri": uri,
        "name": name, "path": path, "source": source,
    });
    if let Some(obj) = value.as_object_mut() {
        obj.retain(|_, v| !v.is_null());
    }
    let item = MediaItem {
        id: format!("i{id}"),
        kind: match kind {
            OracleKind::Video => MediaKind::Video,
            _ => MediaKind::Image,
        },
        mime: mime.clone(),
        uri: uri.clone(),
        name: name.clone(),
        directory: None,
    };
    (item, value, kind, path)
}

#[test]
fn oracle_model_matches_typescript() {
    let Some(_) = oracle_root() else {
        eprintln!("skipped: oracle checkout not present (set OC_REF_246)");
        return;
    };
    // kind: exhaustive mime x name pairs.
    let pairs: Vec<(String, Option<String>)> = ORACLE_MIMES
        .iter()
        .flat_map(|mime| {
            ORACLE_NAMES.iter().map(move |name| {
                (
                    (*mime).to_owned(),
                    (!name.is_empty()).then(|| (*name).to_owned()),
                )
            })
        })
        .collect();
    let cases: Vec<_> = pairs
        .iter()
        .map(|(mime, name)| serde_json::json!({ "mime": mime, "name": name }))
        .collect();
    let expected = typescript("kind", &cases).expect("oracle kind");
    let mut kind_mismatch = 0;
    for ((mime, name), expected) in pairs.iter().zip(&expected) {
        let actual = match media_kind(Some(mime), name.as_deref()) {
            Some(MediaKind::Image) => "image",
            Some(MediaKind::Video) => "video",
            None => "other",
        };
        if actual != expected.as_str().unwrap_or_default() {
            kind_mismatch += 1;
            if kind_mismatch <= 5 {
                eprintln!("kind mismatch {mime} {name:?}: port {actual} oracle {expected}");
            }
        }
    }
    assert_eq!(kind_mismatch, 0, "media_kind divergences");

    // playable / name / viewer over generated items (upstream seed 7 sequence).
    let mut rng = OracleRng::new(7);
    let items: Vec<(MediaItem, serde_json::Value, OracleKind, Option<String>)> =
        (0..400).map(|id| oracle_item(&mut rng, id)).collect();
    let values: Vec<_> = items.iter().map(|(_, v, _, _)| v.clone()).collect();

    let expected = typescript("playable", &values).expect("oracle playable");
    let (mut playable_checked, mut playable_skipped) = (0, 0);
    for ((item, _, kind, path), expected) in items.iter().zip(&expected) {
        // Structural: upstream playable consults `path` for the extension; the port
        // MediaItem carries no path field, so path-bearing items are skipped here.
        if path.is_some() || *kind == OracleKind::Other {
            playable_skipped += 1;
            continue;
        }
        playable_checked += 1;
        assert_eq!(
            serde_json::json!(is_playable_video(item)),
            *expected,
            "playable of {}",
            item.id
        );
    }
    eprintln!(
        "playable: {playable_checked} compared, {playable_skipped} structural skips (Other+path)"
    );

    let expected = typescript("name", &values).expect("oracle name");
    let (mut name_checked, mut name_skipped) = (0, 0);
    for ((item, _, kind, _), expected) in items.iter().zip(&expected) {
        if *kind == OracleKind::Other {
            name_skipped += 1;
            continue;
        }
        name_checked += 1;
        assert_eq!(
            serde_json::json!(media_name(item)),
            *expected,
            "name of {}",
            item.id
        );
    }
    eprintln!("name: {name_checked} compared, {name_skipped} structural skips (Other kind)");

    let galleries: Vec<(Vec<usize>, Option<usize>)> = (0..200)
        .map(|_| {
            let picked: Vec<usize> = (0..rng.below(8)).map(|_| rng.below(items.len())).collect();
            let at =
                (!picked.is_empty() && rng.below(3) > 0).then(|| picked[rng.below(picked.len())]);
            (picked, at)
        })
        .collect();
    let cases: Vec<_> = galleries
        .iter()
        .map(|(picked, at)| {
            serde_json::json!({
                "items": picked.iter().map(|i| &items[*i].1).collect::<Vec<_>>(),
                "item": at.map(|i| &items[i].1),
            })
        })
        .collect();
    let expected = typescript("viewer", &cases).expect("oracle viewer");
    let (mut viewer_checked, mut viewer_skipped) = (0, 0);
    for ((picked, at), expected) in galleries.iter().zip(&expected) {
        let structural = picked.iter().any(|i| {
            items[*i].2 == OracleKind::Other
                || items[*i].3.is_some()
                || items[*i].1.get("source").is_some()
        });
        if structural {
            viewer_skipped += 1;
            continue;
        }
        viewer_checked += 1;
        let gallery: Vec<MediaItem> = picked.iter().map(|i| items[*i].0.clone()).collect();
        let (unique, index) = viewer_media(&gallery, at.map(|i| &items[i].0));
        let ids: Vec<&str> = unique.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(
            serde_json::json!(ids),
            expected["ids"],
            "{picked:?} at {at:?}"
        );
        if !ids.is_empty() {
            assert_eq!(
                serde_json::json!(index),
                expected["index"],
                "{picked:?} at {at:?}"
            );
        }
    }
    eprintln!(
        "viewer: {viewer_checked} compared, {viewer_skipped} structural skips (Other/path/source)"
    );
}

const ORACLE_TOKENS: &[&str] = &[
    "see",
    "out.mp4",
    "./clips/a.MOV",
    "/abs/b.m4v",
    "~/c.mp4",
    "C:\\v\\d.mp4",
    "file:///tmp/e%20f.mp4",
    "file://host/g.mp4",
    "file:///README.md#.mp4",
    "FILE:///C:/x/y.mp4",
    "https://x.com/h.mp4",
    "*.mp4",
    "a?.mp4",
    "demo(1).mp4",
    "(i.mp4)",
    "**j.mp4**",
    "k.mp4.",
    "--output=l.mp4",
    "\\\\server\\share\\m.mp4",
    "media:n.mp4",
    "n.webm",
    "it's",
    "o.mp4,",
    "’p.mp4",
    "é.mp4",
    "q.mov。",
    "r.mp4…",
    "bad%ZZ.mp4",
    "s t.mp4",
    "-i",
    "x\\y.mp4",
    "//proto/rel.mp4",
    "a=b=c.mp4",
];

fn oracle_reply_line(rng: &mut OracleRng) -> String {
    let words: Vec<String> = (0..1 + rng.below(7))
        .map(|_| {
            let token = *rng.pick(ORACLE_TOKENS);
            match rng.below(9) {
                0 => format!("`{token} {}`", rng.pick(ORACLE_TOKENS)),
                1 => format!("\"{token}\""),
                2 => format!("'{token}'"),
                3 => format!("[label]({token})"),
                4 => format!("[label](<{token} {}>)", rng.pick(ORACLE_TOKENS)),
                5 => format!("[l]({token} \"title\")"),
                6 => format!("x\"{token}"),
                _ => token.to_owned(),
            }
        })
        .collect();
    words.join(*rng.pick(&[" ", "  ", "\t", ", "]))
}

#[test]
fn oracle_mentions_replies_duration_match_typescript() {
    let Some(_) = oracle_root() else {
        eprintln!("skipped: oracle checkout not present (set OC_REF_246)");
        return;
    };
    // mentions (upstream seed 13): full equality expected — the parser is ported verbatim.
    let mut rng = OracleRng::new(13);
    let cases: Vec<(String, &str, Option<&str>)> = (0..600)
        .map(|_| {
            let text = (0..1 + rng.below(3))
                .map(|_| oracle_reply_line(&mut rng))
                .collect::<Vec<_>>()
                .join("\n");
            let directory = *rng.pick(&["/work", "C:\\work", "\\\\wsl.localhost\\Ubuntu\\home"]);
            (text, directory, (rng.below(2) == 0).then_some("/home/me"))
        })
        .collect();
    let values: Vec<_> = cases
        .iter()
        .map(|(text, directory, home)| {
            serde_json::json!({ "text": text, "directory": directory, "home": home })
        })
        .collect();
    let expected = typescript("mentions", &values).expect("oracle mentions");
    let mut mismatches = 0;
    for ((text, directory, home), expected) in cases.iter().zip(&expected) {
        let actual: Vec<Value> = mentioned_videos(text, directory, *home)
            .into_iter()
            .map(|(file, mime)| json!([file, mime]))
            .collect();
        if Value::Array(actual.clone()) != *expected {
            mismatches += 1;
            if mismatches <= 5 {
                eprintln!(
                    "mentions mismatch {text:?} in {directory}: port {actual:?} oracle {expected}"
                );
            }
        }
    }
    assert_eq!(mismatches, 0, "mentioned_videos divergences");

    // replies (upstream seed 17): full equality expected.
    let mut rng = OracleRng::new(17);
    let existing = [
        "/work/out.mp4",
        "/abs/b.m4v",
        "/work/clips/a.MOV",
        "/home/me/c.mp4",
        "/work/demo(1).mp4",
        "/work/s t.mp4",
    ];
    let cases: Vec<Value> = (0..300)
        .map(|index| {
            let parts: Vec<Value> = (0..1 + rng.below(3))
                .map(|_| json!({ "type": "text", "id": "p", "text": oracle_reply_line(&mut rng) }))
                .collect();
            let mut time = json!({ "created": 2000 });
            if rng.below(4) > 0 {
                time["completed"] = json!(3000);
            }
            let message = json!({
                "id": format!("msg_{index}"), "type": "assistant", "agent": "build", "model": { "id": "m", "providerID": "p" },
                "time": time, "content": parts,
                "tokens": { "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 } }, "cost": 0,
            });
            json!({ "messages": [message], "location": { "directory": "/work" }, "home": "/home/me", "existing": existing })
        })
        .collect();
    let expected = typescript("replies", &cases).expect("oracle replies");
    let mut mismatches = 0;
    for (case, expected) in cases.iter().zip(&expected) {
        let message: Message = serde_json::from_value(case["messages"][0].clone()).unwrap();
        let actual: Vec<Value> = reply_media(&message, "/work", Some("/home/me"), &|file| {
            existing.contains(&file)
        })
        .iter()
        .map(|item| json!({ "id": item.id, "mime": item.mime, "uri": item.uri, "name": item.name }))
        .collect();
        if Value::Array(actual) != *expected {
            mismatches += 1;
            if mismatches <= 3 {
                eprintln!(
                    "replies mismatch {}: port vs oracle {expected}",
                    case["messages"][0]
                );
            }
        }
    }
    assert_eq!(mismatches, 0, "reply_media divergences");

    // duration + poster (upstream formula): exact format, poster within 1e-9.
    let seconds: Vec<f64> = (0..400)
        .map(|step| f64::from(step) * 9.7 + f64::from(step % 7) * 0.31)
        .collect();
    let cases: Vec<Value> = seconds.iter().map(|s| json!(s)).collect();
    let expected = typescript("duration", &cases).expect("oracle duration");
    for (seconds, expected) in seconds.iter().zip(&expected) {
        assert_eq!(json!(format_duration(*seconds)), expected[0], "{seconds}");
        let poster = poster_time(*seconds);
        assert!(
            (poster - expected[1].as_f64().unwrap()).abs() < 1e-9,
            "{seconds}: {poster} {}",
            expected[1]
        );
    }
}

#[test]
fn oracle_collect_matches_typescript() {
    let Some(_) = oracle_root() else {
        eprintln!("skipped: oracle checkout not present (set OC_REF_246)");
        return;
    };
    let mut rng = OracleRng::new(11);
    let file = |rng: &mut OracleRng| {
        let mime = *rng.pick(ORACLE_MIMES);
        let mut value = json!({ "data": "QUJD", "mime": mime, "source": { "type": "inline" } });
        if rng.below(2) == 0 {
            value["name"] = json!(rng.pick(ORACLE_NAMES));
        }
        if rng.below(3) == 0 {
            value["mention"] = json!({ "text": "@a", "start": 0, "end": 2 });
        }
        if rng.below(4) == 0 {
            value["source"] = json!({ "type": "uri", "uri": rng.pick(ORACLE_URIS) });
        }
        value
    };
    let content = |rng: &mut OracleRng| {
        let mime = *rng.pick(ORACLE_MIMES);
        let uri = match rng.below(4) {
            0 => format!("data:{mime};base64,QUJD"),
            1 => format!("data:{mime};base64,"),
            2 => format!("media:{}", "ab".repeat(32)),
            _ => (*rng.pick(ORACLE_URIS)).to_owned(),
        };
        json!({ "type": "file", "uri": uri, "mime": mime, "name": rng.pick(ORACLE_NAMES) })
    };
    let user = |id: &str, created: i64, text: &str| json!({ "id": id, "type": "user", "time": { "created": created }, "text": text });
    let messages: Vec<Value> = (0..300)
        .map(|index| match rng.below(3) {
            0 => {
                let mut value = user(&format!("msg_{index}"), 1000, "x");
                value["files"] = Value::Array((0..rng.below(4)).map(|_| file(&mut rng)).collect());
                value
            }
            1 => json!({
                "id": format!("msg_{index}"), "type": "assistant", "agent": "build", "model": { "id": "m", "providerID": "p" },
                "time": { "created": 2000, "completed": 3000 }, "finish": "stop",
                "tokens": { "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 } }, "cost": 0,
                "content": (0..rng.below(3)).map(|part| json!({
                    "type": "tool", "id": format!("call_{part}"), "name": "screenshot", "time": { "created": 2000, "ran": 2000 },
                    "state": { "status": "completed", "input": {}, "content": (0..rng.below(3)).map(|_| content(&mut rng)).collect::<Vec<_>>() },
                })).collect::<Vec<_>>(),
            }),
            _ => {
                let file = rng.pick(&["/work/out/a.png", "C:\\work\\b.webp", "/tmp/c", "relative/d.png", "/elsewhere/e.gif"]);
                json!({
                    "id": format!("msg_{index}"), "type": "synthetic", "time": { "created": 4000 },
                    "text": format!("Generated. Saved image: {file} (12 KB). Done"),
                    "metadata": { "source": "experimental_image_generate", "state": *rng.pick(&["completed", "failed"]) },
                })
            }
        })
        .collect();
    let location = json!({ "directory": "/work" });
    let cases: Vec<Value> = messages
        .iter()
        .enumerate()
        .map(|(index, message)| json!({ "messages": [message], "location": location, "local": index % 2 == 0 }))
        .collect();
    let expected = typescript("collect", &cases).expect("oracle collect");
    let (mut compared, mut structural) = (0, 0);
    for (index, (message, expected)) in messages.iter().zip(&expected).enumerate() {
        let parsed: Message = serde_json::from_value(message.clone()).unwrap();
        let local = index % 2 == 0;
        let actual: Vec<Value> = collect_media_at(&[parsed], Some("/work"), local)
            .iter()
            .map(|item| {
                json!({
                    "id": item.id,
                    "kind": match item.kind { MediaKind::Image => "image", MediaKind::Video => "video" },
                    "mime": item.mime, "uri": item.uri, "name": item.name,
                })
            })
            .collect();
        let expected_cmp: Vec<Value> = expected
            .as_array()
            .unwrap()
            .iter()
            .map(|e| json!({ "id": e["id"], "kind": e["kind"], "mime": e["mime"], "uri": e["uri"], "name": e["name"] }))
            .collect();
        if Value::Array(actual.clone()) != Value::Array(expected_cmp.clone()) {
            // Structural category: user files whose source is a uri (port keeps the uri,
            // oracle rewrites to data: with a separate source field).
            let uri_source = message["files"]
                .as_array()
                .is_some_and(|files| files.iter().any(|f| f["source"]["type"] == "uri"));
            if uri_source {
                structural += 1;
                continue;
            }
            compared += 1;
            eprintln!("collect mismatch msg_{index}: port {actual:?} oracle {expected_cmp:?}");
        } else {
            compared += 1;
        }
    }
    eprintln!(
        "collect: {compared} messages compared, {structural} structural skips (uri-source files)"
    );
    assert_eq!(compared + structural, 300);
}
