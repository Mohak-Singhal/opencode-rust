//! `session-prompt.test.ts` "falls back to the declared MIME, then the extension, for unrecognized binary data"
//! (v2.4.6, #68384).

use base64::Engine;

use super::{Input, detect, materialize};

fn inline(uri: String, name: &str) -> Input {
    Input {
        uri,
        source: None,
        name: Some(name.into()),
        description: None,
        mention: None,
    }
}

#[test]
fn falls_back_to_the_declared_mime_then_the_extension() {
    let data = base64::engine::general_purpose::STANDARD.encode([0u8, 0, 1, 2]);
    let mime = |uri: String, name: &str| materialize(&inline(uri, name), None).unwrap().mime;
    assert_eq!(
        mime(format!("data:audio/mpeg;base64,{data}"), "padded"),
        "audio/mpeg"
    );
    assert_eq!(
        mime(format!("data:;base64,{data}"), "clip.wav"),
        "audio/wav"
    );
    assert_eq!(
        mime(format!("data:text/plain;base64,{data}"), "notes.txt"),
        "application/octet-stream"
    );
}

#[test]
fn sniffs_audio_and_video_attachments() {
    assert_eq!(detect(b"ID3\x04\0\0\0\0\0\0"), "audio/mpeg");
    assert_eq!(detect(b"FORM\0\0\0\0AIFFCOMM"), "audio/aiff");
    // A bitmap needs a valid DIB header (2.3.1 #63822), which the shared sniffer checks.
    assert_eq!(detect(b"BMW service schedule\n"), "text/plain");
}
