//! `core/test/mime.test.ts` and the base64 cases of `session-model-request.test.ts` (v2.4.6, #68384, #69008).

use base64::Engine;

use super::{decode_lenient, detect_media_from_base64, essence, is_valid_base64};
use crate::mime::detect;

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn latin1(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u32 as u8).collect()
}

#[test]
fn validates_base64() {
    for valid in ["AAAA", "aGVsbG8=", "aGk=", "aGVsbG8", "aG Vs\nbG8="] {
        assert!(is_valid_base64(valid), "{valid}");
    }
    for invalid in ["", "not!valid!b64", "not!valid", "A", "AAAAA", "aGVsbG8==="] {
        assert!(!is_valid_base64(invalid), "{invalid}");
    }
    // `=` padding is only valid when it completes a group.
    assert!(!is_valid_base64("aG="));
    assert!(is_valid_base64("aGk"));
}

#[test]
fn sniffs_base64_heads() {
    assert_eq!(
        detect_media_from_base64(&b64(&[0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10])),
        Some("image/jpeg")
    );
    assert_eq!(detect_media_from_base64(&b64(b"GIF89a")), Some("image/gif"));
    assert_eq!(
        detect_media_from_base64(&b64(b"%PDF-1.7")),
        Some("application/pdf")
    );
    assert_eq!(
        detect_media_from_base64(&b64(b"RIFF\0\0\0\0WEBP")),
        Some("image/webp")
    );
    let spaced: String = b64(b"\x89PNG\r\n\x1a\n0000")
        .chars()
        .flat_map(|c| [c, '\n'])
        .collect();
    assert_eq!(detect_media_from_base64(&spaced), Some("image/png"));
    assert_eq!(detect_media_from_base64("AA"), None);
    assert_eq!(detect_media_from_base64(&b64(b"hello there")), None);
}

#[test]
fn essence_drops_parameters_and_case() {
    assert_eq!(essence("IMAGE/PNG; charset=binary"), "image/png");
    assert_eq!(essence("Application/PDF; name=a.pdf"), "application/pdf");
}

#[test]
fn lenient_decode_matches_buffer_from() {
    assert_eq!(decode_lenient("aGVsbG8"), b"hello");
    assert_eq!(decode_lenient("aGVs\nbG8="), b"hello");
    assert_eq!(decode_lenient("not!valid"), decode_lenient("notvalid"));
}

#[test]
fn detects_audio_and_video_containers() {
    for (header, mime) in [
        ("ID3\x04\0\0\0\0\0\0", "audio/mpeg"),
        ("\u{ff}\u{fb}\u{90}\x64", "audio/mpeg"),
        ("RIFF\0\0\0\0WAVEfmt ", "audio/wav"),
        (
            "\x1a\x45\u{df}\u{a3}\u{9f}\x42\u{86}\u{81}\x01\x42\u{82}\u{84}webm",
            "video/webm",
        ),
        (
            "\x1a\x45\u{df}\u{a3}\u{a3}\x42\u{86}\u{81}\x01\x42\u{82}\u{88}matroska",
            "video/x-matroska",
        ),
        ("OggS\0\x02", "audio/ogg"),
        ("fLaC\0\0\0\x22", "audio/flac"),
        ("\u{ff}\u{f1}\x50\u{80}", "audio/aac"),
        ("FORM\0\0\0\0AIFFCOMM", "audio/aiff"),
    ] {
        assert_eq!(detect(&latin1(header)), mime, "{header:?}");
    }
    // A UTF-16LE byte order mark is not MPEG audio.
    assert_eq!(crate::mime::detect_media(&[0xff, 0xfe, 0x61, 0x00]), None);
    assert_eq!(
        detect(&[0xff, 0xfe, 0x61, 0x00]),
        "application/octet-stream"
    );
}
