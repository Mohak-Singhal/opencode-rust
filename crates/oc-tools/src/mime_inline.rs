//! Inline media helpers from `core/src/mime.ts` (v2.4.6): the bare MIME essence, base64 validation and magic-byte
//! sniffing of base64 payloads (#69008), and the audio/video types models may read (#68388).

use base64::Engine;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

/// Audio and video formats Gemini, the main model family that accepts them, documents (`Mime.audioVideo`). Other
/// containers stay binary files, since a stored attachment the provider rejects would fail every later request.
pub const AUDIO_VIDEO: [&str; 15] = [
    "audio/wav",
    "audio/mpeg",
    "audio/aiff",
    "audio/aac",
    "audio/ogg",
    "audio/flac",
    "audio/mp4",
    "video/mp4",
    "video/mpeg",
    "video/quicktime",
    "video/x-msvideo",
    "video/x-flv",
    "video/webm",
    "video/x-ms-wmv",
    "video/3gpp",
];

/// Whether `mime` is one of [`AUDIO_VIDEO`].
pub fn is_audio_video(mime: &str) -> bool {
    AUDIO_VIDEO.contains(&mime)
}

/// `Mime.essence`: the bare type, lowercased and without parameters (`Application/PDF; name=a.pdf` is
/// `application/pdf`).
pub fn essence(mime: &str) -> String {
    mime.split(';').next().unwrap_or("").trim().to_lowercase()
}

/// JavaScript `\s`.
fn js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn without_spaces(value: &str) -> String {
    value.chars().filter(|c| !js_space(*c)).collect()
}

fn valid_base64(value: &str) -> bool {
    let body = value.trim_end_matches('=');
    let padding = value.len() - body.len();
    !value.is_empty()
        && value.len() % 4 != 1
        && padding <= 2
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
        && (padding == 0 || value.len().is_multiple_of(4))
}

/// `Mime.isValidBase64`: non-empty standard base64, ignoring ASCII whitespace.
pub fn is_valid_base64(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    if !value.chars().any(js_space) {
        return valid_base64(value);
    }
    valid_base64(&without_spaces(value))
}

/// `Mime.detectMediaFromBase64`: sniffs media magic bytes from the leading 48 decoded bytes of a base64 string.
pub fn detect_media_from_base64(value: &str) -> Option<&'static str> {
    let has_space = value.chars().take(96).any(js_space);
    let sample = if has_space {
        without_spaces(&value.chars().take(256).collect::<String>())
    } else {
        value.to_string()
    };
    let head: String = sample.chars().take(64).collect();
    let length = head.chars().count();
    if length < 4 {
        return None;
    }
    let whole: String = head.chars().take(length - length % 4).collect();
    crate::mime::detect_media(&decode_lenient(&whole))
}

const LENIENT: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

/// `Buffer.from(value, "base64")`: characters outside the alphabet are skipped, URL-safe characters are accepted,
/// decoding stops at padding, and a dangling sixth-bit character is dropped.
pub fn decode_lenient(value: &str) -> Vec<u8> {
    let mut clean: Vec<u8> = Vec::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'=' => break,
            b'-' => clean.push(b'+'),
            b'_' => clean.push(b'/'),
            b if b.is_ascii_alphanumeric() || b == b'+' || b == b'/' => clean.push(b),
            _ => {}
        }
    }
    if clean.len() % 4 == 1 {
        clean.pop();
    }
    LENIENT.decode(&clean).unwrap_or_default()
}

#[cfg(test)]
mod tests;
