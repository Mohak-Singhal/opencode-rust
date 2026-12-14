//! `ai/test/media.test.ts` "detects media types" (v2.4.6, #68384).

use super::detect_media_type;

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

fn latin1(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u32 as u8).collect()
}

#[test]
fn detects_audio_and_video_containers() {
    for (bytes, mime) in [
        (b"RIFF\0\0\0\0WAVEfmt ".to_vec(), "audio/wav"),
        (b"OggS\0\x02".to_vec(), "audio/ogg"),
        (b"fLaC\0\0\0\x22".to_vec(), "audio/flac"),
        (b"FORM\0\0\0\0AIFFCOMM".to_vec(), "audio/aiff"),
        (b"RIFF\0\0\0\0AVI LIST".to_vec(), "video/x-msvideo"),
        (
            hex("1a45dfa39f4286810142f7810142f2810442f381084282847765626d"),
            "video/webm",
        ),
        (
            hex("1a45dfa3a34286810142f7810142f2810442f381084282886d6174726f736b61"),
            "video/x-matroska",
        ),
        (
            latin1(&format!(
                "OggS\0\x02{}\x01\x2a\u{80}theora",
                "\0".repeat(20)
            )),
            "video/ogg",
        ),
        (latin1("ID3\x04\0\0\0\0\0\0"), "audio/mpeg"),
        (latin1("\u{ff}\u{fb}\u{90}\x64"), "audio/mpeg"),
        (latin1("\u{ff}\u{f1}\x50\u{80}"), "audio/aac"),
    ] {
        assert_eq!(detect_media_type(&bytes), Some(mime), "{bytes:02x?}");
    }
}

#[test]
fn rejects_lookalikes() {
    // A UTF-16LE byte order mark is not MPEG audio (Layer I is excluded).
    assert_eq!(detect_media_type(&[0xff, 0xfe, 0x61, 0x00]), None);
    // ID3 needs a major version from 2 to 4.
    assert_eq!(detect_media_type(&[0x49, 0x44, 0x33, 1, 2, 3]), None);
    assert_eq!(
        detect_media_type(&[0x49, 0x44, 0x33, 4, 0, 0]),
        Some("audio/mpeg")
    );
}
