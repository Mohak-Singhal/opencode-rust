//! Media type sniffing from leading magic bytes (`ai/src/utils/media-type.ts` `detectMediaType`, v2.4.6).
//!
//! Shared by the model layer (`oc_ai::media`) and core's `Mime.detectMedia` (`oc_tools::mime`), so attachments,
//! reads and stored blobs agree on audio and video containers.

fn starts_with(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes.len() >= prefix.len() && &bytes[..prefix.len()] == prefix
}

fn slice(bytes: &[u8], start: usize, end: usize) -> &[u8] {
    let end = end.min(bytes.len());
    if start >= end {
        &[]
    } else {
        &bytes[start..end]
    }
}

/// The media type the leading bytes name, or `None` so callers can fall back to a declared type.
pub fn detect_media_type(bytes: &[u8]) -> Option<&'static str> {
    if starts_with(bytes, &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if starts_with(bytes, &[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if starts_with(bytes, b"GIF8") {
        return Some("image/gif");
    }
    riff(bytes)
        .or_else(|| aiff(bytes))
        .or_else(|| starts_with(bytes, b"%PDF").then_some("application/pdf"))
        .or_else(|| iso_bmff_media_type(bytes))
        .or_else(|| ebml(bytes))
        .or_else(|| mpeg_audio(bytes))
        .or_else(|| ogg(bytes))
        .or_else(|| starts_with(bytes, b"fLaC").then_some("audio/flac"))
}

fn riff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" {
        return None;
    }
    match &bytes[8..12] {
        b"WEBP" => Some("image/webp"),
        b"WAVE" => Some("audio/wav"),
        b"AVI " => Some("video/x-msvideo"),
        _ => None,
    }
}

fn aiff(bytes: &[u8]) -> Option<&'static str> {
    (bytes.len() >= 12 && &bytes[0..4] == b"FORM" && matches!(&bytes[8..12], b"AIFF" | b"AIFC"))
        .then_some("audio/aiff")
}

/// EBML header; its DocType element (ID 0x4282) names WebM or Matroska within the first few dozen bytes.
fn ebml(bytes: &[u8]) -> Option<&'static str> {
    if !starts_with(bytes, &[0x1a, 0x45, 0xdf, 0xa3]) {
        return None;
    }
    let needle = b"\x42\x82\x88matroska";
    let matroska = slice(bytes, 4, 64)
        .windows(needle.len())
        .any(|window| window == needle);
    Some(if matroska {
        "video/x-matroska"
    } else {
        "video/webm"
    })
}

/// ID3v2 tags, AAC ADTS frames and MPEG audio Layer II/III frames. Layer I is left out because its header matches a
/// UTF-16LE byte order mark.
fn mpeg_audio(bytes: &[u8]) -> Option<&'static str> {
    if starts_with(bytes, b"ID3") && bytes.len() > 3 && (2..=4).contains(&bytes[3]) {
        return Some("audio/mpeg");
    }
    if bytes.len() < 3 || bytes[0] != 0xff {
        return None;
    }
    if (bytes[1] & 0xf6) == 0xf0 {
        return Some("audio/aac");
    }
    let layer = (bytes[1] >> 1) & 0x03;
    let frame = (bytes[1] & 0xe0) == 0xe0
        && ((bytes[1] >> 3) & 0x03) != 1
        && (layer == 1 || layer == 2)
        && bytes[2] >> 4 != 0x0f
        && ((bytes[2] >> 2) & 0x03) != 0x03;
    frame.then_some("audio/mpeg")
}

/// An Ogg page; a Theora identification header in the first packet marks video.
fn ogg(bytes: &[u8]) -> Option<&'static str> {
    if !starts_with(bytes, &[0x4f, 0x67, 0x67, 0x53, 0x00]) {
        return None;
    }
    Some(if slice(bytes, 28, 35) == b"\x80theora" {
        "video/ogg"
    } else {
        "audio/ogg"
    })
}

/// An ISO-BMFF (`ftyp`) file: AVIF, HEIC, QuickTime and M4A share MP4's container; the major brand tells them apart,
/// and generic HEIF brands list `avif`/`avis` among the compatible brands that follow the minor version.
pub fn iso_bmff_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let brand = &bytes[8..12];
    let box_end =
        (u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize).min(bytes.len());
    let compatible: Vec<&[u8]> = if box_end > 16 {
        (0..(box_end - 16) / 4)
            .map(|i| &bytes[16 + i * 4..20 + i * 4])
            .collect()
    } else {
        vec![]
    };
    let generic = brand == b"mif1" || brand == b"msf1";
    if brand == b"avif"
        || brand == b"avis"
        || (generic && compatible.iter().any(|b| *b == b"avif" || *b == b"avis"))
    {
        return Some("image/avif");
    }
    if generic
        || [b"heic", b"heix", b"hevc", b"hevx"]
            .iter()
            .any(|b| brand == *b)
    {
        return Some("image/heic");
    }
    Some(match brand {
        b"qt  " => "video/quicktime",
        b"M4A " => "audio/mp4",
        _ => "video/mp4",
    })
}

#[cfg(test)]
mod tests;
