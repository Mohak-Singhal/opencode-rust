//! v2.4.6 `fix(core): estimate audio and video by their size in compaction` (#68645), `compaction.ts:1334-1341`.

use crate::compaction::{IMAGE_TOKEN_ESTIMATE, estimate_media};

#[test]
fn audio_and_video_are_estimated_by_their_base64_size() {
    assert_eq!(
        estimate_media("image/png", 10_000_000),
        IMAGE_TOKEN_ESTIMATE
    );
    // 1 MB of base64 video is 2,000 tokens; a short clip costs at least one frame.
    assert_eq!(estimate_media("video/mp4", 1_000_000), 2_000);
    assert_eq!(estimate_media("video/mp4", 10), IMAGE_TOKEN_ESTIMATE);
    // Audio: 650 base64 characters a token, rounded up.
    assert_eq!(estimate_media("audio/mpeg", 650_001), 1_001);
    assert_eq!(estimate_media("Audio/WAV", 0), 0);
    assert_eq!(estimate_media("text/plain", 1_000_000), 0);
}
