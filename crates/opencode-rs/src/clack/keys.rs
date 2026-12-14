//! Keypress parsing as node's `readline.emitKeypressEvents` does it.

/// A node keypress: `char` is the string argument (absent for escape sequences), `name` the key name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Key {
    pub ch: Option<String>,
    pub name: Option<String>,
    pub ctrl: bool,
    pub meta: bool,
    pub shift: bool,
    pub sequence: String,
}

impl Key {
    pub(super) fn named(name: &str, ch: Option<&str>, sequence: &str) -> Key {
        Key {
            ch: ch.map(String::from),
            name: Some(name.into()),
            sequence: sequence.into(),
            ..Default::default()
        }
    }
}

/// Splits raw terminal input into keypresses. `complete` says no more bytes follow right away (the
/// 50 ms `escapeCodeTimeout` passed), so a trailing lone ESC is the escape key; otherwise an
/// unfinished escape sequence stays in `buf`.
pub fn parse_keys(buf: &mut Vec<u8>, complete: bool) -> Vec<Key> {
    let mut keys = vec![];
    let mut i = 0;
    while i < buf.len() {
        let b = buf[i];
        if b == 0x1b {
            if i + 1 >= buf.len() {
                if !complete {
                    break;
                }
                keys.push(Key {
                    name: Some("escape".into()),
                    meta: false,
                    sequence: "\x1b".into(),
                    ..Default::default()
                });
                i += 1;
                continue;
            }
            let next = buf[i + 1];
            if next == b'[' || next == b'O' {
                // CSI / SS3: parameters then a final byte.
                let mut j = i + 2;
                while j < buf.len() && (buf[j].is_ascii_digit() || buf[j] == b';') {
                    j += 1;
                }
                if j >= buf.len() {
                    if !complete {
                        break;
                    }
                    i = j;
                    continue;
                }
                let params = String::from_utf8_lossy(&buf[i + 2..j]).to_string();
                let fin = buf[j] as char;
                let sequence = String::from_utf8_lossy(&buf[i..=j]).to_string();
                let mut parts = params.split(';');
                let first = parts.next().unwrap_or("");
                let modifier: u32 = parts
                    .next()
                    .and_then(|m| m.parse().ok())
                    .unwrap_or(1)
                    .max(1)
                    - 1;
                let name = match (fin, first) {
                    ('A', _) => "up",
                    ('B', _) => "down",
                    ('C', _) => "right",
                    ('D', _) => "left",
                    ('H', _) => "home",
                    ('F', _) => "end",
                    ('Z', _) => "tab",
                    ('~', "1" | "7") => "home",
                    ('~', "4" | "8") => "end",
                    ('~', "2") => "insert",
                    ('~', "3") => "delete",
                    ('~', "5") => "pageup",
                    ('~', "6") => "pagedown",
                    _ => "undefined",
                };
                let mut key = Key {
                    name: (name != "undefined").then(|| name.to_string()),
                    sequence,
                    ..Default::default()
                };
                key.shift = modifier & 1 != 0 || fin == 'Z';
                key.meta = modifier & 10 != 0;
                key.ctrl = modifier & 4 != 0;
                keys.push(key);
                i = j + 1;
                continue;
            }
            // ESC + key: that key with meta and no string.
            let len = utf8_len(next).min(buf.len() - i - 1);
            let mut sub = buf[i + 1..i + 1 + len].to_vec();
            if let Some(mut k) = parse_keys(&mut sub, true).into_iter().next() {
                k.meta = true;
                k.sequence = format!("\x1b{}", k.sequence);
                k.ch = None;
                keys.push(k);
            }
            i += 1 + len;
            continue;
        }
        let len = utf8_len(b);
        if i + len > buf.len() {
            if !complete {
                break;
            }
            i = buf.len();
            continue;
        }
        let s = String::from_utf8_lossy(&buf[i..i + len]).to_string();
        i += len;
        let key = match b {
            b'\r' => Key::named("return", Some(&s), &s),
            b'\n' => Key::named("enter", Some(&s), &s),
            b'\t' => Key::named("tab", Some(&s), &s),
            0x08 | 0x7f => Key::named("backspace", Some(&s), &s),
            b' ' => Key::named("space", Some(&s), &s),
            1..=26 => Key {
                ctrl: true,
                ..Key::named(&((b + b'a' - 1) as char).to_string(), Some(&s), &s)
            },
            b'0'..=b'9' | b'a'..=b'z' => Key::named(&s, Some(&s), &s),
            b'A'..=b'Z' => Key {
                shift: true,
                ..Key::named(&s.to_lowercase(), Some(&s), &s)
            },
            _ => Key {
                ch: Some(s.clone()),
                sequence: s,
                ..Default::default()
            },
        };
        keys.push(key);
    }
    buf.drain(..i.min(buf.len()));
    keys
}

fn utf8_len(b: u8) -> usize {
    match b {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    }
}
