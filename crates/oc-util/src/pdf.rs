//! Whether a PDF can only be opened with a password (`core/src/pdf.ts` `Pdf.needsPassword`, v2.4.6 #68911, #69022).
//!
//! Providers reject a PDF that needs a password, and a stored one would fail every later turn, so the session
//! replaces it with a note before sending. Permissions-only encryption (an empty open password) opens without one and
//! providers read it, so only the open password counts. A PDF this cannot parse is assumed to open.

mod parse;

use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::NoPadding};
use md5::{Digest, Md5};
use sha2::{Sha256, Sha384, Sha512};

use self::parse::{Value, encrypt_dictionary, last_value};

/// The standard security handler pads every password to 32 bytes with this string, so it also stands for an empty one.
const PADDING: [u8; 32] = [
    0x28, 0xbf, 0x4e, 0x5e, 0x4e, 0x75, 0x8a, 0x41, 0x64, 0x00, 0x4e, 0x56, 0xff, 0xfa, 0x01, 0x08,
    0x2e, 0x2e, 0x00, 0xb6, 0xd0, 0x68, 0x3e, 0x80, 0x2f, 0x0c, 0xa9, 0xfe, 0x64, 0x53, 0x69, 0x7a,
];

/// `Pdf.needsPassword(bytes)`.
pub fn needs_password(bytes: &[u8]) -> bool {
    if !contains(bytes, b"/Encrypt") {
        return false;
    }
    let Some(encrypt) = encrypt_dictionary(bytes) else {
        return false;
    };
    // Public-key handlers open only with the recipient's certificate.
    if let Some(Value::Name(filter)) = encrypt.get("Filter")
        && filter != "/Standard"
    {
        return true;
    }
    let (Some(Value::Number(revision)), Some(Value::Bytes(owner)), Some(Value::Bytes(user))) =
        (encrypt.get("R"), encrypt.get("O"), encrypt.get("U"))
    else {
        return false;
    };
    let revision = *revision;
    if revision >= 5.0 {
        return hardened(sub(user, 32, 40), revision) != sub(user, 0, 32);
    }
    let id = first_id(bytes);
    let key = file_key(&KeyInput {
        owner,
        permissions: encrypt.get("P"),
        id: &id,
        revision,
        length: key_length(&encrypt, revision),
        metadata: !matches!(encrypt.get("EncryptMetadata"), Some(Value::Bool(false))),
    });
    if revision == 2.0 {
        return rc4(&key, &PADDING) != sub(user, 0, 32);
    }
    let mut check = Md5::new()
        .chain_update(PADDING)
        .chain_update(&id)
        .finalize()
        .to_vec();
    for round in 0..20u8 {
        let round_key: Vec<u8> = key.iter().map(|byte| byte ^ round).collect();
        check = rc4(&round_key, &check);
    }
    check != sub(user, 0, 16)
}

/// The first string of the newest array-valued `/ID` (#69022: non-array `/ID` entries, e.g. of structure elements,
/// are skipped).
fn first_id(bytes: &[u8]) -> Vec<u8> {
    let accept = |value: &Value| matches!(value, Value::Array(items) if matches!(items.first(), Some(Value::Bytes(_))));
    match last_value(bytes, "ID", Some(&accept)) {
        Some(Value::Array(items)) => match items.into_iter().next() {
            Some(Value::Bytes(first)) => first,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn key_length(encrypt: &parse::Dict, revision: f64) -> usize {
    if matches!(encrypt.get("V"), Some(Value::Number(v)) if *v == 4.0) {
        return 16;
    }
    match encrypt.get("Length") {
        Some(Value::Number(length)) if revision != 2.0 => (length / 8.0).max(0.0) as usize,
        _ => 5,
    }
}

struct KeyInput<'a> {
    owner: &'a [u8],
    permissions: Option<&'a Value>,
    id: &'a [u8],
    revision: f64,
    length: usize,
    metadata: bool,
}

/// Algorithm 2 of ISO 32000-1, for the empty password.
fn file_key(input: &KeyInput) -> Vec<u8> {
    let permissions = match input.permissions {
        Some(Value::Number(p)) => js_to_int32(*p),
        _ => 0,
    };
    let mut hash = Md5::new()
        .chain_update(PADDING)
        .chain_update(sub(input.owner, 0, 32))
        .chain_update(permissions.to_le_bytes())
        .chain_update(input.id);
    if input.revision >= 4.0 && !input.metadata {
        hash.update([0xff, 0xff, 0xff, 0xff]);
    }
    let mut key = sub(&hash.finalize(), 0, input.length).to_vec();
    if input.revision < 3.0 {
        return key;
    }
    for _ in 0..50 {
        key = sub(&Md5::digest(&key), 0, input.length).to_vec();
    }
    key
}

/// The AES-256 password hash for the empty password: plain SHA-256 at revision 5, algorithm 2.B of ISO 32000-2 at 6.
fn hardened(salt: &[u8], revision: f64) -> Vec<u8> {
    let mut key = Sha256::digest(salt).to_vec();
    if revision == 5.0 {
        return key;
    }
    let mut last = 0i64;
    let mut round = 0i64;
    while round < 64 || last > round - 32 {
        let data = key.repeat(64);
        let encrypted = cbc::Encryptor::<aes::Aes128>::new_from_slices(&key[..16], &key[16..32])
            .expect("16-byte key and iv")
            .encrypt_padded_vec_mut::<NoPadding>(&data);
        let sum: u32 = encrypted[..16].iter().map(|b| *b as u32).sum();
        key = match sum % 3 {
            0 => Sha256::digest(&encrypted).to_vec(),
            1 => Sha384::digest(&encrypted).to_vec(),
            _ => Sha512::digest(&encrypted).to_vec(),
        };
        last = *encrypted.last().unwrap_or(&0) as i64;
        round += 1;
    }
    key.truncate(32);
    key
}

fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut state: Vec<u8> = (0..=255).collect();
    let mut j = 0usize;
    for i in 0..256 {
        // An empty key makes the upstream index arithmetic NaN, which `& 255` turns into 0.
        j = match key.get(i % key.len().max(1)) {
            Some(byte) => (j + state[i] as usize + *byte as usize) & 255,
            None => 0,
        };
        state.swap(i, j);
    }
    let (mut i, mut j) = (0usize, 0usize);
    data.iter()
        .map(|byte| {
            i = (i + 1) & 255;
            j = (j + state[i] as usize) & 255;
            state.swap(i, j);
            byte ^ state[(state[i] as usize + state[j] as usize) & 255]
        })
        .collect()
}

/// `Buffer.subarray(start, end)`: clamped to the buffer.
fn sub(bytes: &[u8], start: usize, end: usize) -> &[u8] {
    let end = end.min(bytes.len());
    if start >= end {
        &[]
    } else {
        &bytes[start..end]
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// ECMAScript `ToInt32` (`value | 0`).
fn js_to_int32(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    let wrapped = value.trunc().rem_euclid(4_294_967_296.0);
    (wrapped as u64 as u32) as i32
}

#[cfg(test)]
mod tests;
