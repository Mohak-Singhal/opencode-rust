//! Key stroke encoding to xterm input bytes.

use crate::keymap::Stroke;

/// Encode a key stroke as terminal input bytes (xterm).
pub fn encode_key(s: &Stroke) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    if s.meta {
        out.push(0x1b);
    }
    let seq: &[u8] = match s.name.as_str() {
        "return" => b"\r",
        "escape" => b"\x1b",
        "tab" if s.shift => b"\x1b[Z",
        "tab" => b"\t",
        "backspace" => b"\x7f",
        "delete" => b"\x1b[3~",
        "insert" => b"\x1b[2~",
        "up" => b"\x1b[A",
        "down" => b"\x1b[B",
        "right" => b"\x1b[C",
        "left" => b"\x1b[D",
        "home" => b"\x1b[H",
        "end" => b"\x1b[F",
        "pageup" => b"\x1b[5~",
        "pagedown" => b"\x1b[6~",
        "space" if s.ctrl => b"\x00",
        "space" => b" ",
        "f1" => b"\x1bOP",
        "f2" => b"\x1bOQ",
        "f3" => b"\x1bOR",
        "f4" => b"\x1bOS",
        name => {
            let mut chars = name.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            if s.ctrl {
                let lc = c.to_ascii_lowercase();
                if lc.is_ascii_lowercase() {
                    out.push(lc as u8 - b'a' + 1);
                    return Some(out);
                }
                match c {
                    '[' => out.push(0x1b),
                    '\\' => out.push(0x1c),
                    ']' => out.push(0x1d),
                    '^' => out.push(0x1e),
                    '_' | '-' => out.push(0x1f),
                    _ => return None,
                }
                return Some(out);
            }
            let c = if s.shift { c.to_ascii_uppercase() } else { c };
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            return Some(out);
        }
    };
    out.extend_from_slice(seq);
    Some(out)
}
