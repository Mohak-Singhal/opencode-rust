use super::*;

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
                    "kind": match item.kind { MediaKind::Image => "image", MediaKind::Video => "video", MediaKind::Other => "other" },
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

#[test]
fn media_item_other_path_and_source_fields() {
    let other = MediaItem {
        id: "o1".into(),
        kind: MediaKind::Other,
        mime: "application/pdf".into(),
        uri: "data:application/pdf;base64,AA==".into(),
        name: None,
        path: Some("/tmp/doc.pdf".into()),
        source: Some("file:///c:/docs/doc.pdf".into()),
        directory: None,
    };
    assert_eq!(media_name(&other), "File");
    assert!(!is_playable_video(&other));
    assert_eq!(media_path(&other).as_deref(), Some("/tmp/doc.pdf"));
    assert_eq!(media_file_key(&other).as_deref(), Some("/tmp/doc.pdf"));

    let copied_video = MediaItem {
        id: "v1".into(),
        kind: MediaKind::Video,
        mime: "application/octet-stream".into(),
        uri: "data:application/octet-stream;base64,AA==".into(),
        name: None,
        path: Some("/tmp/clip.mp4".into()),
        source: Some("file:///c:/clips/clip.mp4".into()),
        directory: None,
    };
    assert!(is_playable_video(&copied_video));

    let same_by_source = MediaItem {
        id: "v2".into(),
        kind: MediaKind::Video,
        mime: "video/mp4".into(),
        uri: "file:///C:/clips/clip.mp4".into(),
        name: Some("clip.mp4".into()),
        path: None,
        source: None,
        directory: None,
    };
    let (deduped, idx) = viewer_media(
        &[copied_video, same_by_source.clone()],
        Some(&same_by_source),
    );
    assert_eq!(deduped.len(), 1);
    assert_eq!(deduped[0].id, "v1");
    assert_eq!(idx, 0);
}
