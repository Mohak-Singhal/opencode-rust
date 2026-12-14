//! Upstream v2.4.6 `packages/core/test/media-limit.test.ts`, ported case for case.

use crate::media_limit::{
    Bounds, MediaKind, MediaLimit, Window, bound_media, measure_media, parse_media_count_limit,
};
use oc_ai::types::{ContentPart, MediaPart, Message};

fn user(part: ContentPart) -> Message {
    Message::user(vec![part])
}

fn media(data: String, mime: &str, name: &str) -> Message {
    user(ContentPart::Media(MediaPart {
        media: Box::new(oc_ai::MediaAsset::base64(data, mime.to_string())),
        filename: Some(name.to_string()),
        cache: None,
        metadata: None,
        provider_metadata: None,
    }))
}

fn is_text(m: &Message) -> bool {
    matches!(m.content.first(), Some(ContentPart::Text(_)))
}

fn text_of(m: &Message) -> String {
    match m.content.first() {
        Some(ContentPart::Text(t)) => t.text.clone(),
        _ => String::new(),
    }
}

#[test]
fn extracts_media_kind_and_numeric_cap_across_provider_wordings() {
    use MediaKind::*;
    let all = vec![Image, Pdf, Video, Audio];
    let cases: Vec<(&str, Vec<MediaKind>, Option<u64>)> = vec![
        (
            "Invalid data for image - reason too many images in request (max 32)",
            vec![Image],
            Some(32),
        ),
        ("Too many images in request: 35 > 30", vec![Image], Some(30)),
        (
            "[invalid_request_error] request contains 52 images, exceeding the maximum of 50 allowed per request",
            vec![Image],
            Some(50),
        ),
        (
            "Total number of images exceeds the maximum allowed of 20.",
            vec![Image],
            Some(20),
        ),
        (
            "too many images: maximum allowed for model gemini-4-neon is 10, got 12",
            vec![Image],
            Some(10),
        ),
        (
            "At most 8 image(s) may be provided in one prompt.",
            vec![Image],
            Some(8),
        ),
        (
            "[invalid_parameter] Image count exceeds limit: 101 (max: 100)",
            vec![Image],
            Some(100),
        ),
        (
            "Exceeded maximum number of images (50) allowed in the request.",
            vec![Image],
            Some(50),
        ),
        (
            ".messages[24]: Too many images: max 600 images per request, got 601",
            vec![Image],
            Some(600),
        ),
        (
            "The request failed because the number of the input image (54) exceeds the limit (50).",
            vec![Image],
            Some(50),
        ),
        (
            "This turn adds 111 images; this model takes at most 4 new images per turn.",
            vec![Image],
            Some(4),
        ),
        (
            "At most 8 images per request (MAX_IMAGES).",
            vec![Image],
            Some(8),
        ),
        ("Too many PDFs in request: 6 > 3", vec![Pdf], Some(3)),
        (
            "[too_many_videos] A request may include one video, earlier messages included.",
            vec![Video],
            Some(1),
        ),
        (
            "Too much media: 0 document pages + 102 images > 100",
            vec![Pdf, Image],
            Some(100),
        ),
        (
            "too many images and documents: 104 + 1 > 100",
            vec![Pdf, Image],
            Some(100),
        ),
        (
            "Too many images in request. Max is 10.",
            vec![Image],
            Some(10),
        ),
        ("Too many images<h1>413</h1>", vec![Image], None),
        ("Request contains too many images", vec![Image], None),
        ("too much media", all, None),
    ];
    for (message, kinds, max) in cases {
        assert_eq!(parse_media_count_limit(message), (kinds, max), "{message}");
    }
}

#[test]
fn applies_count_hysteresis_so_following_turns_keep_a_stable_trimmed_prefix() {
    let img = |n: usize| media("AAAA".into(), "image/png", &format!("{n}.png"));
    let overrides = Bounds {
        counts: Some([
            Some(Window {
                trigger: 4,
                target: 3,
            }),
            None,
            None,
            None,
        ]),
        total_bytes: None,
    };
    let run = |n: usize| {
        let mut msgs: Vec<Message> = (0..n).map(img).collect();
        bound_media(&mut msgs, Some(&overrides));
        let removed = msgs.iter().filter(|m| is_text(m)).count();
        (removed, measure_media(&msgs).0[0])
    };
    assert_eq!(run(5), (2, 3));
    // A 6th image leaves 4 retained (<= trigger 4), so the removed prefix does not move.
    assert_eq!(run(6), (2, 4));
    // A 7th image crosses trigger 4 and trims down to target 3.
    assert_eq!(run(7), (4, 3));
}

#[test]
fn total_bytes_drops_a_single_oversized_file_while_keeping_a_smaller_follow_up_file() {
    let huge = media("a".repeat(1000), "application/pdf", "big.pdf");
    let small = media("a".repeat(100), "image/png", "small.png");
    let overrides = Bounds {
        counts: None,
        total_bytes: Some(Window {
            trigger: 999,
            target: 499,
        }),
    };
    let mut first = vec![huge.clone()];
    bound_media(&mut first, Some(&overrides));
    assert_eq!(measure_media(&first).1, 0);
    assert!(
        text_of(&first[0]).contains("PDF was removed"),
        "{}",
        text_of(&first[0])
    );
    assert!(text_of(&first[0]).contains("read big.pdf again"));

    let mut second = vec![huge, small.clone()];
    bound_media(&mut second, Some(&overrides));
    assert!(is_text(&second[0]));
    assert!(!is_text(&second[1]));
    assert_eq!(measure_media(&second).1, 100);
}

#[test]
fn shares_explicit_request_caps_across_the_route_while_keeping_other_caps_per_session() {
    let limits = MediaLimit::default();
    let route = crate::media_limit::route_key("gateway", "vision", "https://gateway.test/v1");
    let other = crate::media_limit::route_key("other", "vision-2", "https://other.test/v1");
    let (s1, s2) = ("ses_media_1", "ses_media_2");
    let image = |b: &Option<Bounds>| b.as_ref().and_then(|b| b.counts).and_then(|c| c[0]);
    let w = |trigger, target| Some(Window { trigger, target });

    // Unnumbered rejection halves only for s1 and clears on compaction.
    assert!(limits.record_count_failure(
        s1,
        &route,
        "Request contains too many images",
        [10, 0, 0, 0]
    ));
    assert_eq!(image(&limits.bounds(s1, &route)), w(5, 3));
    assert_eq!(limits.bounds(s2, &route), None);

    // Explicit per-turn cap also stays scoped to s1.
    assert!(limits.record_count_failure(
        s1,
        &route,
        "this model takes at most 4 new images per turn",
        [5, 0, 0, 0]
    ));
    assert_eq!(image(&limits.bounds(s1, &route)), w(4, 3));
    assert_eq!(limits.bounds(s2, &route), None);

    limits.clear_session(s1);
    assert_eq!(limits.bounds(s1, &route), None);

    // Explicit per-message cap stays scoped to (session, route) and does not leak across models.
    assert!(limits.record_count_failure(s1, &route, "at most 2 images per message", [3, 0, 0, 0]));
    assert_eq!(image(&limits.bounds(s1, &route)), w(2, 1));
    assert_eq!(limits.bounds(s1, &other), None);
    limits.clear_session(s1);

    // An explicit per-request cap is shared across both sessions on the route; an in-flight second session that
    // sent 33 images retries against 32 instead of double-halving to 16.
    assert!(limits.record_count_failure(
        s1,
        &route,
        "too many images in request (max 32)",
        [33, 0, 0, 0]
    ));
    assert!(limits.record_count_failure(
        s2,
        &route,
        "too many images in request (max 32)",
        [33, 0, 0, 0]
    ));
    assert_eq!(image(&limits.bounds(s2, &route)), w(32, 24));
    limits.clear_session(s1);
    assert_eq!(image(&limits.bounds(s1, &route)), w(32, 24));

    // Session payload byte caps are scoped per route so switching models clears them immediately.
    assert!(limits.record_payload_failure(s1, &route, 1000));
    assert_eq!(
        limits.bounds(s1, &route).and_then(|b| b.total_bytes),
        w(999, 499)
    );
    assert_eq!(limits.bounds(s1, &other), None);
}

/// The default audio/video budget keeps the newest four (target two) without any learned cap.
#[test]
fn audio_and_video_keep_the_newest_within_their_default_count_budget() {
    let mut msgs: Vec<Message> = (0..5)
        .map(|n| media("AAAA".into(), "video/mp4", &format!("{n}.mp4")))
        .collect();
    bound_media(&mut msgs, None);
    let removed: Vec<bool> = msgs.iter().map(is_text).collect();
    assert_eq!(removed, vec![true, true, true, false, false]);
    assert!(text_of(&msgs[0]).starts_with("[This video was removed"));
}
